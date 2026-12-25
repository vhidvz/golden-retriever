//! The purchase flow: one open attempt per purchase, one checkout per attempt.
//!
//! The money invariants live here, away from the Tauri glue:
//!
//! - an attempt is persisted with its idempotency key *before* its checkout is requested, and
//!   a retry of that request reuses the key, so a lost answer never creates a second checkout;
//! - a Buy for a purchase that already has an open attempt reads that attempt first and
//!   resumes it instead of creating another (SC-17); only a closed reading starts a new one;
//! - a settled payment is always the last word (SC-06).

use crate::AppState;
use crate::account::AttemptView;
use crate::error::CmdError;
use crate::identity::RefreshOutcome;
use crate::log::{info, warning};
use crate::ports::Opener;
use buddy_account::{CLOUD_PASS_PLANS, PlanKey};
use gateway_payments::{
    AttemptState, CheckoutLine, Offer, PaymentError, PaymentErrorKind, PaymentGateway, PlanPricing, Purchase, PurchaseAttempt, TOP_UP_LOOKUP_KEY,
    offer_for_plan, safe_checkout_url, top_up_product,
};
use std::sync::Arc;

/// Transient failures retried once each, with the same idempotency key, before giving up.
const CREATE_TRIES: usize = 3;

/// Starts a purchase, or resumes the open attempt the same account already has for it.
///
/// A 401 before the gateway processed anything is retried once after a session refresh
/// (SC-51); the attempt's fixed key makes that safe. Every other failure is the reading.
pub async fn start_purchase(state: &AppState, opener: &dyn Opener, purchase: Purchase) -> Result<AttemptView, CmdError> {
    // SC-62: a session that could not be resumed at launch is retried before the purchase
    // refuses with "not signed in".
    state.identity.retry_if_unreachable(state).await;
    let presented = state.session();
    match start_purchase_once(state, opener, purchase.clone()).await {
        Err(error) if error.retry_auth => {
            refresh_session(state, presented.as_ref()).await?;
            let mut result = start_purchase_once(state, opener, purchase).await;
            // A second 401 is final: the interface reads the plain refusal.
            if let Err(error) = &mut result {
                error.retry_auth = false;
            }
            result
        }
        result => result,
    }
}

/// The body of [`start_purchase`]: two Buy presses must yield one checkout (SC-17). An open
/// attempt for the same purchase is read first, and only a reading that closes it
/// (`Confirmed`, `Expired`, `Failed`) lets a new attempt start. If the reading itself fails,
/// nothing new is created.
async fn start_purchase_once(state: &AppState, opener: &dyn Opener, purchase: Purchase) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    let mut attempts = state.account.lock_attempts().await;
    // The guard is held across the reading and the creation, so a second press waits and then
    // sees the first attempt instead of creating a second checkout.
    while let Some(index) = attempts.iter().rposition(|a| a.account_id == account_id && a.purchase == purchase && a.is_open()) {
        let result = read_attempt(gateway.as_ref(), &mut attempts[index]).await;
        let attempt = attempts[index].clone();
        if let Err(e) = state.account.save(&mut attempts) {
            warning!("{e}");
        }
        result?;
        if attempt.is_open() {
            // Still in progress: resume it instead of starting another.
            drop(attempts);
            open_checkout(opener, &attempt);
            return Ok((&attempt).into());
        }
        // Closed by the reading; look again in case an older record also holds one open.
    }

    // No open attempt: the catalogue decides the line, then a new attempt is recorded with its
    // key before anything is sent.
    let line = match checkout_line(gateway.as_ref(), &purchase).await {
        Ok(line) => line,
        Err(CheckoutLineError::NotOffered) => return Err(CmdError::new("not_offered")),
        Err(CheckoutLineError::Gateway(e)) => return Err(failure(&e)),
    };
    let mut attempt = PurchaseAttempt::new(purchase, account_id, state.now_unix());
    attempts.push(attempt.clone());
    // If it cannot be recorded, nothing is sent: an in-memory key the app cannot recover is
    // not a durable idempotency key.
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
        attempts.retain(|a| a.id != attempt.id);
        return Err(CmdError::new("purchase_not_saved"));
    }
    let result = create(gateway.as_ref(), &line, &mut attempt).await;
    if let Some(stored) = attempts.iter_mut().find(|a| a.id == attempt.id) {
        *stored = attempt.clone();
    }
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    open_checkout(opener, &attempt);
    Ok((&attempt).into())
}

/// Checks an attempt with the payment gateway and records what it says. As
/// [`start_purchase`], a 401 is retried once after a session refresh.
pub async fn advance_purchase(state: &AppState, opener: &dyn Opener, attempt_id: &str, reopen: bool) -> Result<AttemptView, CmdError> {
    state.identity.retry_if_unreachable(state).await;
    let presented = state.session();
    match advance_purchase_once(state, opener, attempt_id, reopen).await {
        Err(error) if error.retry_auth => {
            refresh_session(state, presented.as_ref()).await?;
            let mut result = advance_purchase_once(state, opener, attempt_id, reopen).await;
            if let Err(error) = &mut result {
                error.retry_auth = false;
            }
            result
        }
        result => result,
    }
}

async fn advance_purchase_once(state: &AppState, opener: &dyn Opener, attempt_id: &str, reopen: bool) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    let mut attempts = state.account.lock_attempts().await;
    let index = attempts.iter().position(|a| a.id == attempt_id && a.account_id == account_id).ok_or(CmdError::new("unknown_attempt"))?;
    let result = read_attempt(gateway.as_ref(), &mut attempts[index]).await;
    let attempt = attempts[index].clone();
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    match &attempt.state {
        AttemptState::AwaitingPayment { .. } if reopen => open_checkout(opener, &attempt),
        // Paid: the server fulfils on its signed event; fetch what it now says. A paid skill
        // is granted by the marketplace server, never by the AI wallet or by this app.
        AttemptState::Confirmed { .. } => match &attempt.purchase {
            Purchase::Skill { .. } => crate::marketplace::refresh_entitlements_after_payment(state).await,
            _ => state.account.refresh_entitlements(state).await,
        },
        _ => {}
    }
    Ok((&attempt).into())
}

/// The session's account and the payment gateway, or the code the interface words.
pub(crate) fn ready(state: &AppState) -> Result<(String, Arc<PaymentGateway>), CmdError> {
    // A session held but not resumable is not "not signed in": the identity service could not
    // be reached, and trying again later may work (SC-62).
    if !state.signed_in() && state.identity.sign_in_unreachable() && state.identity.holds_refresh_token() {
        return Err(CmdError::new("sign_in_unreachable"));
    }
    let session = state.session().ok_or(CmdError::new("not_signed_in"))?;
    let gateway = state.connections().payment_gateway.clone().ok_or(CmdError::new("payments_not_configured"))?;
    Ok((session.account_id, gateway))
}

/// One refresh after a 401, shared by the two purchase operations. `presented` is the access
/// token the refused request used, so a request that lost a refresh race reuses the winner's.
async fn refresh_session(state: &AppState, presented: Option<&buddy_account::AccountSession>) -> Result<(), CmdError> {
    match state.identity.refresh_after(state, presented.map(|session| &session.token)).await {
        RefreshOutcome::Refreshed => Ok(()),
        // SC-62: the session is kept; the interface says sign-in could not be reached.
        RefreshOutcome::Unreachable => Err(CmdError::new("sign_in_unreachable")),
        // SC-52: the refresh token was refused; the session ended.
        RefreshOutcome::SignedOut => Err(CmdError::new("not_signed_in")),
        // A developer session is never refreshed; its token is the gateway's answer.
        RefreshOutcome::Developer => Err(CmdError::new("unauthorized")),
        // The sign-in connection is missing or broken: a retry cannot renew the session, and
        // the interface has the settings' own words for each.
        RefreshOutcome::NotConfigured => Err(CmdError::new("identity_not_configured")),
        RefreshOutcome::Invalid => Err(CmdError::new("identity_invalid")),
    }
}

/// The gateway lookup keys of everything the app sells: every plan's key and the top-up.
pub(crate) fn lookup_keys() -> Vec<&'static str> {
    CLOUD_PASS_PLANS.iter().map(|plan| plan.key.as_str()).chain(std::iter::once(TOP_UP_LOOKUP_KEY)).collect()
}

/// Reads an attempt's checkout and records the gateway's answer. A `Creating` attempt resumes
/// its creation with its fixed idempotency key; a waiting one is polled.
async fn read_attempt(gateway: &PaymentGateway, attempt: &mut PurchaseAttempt) -> Result<(), CmdError> {
    match attempt.state.clone() {
        AttemptState::Creating => match checkout_line(gateway, &attempt.purchase).await {
            Ok(line) => create(gateway, &line, attempt).await,
            Err(CheckoutLineError::NotOffered) => {
                let refused = CmdError::new("not_offered");
                attempt.refuse(refused.code);
                Err(refused)
            }
            // A catalogue that could not be read leaves the attempt resumable: the person can
            // try again later, and no second checkout may be created meanwhile.
            Err(CheckoutLineError::Gateway(e)) => Err(failure(&e)),
        },
        AttemptState::AwaitingPayment { session_id, .. } => match gateway.retrieve_checkout_session(&session_id).await {
            Ok(session) => attempt.observe(&session).map_err(|e| failure(&e)),
            Err(e) => Err(failure(&e)),
        },
        // A closed attempt is final; there is nothing to read.
        AttemptState::Confirmed { .. } | AttemptState::Expired { .. } | AttemptState::Failed { .. } | AttemptState::Refused { .. } => Ok(()),
    }
}

/// Why a checkout line could not be built. The two cases retry differently: an unoffered
/// purchase cannot be resumed into a checkout, a catalogue that could not be read can.
enum CheckoutLineError {
    NotOffered,
    Gateway(PaymentError),
}

/// Reads the catalogue and turns the purchase into the line its checkout uses: a plan's
/// returned price id, or the top-up's returned product and the chosen amount.
async fn checkout_line(gateway: &PaymentGateway, purchase: &Purchase) -> Result<CheckoutLine, CheckoutLineError> {
    // A skill's price belongs to the marketplace listing, not the pass/top-up catalogue; the
    // server computes the amount, so no catalogue read or client price is sent.
    if matches!(purchase, Purchase::Skill { .. }) {
        return Ok(CheckoutLine::Skill { price_cents: None });
    }
    let keys = lookup_keys();
    let prices = gateway.prices(&keys).await.map_err(CheckoutLineError::Gateway)?;
    let currency = gateway.config().currency.as_str();
    match purchase {
        Purchase::TimePass { plan } => {
            let owner_amount_cents = PlanKey::parse(plan).map(|key| key.plan().price.0).ok_or(CheckoutLineError::NotOffered)?;
            match offer_for_plan(PlanPricing { lookup_key: plan, owner_amount_cents }, &prices, currency) {
                Offer::Offered { price_id, .. } => Ok(CheckoutLine::Price { id: price_id }),
                Offer::NotOffered(_) => Err(CheckoutLineError::NotOffered),
            }
        }
        Purchase::TopUp { amount_cents } => {
            let product = top_up_product(&prices, currency).ok_or(CheckoutLineError::NotOffered)?;
            Ok(CheckoutLine::Amount { product, amount_cents: *amount_cents })
        }
        Purchase::Skill { .. } => unreachable!("skill purchases return before the catalogue read"),
    }
}

/// Creates the checkout for an attempt in `Creating`, retrying transient failures with the
/// attempt's own idempotency key. A failure retrying cannot fix closes the attempt.
async fn create(gateway: &PaymentGateway, line: &CheckoutLine, attempt: &mut PurchaseAttempt) -> Result<(), CmdError> {
    let mut last = None;
    for _ in 0..CREATE_TRIES {
        match gateway.create_checkout_session(attempt, line).await {
            Ok(session) => return attempt.created(&session).map_err(|e| failure(&e)),
            Err(e) if e.is_transient() => {
                info!("checkout creation will be retried: {:?} {}", e.kind, e.detail);
                last = Some(e);
            }
            // A 401 was refused before the gateway processed anything: the attempt keeps its
            // key and stays resumable for the session refresh's one retry. A 403 is a policy
            // refusal (a foreign account) and closes the attempt like any other final answer.
            Err(e) if e.kind == PaymentErrorKind::Unauthorized && e.status == Some(401) => {
                return Err(failure(&e));
            }
            Err(e) => {
                let code = failure(&e);
                attempt.refuse(code.code);
                return Err(code);
            }
        }
    }
    // Still `Creating`: the person can retry later and get the same checkout.
    Err(last.as_ref().map_or(CmdError::new("unavailable"), failure))
}

fn failure(e: &PaymentError) -> CmdError {
    warning!("payment gateway: {:?} {}", e.kind, e.detail);
    if e.is_already_owned() {
        return CmdError::new("already_owned");
    }
    CmdError::from(e)
}

fn open_checkout(opener: &dyn Opener, attempt: &PurchaseAttempt) {
    let AttemptState::AwaitingPayment { checkout_url, .. } = &attempt.state else { return };
    match safe_checkout_url(checkout_url) {
        Ok(url) => {
            if let Err(e) = opener.open_url(&url) {
                warning!("could not open the payment page: {e}");
            }
        }
        Err(e) => warning!("refused to open a payment page: {}", e.detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::TestOpener;
    use buddy_account::{AccountSession, SecretToken};
    use gateway_payments::AttemptState;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;

    /// A loopback address nothing listens on, for the app's unused local runtime.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-purchase-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            // Explicit, so no test can ever read BUDDY_GATEWAYS_FILE.
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session() -> AccountSession {
        AccountSession { account_id: "acct-test".into(), token: SecretToken::new("test-token").unwrap() }
    }

    /// Points the payment gateway at a loopback stub through the settings file.
    fn payment_settings(paths: &Paths, base_url: &str) {
        let text = format!(
            r#"{{ "payment_gateway": {{ "base_url": "{base_url}", "api_version": "2026-11-18.endive",
              "success_url": "https://pay.buddy.app/done", "cancel_url": "https://pay.buddy.app/cancelled",
              "currency": "USD" }} }}"#
        );
        std::fs::write(paths.settings_file(), text).unwrap();
    }

    fn state_with(paths: Paths) -> AppState {
        AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap()
    }

    const PRICES: &str = r#"{"object":"list","data":[
      {"id":"price_1m","lookup_key":"cloud_pass_1m","unit_amount":500,"currency":"usd","active":true,"product":"prod_pass"},
      {"id":"price_top","lookup_key":"credit_top_up","unit_amount":null,"currency":"usd","active":true,"product":"prod_credits"}
    ]}"#;

    /// The answer to a creation request: a hosted page for the attempt.
    fn open_session(id: &str) -> String {
        serde_json::json!({
            "id": id,
            "object": "checkout.session",
            "url": format!("https://checkout.pay.buddy.app/c/{id}"),
            "status": "open",
            "payment_status": "unpaid",
            "client_reference_id": "acct-test",
            "expires_at": 1_900_000_000,
            "metadata": {}
        })
        .to_string()
    }

    /// The answer to a reading: the session's own statuses and, when given, the expanded
    /// payment's status.
    fn reading(id: &str, status: &str, payment: &str, intent: Option<&str>) -> String {
        let mut value = serde_json::json!({
            "id": id,
            "status": status,
            "payment_status": payment,
            "client_reference_id": "acct-test"
        });
        if let Some(status) = intent {
            value["payment_intent"] = serde_json::json!({"id": "pi_1", "status": status});
        }
        value.to_string()
    }

    fn plan() -> Purchase {
        Purchase::TimePass { plan: "cloud_pass_1m".into() }
    }

    fn state_of(view: &AttemptView) -> String {
        serde_json::to_value(view).unwrap()["state"].as_str().unwrap().to_owned()
    }

    /// The attempt's own id, as the interface receives it (the view's fields are private).
    fn id_of(view: &AttemptView) -> String {
        serde_json::to_value(view).unwrap()["id"].as_str().unwrap().to_owned()
    }

    // SC-06: a delayed payment that failed reads complete + unpaid like one still settling;
    // the expanded payment's status closes the attempt as failed, with its reference kept.
    #[tokio::test]
    async fn a_failed_delayed_payment_fails_the_attempt() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_1")),
            Reply::json(200, &reading("cs_test_1", "complete", "unpaid", Some("requires_payment_method"))),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let started = start_purchase(&state, &opener, plan()).await.unwrap();
        assert_eq!(state_of(&started), "awaiting_payment");
        let id = id_of(&started);
        let failed = advance_purchase(&state, &opener, &id, false).await.unwrap();
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["state"], "failed", "SC-06: not 'still settling'");
        assert_eq!(json["session_id"], "cs_test_1");

        let attempts = state.account.lock_attempts().await;
        let stored = attempts.iter().find(|a| a.id == id).expect("the attempt is stored");
        assert_eq!(stored.state, AttemptState::Failed { session_id: "cs_test_1".into() });
        assert!(!stored.is_open(), "a failed attempt is closed, so Buy starts another");
    }

    // SC-17: two Buy presses for the same purchase produce one attempt and one checkout. The
    // second press reads the open attempt first and resumes it.
    #[tokio::test]
    async fn buy_twice_resumes_the_open_attempt() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub =
            Stub::start(vec![Reply::json(200, PRICES), Reply::json(200, &open_session("cs_test_1")), Reply::json(200, &open_session("cs_test_1"))])
                .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let first = start_purchase(&state, &opener, plan()).await.unwrap();
        let second = start_purchase(&state, &opener, plan()).await.unwrap();

        assert_eq!(id_of(&first), id_of(&second), "SC-17: one attempt for the same purchase");
        let requests = stub.requests();
        let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
        assert_eq!(methods, ["GET", "POST", "GET"], "the second press reads before it resumes");
        assert_eq!(requests.iter().filter(|r| r.path == "/v1/checkout/sessions").count(), 1, "one checkout session");
        assert_eq!(
            requests.iter().filter(|r| r.path.starts_with("/v1/checkout/sessions/cs_test_1")).count(),
            1,
            "exactly one reading of the open attempt"
        );
        assert_eq!(opener.opened().len(), 2, "both presses end on the payment page");
        assert_eq!(state.account.lock_attempts().await.len(), 1, "no second attempt was recorded");
    }

    // Review Focus 5: an attempt left waiting still counts as open. It must be read before a
    // new attempt starts, so an expired checkout does not leave a zombie attempt behind.
    #[tokio::test]
    async fn an_expired_open_attempt_is_read_before_a_new_one_starts() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_1")),
            Reply::json(200, &reading("cs_test_1", "expired", "unpaid", None)),
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_2")),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let first = start_purchase(&state, &opener, plan()).await.unwrap();
        let second = start_purchase(&state, &opener, plan()).await.unwrap();

        assert_ne!(id_of(&first), id_of(&second), "the closed attempt is not resumed");
        assert_eq!(serde_json::to_value(&second).unwrap()["session_id"], "cs_test_2");
        let requests = stub.requests();
        let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
        assert_eq!(methods, ["GET", "POST", "GET", "GET", "POST"]);
        assert!(requests[2].path.starts_with("/v1/checkout/sessions/cs_test_1"), "the open attempt is read first");
        assert!(requests[3].path.starts_with("/v1/prices"), "the catalogue is read for the new attempt");
        let attempts = state.account.lock_attempts().await;
        let old = attempts.iter().find(|a| a.id == id_of(&first)).expect("the old attempt is kept");
        assert_eq!(old.state, AttemptState::Expired { session_id: "cs_test_1".into() });
        assert_eq!(attempts.len(), 2);
    }

    /// A creation answer cut off before its body: the outcome is unknown, a transient failure
    /// that leaves the attempt `Creating` for a later resume.
    fn lost_creation(id: &str) -> Reply {
        Reply::json(200, &open_session(id)).truncated()
    }

    // The Creating resume path: a creation whose answers were all lost keeps the attempt and
    // its key, and the next Buy resumes exactly that attempt with exactly that key.
    #[tokio::test]
    async fn start_purchase_resumes_a_stored_creating_attempt() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_1")),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        assert!(start_purchase(&state, &opener, plan()).await.is_err(), "the lost answers leave the attempt resumable");
        let (id, key) = {
            let attempts = state.account.lock_attempts().await;
            assert_eq!(attempts.len(), 1);
            assert!(attempts[0].is_open(), "the attempt is still open");
            assert_eq!(attempts[0].state, AttemptState::Creating);
            (attempts[0].id.clone(), attempts[0].idempotency_key.clone())
        };

        let resumed = start_purchase(&state, &opener, plan()).await.unwrap();
        assert_eq!(id_of(&resumed), id, "the same attempt is resumed");
        assert_eq!(state_of(&resumed), "awaiting_payment");
        {
            let attempts = state.account.lock_attempts().await;
            assert_eq!(attempts.len(), 1, "no second attempt was recorded");
            assert_eq!(attempts[0].session_id(), Some("cs_test_1"), "one session, the replayed creation's");
        }
        let requests = stub.requests();
        let posts: Vec<&http_stub::Recorded> = requests.iter().filter(|r| r.method == "POST").collect();
        assert_eq!(posts.len(), 4, "three attempts of the lost creation plus the replay");
        for post in &posts {
            assert_eq!(post.header("idempotency-key"), Some(key.as_str()), "every send reuses the fixed key");
        }
        assert_eq!(opener.opened().len(), 1, "the page is opened once, when the resume gets its answer");
    }

    // A creation replayed after a crash may find a completed session with no page URL. The
    // reading applies instead of a protocol error, so the attempt fails and the same Buy starts
    // a new one instead of repeating the error forever.
    #[tokio::test]
    async fn a_replayed_creation_fails_a_completed_session() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            Reply::json(200, PRICES),
            Reply::json(200, &reading("cs_test_1", "complete", "unpaid", Some("requires_payment_method"))),
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_2")),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        assert!(start_purchase(&state, &opener, plan()).await.is_err());
        let second = start_purchase(&state, &opener, plan()).await.unwrap();
        assert_eq!(state_of(&second), "awaiting_payment", "the Buy starts a new attempt instead of failing forever");
        assert_eq!(serde_json::to_value(&second).unwrap()["session_id"], "cs_test_2");

        let attempts = state.account.lock_attempts().await;
        assert_eq!(attempts.len(), 2);
        let old = attempts.iter().find(|a| a.session_id() == Some("cs_test_1")).expect("the replayed attempt is kept");
        assert_eq!(old.state, AttemptState::Failed { session_id: "cs_test_1".into() }, "the completed session failed");
        assert!(!old.is_open());
    }

    // A replayed creation that reads as still settling leaves the attempt resumable; a later
    // replay whose payment succeeded confirms it.
    #[tokio::test]
    async fn a_replayed_creation_keeps_a_processing_session_open() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            Reply::json(200, PRICES),
            Reply::json(200, &reading("cs_test_1", "complete", "unpaid", Some("processing"))),
            Reply::json(200, PRICES),
            Reply::json(200, &reading("cs_test_1", "complete", "unpaid", Some("succeeded"))),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        assert!(start_purchase(&state, &opener, plan()).await.is_err());
        let id = { state.account.lock_attempts().await[0].id.clone() };

        let resumed = start_purchase(&state, &opener, plan()).await.unwrap();
        assert_eq!(id_of(&resumed), id, "still the same attempt");
        assert_eq!(state_of(&resumed), "creating", "a settling payment leaves the attempt resumable");

        let confirmed = advance_purchase(&state, &opener, &id, true).await.unwrap();
        assert_eq!(state_of(&confirmed), "confirmed", "a later replay whose payment succeeded confirms it");
        assert_eq!(serde_json::to_value(&confirmed).unwrap()["session_id"], "cs_test_1");
    }

    // A replayed creation that finds a lapsed session closes the attempt as expired, and the
    // same Buy starts a new one.
    #[tokio::test]
    async fn a_replayed_creation_expires_a_lapsed_session() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            lost_creation("cs_test_1"),
            Reply::json(200, PRICES),
            Reply::json(200, &reading("cs_test_1", "expired", "unpaid", None)),
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_2")),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        assert!(start_purchase(&state, &opener, plan()).await.is_err());
        let second = start_purchase(&state, &opener, plan()).await.unwrap();
        assert_eq!(state_of(&second), "awaiting_payment");
        assert_eq!(serde_json::to_value(&second).unwrap()["session_id"], "cs_test_2");

        let attempts = state.account.lock_attempts().await;
        assert_eq!(attempts.len(), 2);
        let old = attempts.iter().find(|a| a.session_id() == Some("cs_test_1")).expect("the replayed attempt is kept");
        assert_eq!(old.state, AttemptState::Expired { session_id: "cs_test_1".into() });
    }

    const SKILL_LISTING: &str = "11111111-1111-4111-8111-111111111111";

    /// Points both the payment gateway and the shared marketplace server at one loopback stub.
    fn skill_settings(paths: &Paths, base_url: &str) {
        let text = format!(
            r#"{{ "model_gateway": {{ "base_url": "{base_url}/v1", "contract": "v1" }},
              "payment_gateway": {{ "base_url": "{base_url}", "api_version": "2026-11-18.endive",
              "success_url": "https://pay.buddy.app/done", "cancel_url": "https://pay.buddy.app/cancelled",
              "currency": "USD" }} }}"#
        );
        std::fs::write(paths.settings_file(), text).unwrap();
    }

    fn skill() -> Purchase {
        Purchase::Skill { listing_id: SKILL_LISTING.into(), version_id: None }
    }

    fn entitlement_payload(state: &str) -> String {
        serde_json::json!({
            "data": [{
                "id": "44444444-4444-4444-8444-444444444444",
                "listing_id": SKILL_LISTING,
                "skill_id": "paid-skill",
                "title": "Paid helper",
                "version": 1,
                "kind": "paid",
                "state": state,
                "granted_at": "2026-12-25T10:00:00+00:00"
            }]
        })
        .to_string()
    }

    // T8.3: a paid skill checkout sends the contract's skill fields, no wallet fields, reads no
    // price catalogue, resumes one open attempt, and refreshes the server's entitlements when
    // paid. Only the server's entitlement read grants anything.
    #[tokio::test]
    async fn paid_skill_checkout_uses_the_contract_and_refreshes_server_entitlements() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, &open_session("cs_skill_1")),
            Reply::json(200, &reading("cs_skill_1", "open", "unpaid", None)),
            Reply::json(200, &reading("cs_skill_1", "complete", "paid", None)),
            Reply::json(200, &entitlement_payload("granted")),
        ])
        .await;
        skill_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let first = start_purchase(&state, &opener, skill()).await.unwrap();
        assert_eq!(state_of(&first), "awaiting_payment");
        let second = start_purchase(&state, &opener, skill()).await.unwrap();
        assert_eq!(id_of(&first), id_of(&second), "one idempotent attempt for the listing/version");
        let id = id_of(&first);

        let confirmed = advance_purchase(&state, &opener, &id, false).await.unwrap();
        assert_eq!(state_of(&confirmed), "confirmed");

        let requests = stub.requests();
        assert_eq!(requests.iter().filter(|r| r.method == "POST" && r.path == "/v1/checkout/sessions").count(), 1);
        assert!(requests.iter().all(|r| !r.path.starts_with("/v1/prices")), "a skill checkout never reads the pass/top-up catalogue");
        let post = requests.iter().find(|r| r.method == "POST").expect("the creation");
        let f: std::collections::BTreeMap<String, String> = url::form_urlencoded::parse(&post.body).into_owned().collect();
        assert_eq!(f["mode"], "payment");
        assert_eq!(f["client_reference_id"], "acct-test");
        assert_eq!(f["line_items[0][quantity]"], "1");
        assert_eq!(f["metadata[purchase]"], "skill");
        assert_eq!(f["metadata[listing_id]"], SKILL_LISTING);
        assert_eq!(f["metadata[attempt]"], id);
        assert_eq!(f["success_url"], "https://pay.buddy.app/done");
        assert_eq!(f["cancel_url"], "https://pay.buddy.app/cancelled");
        for absent in [
            "metadata[plan]",
            "metadata[version_id]",
            "line_items[0][price]",
            "line_items[0][price_data][currency]",
            "line_items[0][price_data][product]",
            "line_items[0][price_data][unit_amount]",
        ] {
            assert!(!f.contains_key(absent), "no wallet or guessed amount field: {absent}");
        }
        let entitlements = format!("{}/v1", stub.base);
        let (known, items, _) = state.marketplace.remembered_entitlements_at(&entitlements, Some("acct-test"), state.mono());
        assert!(known, "the confirmation refreshed the server's entitlements");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].state, "granted");
        assert_eq!(items[0].listing_id, SKILL_LISTING);
        assert_eq!(requests.iter().filter(|r| r.path == "/v1/marketplace/entitlements" && r.method == "GET").count(), 1);
        assert_eq!(open_urls(&opener).len(), 2, "both Buy presses end on the hosted page");
        let attempts = state.account.lock_attempts().await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].purchase, skill());
    }

    fn open_urls(opener: &TestOpener) -> Vec<url::Url> {
        opener.opened()
    }

    // The server is the only authority: a payment confirmation refreshes entitlements, and an
    // empty entitlement list stays empty (nothing granted locally); a revoked read is shown as
    // revoked, never as access.
    #[tokio::test]
    async fn paid_skill_confirmation_never_grants_without_the_server() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, &open_session("cs_skill_1")),
            Reply::json(200, &reading("cs_skill_1", "complete", "paid", None)),
            Reply::json(200, &entitlement_payload("revoked")),
        ])
        .await;
        skill_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();
        let started = start_purchase(&state, &opener, skill()).await.unwrap();
        let id = id_of(&started);
        let confirmed = advance_purchase(&state, &opener, &id, false).await.unwrap();
        assert_eq!(state_of(&confirmed), "confirmed");
        let entitlements = format!("{}/v1", stub.base);
        let (known, items, _) = state.marketplace.remembered_entitlements_at(&entitlements, Some("acct-test"), state.mono());
        assert!(known);
        assert_eq!(items[0].state, "revoked");
        assert_ne!(items[0].state, "granted", "a revoked entitlement is never access");
    }

    #[tokio::test]
    async fn paid_skill_checkout_maps_already_owned_and_conflict_refusals() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(400, r#"{"error":{"code":"invalid_request","message":"the account already owns this skill"}}"#),
            Reply::json(409, r#"{"error":{"code":"idempotency_conflict","message":"the client key was reused with a different checkout"}}"#),
            Reply::json(400, r#"{"error":{"code":"invalid_request","message":"the skill price does not match the server's listing"}}"#),
        ])
        .await;
        skill_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let owned = start_purchase(&state, &opener, skill()).await.unwrap_err();
        assert_eq!(owned.code, "already_owned", "a server already-owned refusal has its own words");
        assert_eq!(stub.requests().len(), 1);
        let conflict = start_purchase(&state, &opener, skill()).await.unwrap_err();
        assert_eq!(conflict.code, "protocol");
        let mismatch = start_purchase(&state, &opener, skill()).await.unwrap_err();
        assert_eq!(mismatch.code, "invalid_request");
        let attempts = state.account.lock_attempts().await;
        assert_eq!(attempts.len(), 3, "each refused attempt is closed and a new Buy starts a new one");
        assert!(attempts.iter().all(|a| matches!(a.state, AttemptState::Refused { .. })));
        assert_eq!(attempts[0].state, AttemptState::Refused { reason: "already_owned".into() });
        assert!(opener.opened().is_empty(), "a refused checkout opens no page and grants nothing");
    }

    // Expired and failed skill checkouts close the persisted attempt so a fresh Buy starts a
    // new checkout; a creating attempt resumes with its fixed key.
    #[tokio::test]
    async fn paid_skill_expired_failed_and_resume_states() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, &open_session("cs_skill_1")),
            Reply::json(200, &reading("cs_skill_1", "expired", "unpaid", None)),
            Reply::json(200, &open_session("cs_skill_2")),
            Reply::json(200, &reading("cs_skill_2", "complete", "unpaid", Some("requires_payment_method"))),
            Reply::json(200, &open_session("cs_skill_3")),
        ])
        .await;
        skill_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let first = start_purchase(&state, &opener, skill()).await.unwrap();
        let first_id = id_of(&first);
        let expired = advance_purchase(&state, &opener, &first_id, false).await.unwrap();
        assert_eq!(state_of(&expired), "expired");
        assert_eq!(serde_json::to_value(&expired).unwrap()["session_id"], "cs_skill_1");

        let second = start_purchase(&state, &opener, skill()).await.unwrap();
        assert_ne!(id_of(&second), first_id);
        let second_id = id_of(&second);
        let failed = advance_purchase(&state, &opener, &second_id, false).await.unwrap();
        assert_eq!(state_of(&failed), "failed");
        assert_eq!(serde_json::to_value(&failed).unwrap()["session_id"], "cs_skill_2");

        let third = start_purchase(&state, &opener, skill()).await.unwrap();
        assert_ne!(id_of(&third), second_id);
        assert_eq!(state_of(&third), "awaiting_payment");

        let attempts = state.account.lock_attempts().await;
        assert_eq!(attempts.len(), 3);
        assert_eq!(attempts[0].state, AttemptState::Expired { session_id: "cs_skill_1".into() });
        assert_eq!(attempts[1].state, AttemptState::Failed { session_id: "cs_skill_2".into() });
        assert_eq!(
            attempts[2].state,
            AttemptState::AwaitingPayment {
                session_id: "cs_skill_3".into(),
                checkout_url: "https://checkout.pay.buddy.app/c/cs_skill_3".into(),
                expires_at: Some(1_900_000_000),
            }
        );
    }

    // A closed `Failed` attempt is part of the purchase record: a restart reads it back as
    // failed and never as something still waiting.
    #[tokio::test]
    async fn the_failed_state_survives_a_restart() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let stub = Stub::start(vec![
            Reply::json(200, PRICES),
            Reply::json(200, &open_session("cs_test_1")),
            Reply::json(200, &reading("cs_test_1", "complete", "unpaid", Some("canceled"))),
        ])
        .await;
        payment_settings(&paths, &stub.base);
        let state = state_with(paths);
        let opener = TestOpener::new();

        let started = start_purchase(&state, &opener, Purchase::TopUp { amount_cents: 1_200 }).await.unwrap();
        let id = id_of(&started);
        let failed = advance_purchase(&state, &opener, &id, false).await.unwrap();
        assert_eq!(state_of(&failed), "failed");
        let file = state.paths.purchases();
        drop(state);

        let reopened = crate::account::Account::open(file);
        let attempts = reopened.lock_attempts().await;
        let stored = attempts.iter().find(|a| a.id == id).expect("the attempt survives the restart");
        assert_eq!(stored.state, AttemptState::Failed { session_id: "cs_test_1".into() });
        assert!(!stored.is_open());
    }
}
