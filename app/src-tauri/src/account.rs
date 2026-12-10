//! What the person has paid for, and buying more.
//!
//! The app never grants access. It shows the server's last word (the cloud pass and the
//! credit balance, fetched from the model gateway) and starts purchases at the payment
//! gateway. A purchase completes when the server receives the payment gateway's signed event
//! and fulfils the order; the app only watches for that. Returning from the payment page
//! proves nothing and changes nothing.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::paths::write_atomically;
use crate::settings::{Connections, Setup};
use buddy_account::{CLOUD_PASS_PLANS, CreditState, Entitlements, MicroUsd, PassAllowance, PlanKey, TimePassState};
use gateway_models::{ActivityEntry, ActivityKind, ActivityPage, Allowance};
use gateway_payments::{
    AttemptState, Catalogue, CheckoutLine, Offer, PaymentError, PaymentGateway, PlanPricing, Purchase, PurchaseAttempt, TOP_UP_LOOKUP_KEY,
    offer_for_plan, safe_checkout_url, top_up_product,
};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

/// Attempts kept on disk. Closed ones beyond this are forgotten oldest first; open ones never.
const KEEP_ATTEMPTS: usize = 50;
/// Transient failures retried once each, with the same idempotency key, before giving up.
const CREATE_TRIES: usize = 3;
/// Rows per activity read. The contract allows 1..=100; a short first page keeps "load more"
/// meaningful.
const ACTIVITY_PAGE: u8 = 20;

pub struct Account {
    entitlements: Mutex<Entitlements>,
    /// Held across a network call so two polls of one attempt cannot interleave.
    attempts: tokio::sync::Mutex<Vec<PurchaseAttempt>>,
    /// When the activity list was last read successfully, so a failed read can report the
    /// age of the last known list instead of pretending it is empty.
    activity: Mutex<ActivityRead>,
    file: PathBuf,
    /// False when the file could not be read safely: never overwrite it in that case.
    writable: AtomicBool,
}

#[derive(Serialize, Deserialize)]
struct AttemptsFile {
    version: u32,
    attempts: Vec<PurchaseAttempt>,
}

/// Read before the full file: a newer version may hold an attempt state this build cannot
/// parse, and must be kept untouched rather than treated as corruption.
#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

#[derive(Serialize)]
pub struct PlanView {
    key: &'static str,
    months: u32,
    /// `offered` with the gateway's amount, or `not_offered` with the reason. The owner's
    /// table is only the yardstick; a plan is never shown at an amount the gateway did not
    /// return.
    #[serde(flatten)]
    offer: Offer,
}

#[derive(Serialize)]
pub struct TopUpView {
    min_cents: i64,
    max_cents: i64,
    offered: bool,
}

/// The pass allowance as the interface sees it: the share used and the reset instant only.
/// The dollar figures stay in the shell (OQ-10).
#[derive(Serialize)]
pub struct AllowanceView {
    share_used_percent: u8,
    resets_at: i64,
}

#[derive(Serialize)]
pub struct EntitlementsView {
    time_pass: TimePassState,
    pass_seconds_left: Option<i64>,
    credits: CreditState,
    allowance: Option<AllowanceView>,
    age_secs: Option<f64>,
}

impl EntitlementsView {
    fn from_entitlements(e: &Entitlements, monotonic_now: f64) -> EntitlementsView {
        let fetched = e.server_time != 0;
        EntitlementsView {
            time_pass: e.time_pass,
            pass_seconds_left: e.pass_seconds_left(monotonic_now),
            credits: e.credits,
            allowance: e.allowance.map(|a| AllowanceView { share_used_percent: a.share_used_percent(), resets_at: a.resets_at }),
            age_secs: fetched.then(|| e.age_secs(monotonic_now)),
        }
    }
}

/// When the activity list was last read successfully, for the age a failed read reports.
#[derive(Default)]
struct ActivityRead {
    last_success: Option<f64>,
}

impl ActivityRead {
    fn recorded(&mut self, monotonic_now: f64) {
        self.last_success = Some(monotonic_now);
    }

    /// A failed read: unknown, with the last successful read's age if there was one.
    fn unknown(&self, monotonic_now: f64) -> ActivityView {
        ActivityView::unknown(self.last_success.map(|at| monotonic_now - at))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActivityState {
    Known,
    Unknown,
}

/// The route an activity row belongs to, as the list shows it. The server's own string is
/// matched here and never crosses into the interface; an unknown route reads `other`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActivityRoute {
    TimePass,
    Metered,
    Other,
}

impl ActivityRoute {
    fn parse(route: Option<&str>) -> Option<ActivityRoute> {
        Some(match route? {
            "" => return None,
            "time_pass" => ActivityRoute::TimePass,
            "metered" => ActivityRoute::Metered,
            _ => ActivityRoute::Other,
        })
    }
}

/// One row of the activity list: the server's signed amount and kind, a route in the app's own
/// vocabulary, and a traceable cause. No prompt or answer text, no balance, no vendor names.
#[derive(Serialize)]
struct ActivityEntryView {
    id: String,
    at: i64,
    kind: ActivityKind,
    amount_micro_usd: i64,
    route: Option<ActivityRoute>,
    cause: Option<String>,
}

impl From<ActivityEntry> for ActivityEntryView {
    fn from(entry: ActivityEntry) -> ActivityEntryView {
        ActivityEntryView {
            id: entry.id,
            at: entry.at,
            kind: entry.kind,
            amount_micro_usd: entry.amount_micro_usd,
            route: ActivityRoute::parse(entry.route.as_deref()),
            // The contract says a cause is vendor-free; the app still refuses one that names
            // a vendor, as it does for a remote model's name (D-012).
            cause: entry.cause.filter(|cause| !crate::models::names_a_vendor(cause)),
        }
    }
}

/// The activity as the interface sees it. `Unknown` means the last read failed: the list says
/// it does not know, with the last successful read's age, never that there is nothing.
#[derive(Serialize)]
pub struct ActivityView {
    state: ActivityState,
    entries: Vec<ActivityEntryView>,
    next_cursor: Option<String>,
    age_secs: Option<f64>,
}

impl ActivityView {
    fn known(page: ActivityPage) -> ActivityView {
        ActivityView {
            state: ActivityState::Known,
            entries: page.data.into_iter().map(ActivityEntryView::from).collect(),
            next_cursor: page.next_cursor,
            age_secs: Some(0.0),
        }
    }

    fn unknown(age_secs: Option<f64>) -> ActivityView {
        ActivityView { state: ActivityState::Unknown, entries: Vec::new(), next_cursor: None, age_secs }
    }
}

/// The server's allowance in the app's own money type; the values are never rounded here.
fn pass_allowance(allowance: Option<Allowance>) -> Option<PassAllowance> {
    allowance.map(|a| PassAllowance { limit: MicroUsd(a.limit_micro_usd), used: MicroUsd(a.used_micro_usd), resets_at: a.resets_at })
}

/// An attempt as the interface sees it: no idempotency key, no account id.
#[derive(Serialize)]
pub struct AttemptView {
    id: String,
    purchase: Purchase,
    created_at: i64,
    #[serde(flatten)]
    state: AttemptState,
}

#[derive(Serialize)]
pub struct AccountOverview {
    signed_in: bool,
    account_id: Option<String>,
    payments: Setup,
    plans: Vec<PlanView>,
    top_up: TopUpView,
    entitlements: EntitlementsView,
    attempts: Vec<AttemptView>,
}

impl From<&PurchaseAttempt> for AttemptView {
    fn from(a: &PurchaseAttempt) -> Self {
        AttemptView { id: a.id.clone(), purchase: a.purchase.clone(), created_at: a.created_at, state: a.state.clone() }
    }
}

impl Account {
    pub fn open(file: PathBuf) -> Account {
        let mut writable = true;
        let attempts = match std::fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice::<VersionOnly>(&bytes) {
                Ok(v) if v.version > 1 => {
                    warning!("purchase record version {} is newer than this build; keeping it untouched", v.version);
                    writable = false;
                    Vec::new()
                }
                _ => match serde_json::from_slice::<AttemptsFile>(&bytes) {
                    Ok(f) => f.attempts,
                    Err(e) => {
                        // Keep the unreadable file for support instead of overwriting it. If it
                        // cannot be moved aside, refuse to write anything over it.
                        warning!("purchase record unreadable ({e}); keeping it aside");
                        if let Err(rename_error) = std::fs::rename(&file, file.with_extension("unreadable.json")) {
                            warning!("could not set the unreadable purchase record aside ({rename_error}); it will not be overwritten");
                            writable = false;
                        }
                        Vec::new()
                    }
                },
            },
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                // A locked or unreadable file is not an empty one. Starting with no attempts and
                // saving would erase the open purchase (and its idempotency key).
                warning!("could not read the purchase record ({e}); it will not be overwritten");
                writable = false;
                Vec::new()
            }
        };
        Account {
            entitlements: Mutex::new(Entitlements::unknown()),
            attempts: tokio::sync::Mutex::new(attempts),
            activity: Mutex::new(ActivityRead::default()),
            file,
            writable: AtomicBool::new(writable),
        }
    }

    pub fn entitlements(&self) -> Entitlements {
        *self.entitlements.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save(&self, attempts: &mut Vec<PurchaseAttempt>) -> Result<(), String> {
        if !self.writable.load(Ordering::Relaxed) {
            return Err("the purchase record could not be read safely and is kept untouched".into());
        }
        // Oldest first, so the first closed ones are the oldest closed ones.
        let mut excess = attempts.len().saturating_sub(KEEP_ATTEMPTS);
        attempts.retain(|a| {
            if excess > 0 && !a.is_open() {
                excess -= 1;
                false
            } else {
                true
            }
        });
        let file = AttemptsFile { version: 1, attempts: attempts.clone() };
        match serde_json::to_vec_pretty(&file) {
            Ok(bytes) => write_atomically(&self.file, &bytes).map_err(|e| format!("could not save the purchase record: {e:#}"))?,
            Err(e) => return Err(format!("could not encode the purchase record: {e}")),
        }
        Ok(())
    }

    /// Asks the model gateway for the pass and the balance. A part that fails becomes
    /// "unknown", never "none": the interface must not say a paid pass is missing because
    /// the network blinked.
    pub async fn refresh_entitlements(&self, state: &AppState) {
        let connections = state.connections();
        let Some(gateway) = connections.model_gateway.clone() else {
            *self.entitlements.lock().unwrap_or_else(|p| p.into_inner()) = Entitlements::unknown();
            return;
        };
        let (pass, credits) = tokio::join!(gateway.time_pass(), gateway.credits());
        let received_at = state.mono();
        let mut server_time = crate::life::now() as i64;
        let (time_pass, allowance) = match pass {
            Ok(p) => {
                server_time = p.server_time;
                let state = match (p.active, p.expires_at) {
                    (true, Some(expires_at)) => TimePassState::Active { expires_at },
                    (false, expired_at) => TimePassState::Inactive { expired_at },
                    (true, None) => {
                        warning!("time pass reported active without an end");
                        TimePassState::Unknown
                    }
                };
                (state, pass_allowance(p.allowance))
            }
            Err(e) => {
                info!("time pass unknown: {:?} {}", e.kind, e.detail);
                // A failed fetch leaves the allowance unknown too: never "not exhausted".
                (TimePassState::Unknown, None)
            }
        };
        let credits = match credits {
            Ok(c) => match MicroUsd::from_usd(c.total_credits - c.total_usage) {
                Some(remaining) => CreditState::Balance { remaining },
                None => {
                    warning!("credit balance out of range");
                    CreditState::Unknown
                }
            },
            Err(e) => {
                info!("credit balance unknown: {:?} {}", e.kind, e.detail);
                CreditState::Unknown
            }
        };
        *self.entitlements.lock().unwrap_or_else(|p| p.into_inner()) = Entitlements { time_pass, credits, allowance, server_time, received_at };
    }

    /// The server's activity list, newest first. A failed read is unknown with the age of the
    /// last successful read; it is never an empty list.
    async fn activity(&self, state: &AppState, cursor: Option<&str>) -> ActivityView {
        let Some(gateway) = state.connections().model_gateway.clone() else {
            return self.activity_unknown(state);
        };
        match gateway.activity(cursor, ACTIVITY_PAGE).await {
            Ok(page) => {
                self.activity.lock().unwrap_or_else(|p| p.into_inner()).recorded(state.mono());
                ActivityView::known(page)
            }
            Err(e) => {
                info!("activity unknown: {:?} {}", e.kind, e.detail);
                self.activity_unknown(state)
            }
        }
    }

    fn activity_unknown(&self, state: &AppState) -> ActivityView {
        self.activity.lock().unwrap_or_else(|p| p.into_inner()).unknown(state.mono())
    }

    async fn overview(&self, state: &AppState) -> AccountOverview {
        let connections = state.connections();
        // Re-read on every refresh (T2.1): an offer is what the gateway says now, not a
        // value cached when the app started.
        let catalogue = read_prices(&connections).await;
        let currency = connections.payment_gateway.as_ref().map(|g| g.config().currency.clone()).unwrap_or_default();
        let plans = CLOUD_PASS_PLANS
            .iter()
            .map(|p| PlanView {
                key: p.key.as_str(),
                months: p.months,
                offer: catalogue.offer(PlanPricing { lookup_key: p.key.as_str(), owner_amount_cents: p.price.0 }, &currency),
            })
            .collect();
        let limits = connections.top_up;
        let top_up = TopUpView { min_cents: limits.min.0, max_cents: limits.max.0, offered: catalogue.top_up_product(&currency).is_some() };
        let e = self.entitlements();
        let entitlements = EntitlementsView::from_entitlements(&e, state.mono());
        let account_id = state.session.as_ref().map(|s| s.account_id.clone());
        let attempts = self.attempts.lock().await;
        let mut attempts: Vec<AttemptView> = attempts.iter().filter(|a| Some(&a.account_id) == account_id.as_ref()).map(AttemptView::from).collect();
        attempts.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        AccountOverview {
            signed_in: state.session.is_some(),
            account_id,
            payments: connections.payments.clone(),
            plans,
            top_up,
            entitlements,
            attempts,
        }
    }
}

#[tauri::command]
pub async fn account_overview(state: State<'_, Arc<AppState>>) -> Result<AccountOverview, CmdError> {
    if state.session.is_some() && state.account.entitlements().server_time == 0 {
        state.account.refresh_entitlements(&state).await;
    }
    Ok(state.account.overview(&state).await)
}

#[tauri::command]
pub async fn account_refresh(state: State<'_, Arc<AppState>>) -> Result<AccountOverview, CmdError> {
    state.reload_connections();
    state.account.refresh_entitlements(&state).await;
    Ok(state.account.overview(&state).await)
}

/// One page of the person's server activity, newest first. `cursor` is the server's opaque
/// next-page cursor; no cursor asks for the newest page. A failed read answers `unknown` with
/// the last successful read's age, never an empty list.
#[tauri::command]
pub async fn account_activity(state: State<'_, Arc<AppState>>, cursor: Option<String>) -> Result<ActivityView, CmdError> {
    let cursor = cursor.as_deref().filter(|cursor| !cursor.is_empty());
    Ok(state.account.activity(&state, cursor).await)
}

#[tauri::command]
pub async fn purchase_plan(app: AppHandle, state: State<'_, Arc<AppState>>, plan: String) -> Result<AttemptView, CmdError> {
    let key = PlanKey::parse(&plan).ok_or(CmdError::new("internal"))?;
    start(&app, &state, Purchase::TimePass { plan: key.as_str().to_owned() }).await
}

#[tauri::command]
pub async fn purchase_top_up(app: AppHandle, state: State<'_, Arc<AppState>>, amount: String) -> Result<AttemptView, CmdError> {
    ready(&state)?;
    let cents = state.connections().top_up.read(&amount)?;
    start(&app, &state, Purchase::TopUp { amount_cents: cents.0 }).await
}

/// Checks an attempt with the payment gateway and records what it says.
#[tauri::command]
pub async fn purchase_poll(app: AppHandle, state: State<'_, Arc<AppState>>, attempt_id: String) -> Result<AttemptView, CmdError> {
    advance(&app, &state, &attempt_id, false).await
}

/// Opens the payment page of an open attempt again (creating it first if that never finished).
#[tauri::command]
pub async fn purchase_resume(app: AppHandle, state: State<'_, Arc<AppState>>, attempt_id: String) -> Result<AttemptView, CmdError> {
    advance(&app, &state, &attempt_id, true).await
}

fn ready(state: &AppState) -> Result<(String, Arc<PaymentGateway>), CmdError> {
    let session = state.session.as_ref().ok_or(CmdError::new("not_signed_in"))?;
    let gateway = state.connections().payment_gateway.clone().ok_or(CmdError::new("payments_not_configured"))?;
    Ok((session.account_id.clone(), gateway))
}

/// The gateway lookup keys of everything the app sells: every plan's key and the top-up.
fn lookup_keys() -> Vec<&'static str> {
    CLOUD_PASS_PLANS.iter().map(|plan| plan.key.as_str()).chain(std::iter::once(TOP_UP_LOOKUP_KEY)).collect()
}

/// The catalogue as last read. A failed reading offers nothing: "not offered yet" is the
/// honest state, never the owner's table used as a guessed amount.
async fn read_prices(connections: &Connections) -> Catalogue {
    let Some(gateway) = connections.payment_gateway.as_deref() else {
        return Catalogue::unreadable();
    };
    let keys = lookup_keys();
    match gateway.prices(&keys).await {
        Ok(prices) => Catalogue::read(prices),
        Err(e) => {
            info!("prices unknown: {:?} {}", e.kind, e.detail);
            Catalogue::unreadable()
        }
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
    }
}

async fn start(app: &AppHandle, state: &AppState, purchase: Purchase) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    // Re-read before every Buy: the line carries the gateway's own identifiers.
    let line = match checkout_line(&gateway, &purchase).await {
        Ok(line) => line,
        Err(CheckoutLineError::NotOffered) => return Err(CmdError::new("not_offered")),
        Err(CheckoutLineError::Gateway(e)) => return Err(failure(&e)),
    };
    let mut attempt = PurchaseAttempt::new(purchase, account_id, crate::life::now() as i64);
    let mut attempts = state.account.attempts.lock().await;
    // Recorded before anything is sent: if the app dies mid-request, the same key is reused.
    // If it cannot be recorded, nothing is sent: an in-memory key the app cannot recover is
    // not a durable idempotency key.
    attempts.push(attempt.clone());
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
        attempts.retain(|a| a.id != attempt.id);
        return Err(CmdError::new("purchase_not_saved"));
    }
    let result = create(&gateway, &line, &mut attempt).await;
    if let Some(stored) = attempts.iter_mut().find(|a| a.id == attempt.id) {
        *stored = attempt.clone();
    }
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    open_checkout(app, &attempt);
    Ok((&attempt).into())
}

async fn advance(app: &AppHandle, state: &AppState, attempt_id: &str, reopen: bool) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    let mut attempts = state.account.attempts.lock().await;
    let stored = attempts.iter_mut().find(|a| a.id == attempt_id && a.account_id == account_id).ok_or(CmdError::new("unknown_attempt"))?;
    let result = match stored.state.clone() {
        AttemptState::Creating => match checkout_line(&gateway, &stored.purchase).await {
            Ok(line) => create(&gateway, &line, stored).await,
            Err(CheckoutLineError::NotOffered) => {
                let refused = CmdError::new("not_offered");
                stored.refuse(refused.code);
                Err(refused)
            }
            // A catalogue that could not be read leaves the attempt resumable, exactly as a
            // transient creation failure does: the person can try again later.
            Err(CheckoutLineError::Gateway(e)) => Err(failure(&e)),
        },
        AttemptState::AwaitingPayment { session_id, .. } => match gateway.retrieve_checkout_session(&session_id).await {
            Ok(session) => stored.observe(&session).map_err(|e| failure(&e)),
            Err(e) => Err(failure(&e)),
        },
        AttemptState::Confirmed { .. } | AttemptState::Expired { .. } | AttemptState::Refused { .. } => Ok(()),
    };
    let attempt = stored.clone();
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    match &attempt.state {
        AttemptState::AwaitingPayment { .. } if reopen => open_checkout(app, &attempt),
        // Paid: the server fulfils on its signed event; fetch what it now says.
        AttemptState::Confirmed { .. } => state.account.refresh_entitlements(state).await,
        _ => {}
    }
    Ok((&attempt).into())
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
    CmdError::from(e)
}

fn open_checkout(app: &AppHandle, attempt: &PurchaseAttempt) {
    let AttemptState::AwaitingPayment { checkout_url, .. } = &attempt.state else { return };
    match safe_checkout_url(checkout_url) {
        Ok(url) => {
            if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
                warning!("could not open the payment page: {e}");
            }
        }
        Err(e) => warning!("refused to open a payment page: {}", e.detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_payments::{NotOffered, Price};

    // A catalogue that could not be read offers nothing: the interface reads "not offered
    // yet" and the person can refresh, rather than seeing an amount nobody gave.
    #[test]
    fn prices_unreachable_means_not_offered_not_guessed() {
        let unreadable = Catalogue::unreadable();
        let plan = PlanPricing { lookup_key: "cloud_pass_1m", owner_amount_cents: 500 };
        assert_eq!(unreadable.offer(plan, "usd"), Offer::NotOffered(NotOffered::Unreachable));
        assert_eq!(unreadable.top_up_product("usd"), None);

        // The owner's table is not a fallback amount: only a returned price is an offer.
        let readable = Catalogue::read(vec![Price {
            id: "price_1".into(),
            lookup_key: Some("cloud_pass_1m".into()),
            unit_amount: Some(500),
            currency: "usd".into(),
            active: true,
            product: None,
        }]);
        assert_eq!(readable.offer(plan, "usd"), Offer::Offered { price_id: "price_1".into(), amount_cents: 500 });
    }

    // The shape the Nuxt `Plan` type mirrors: the state carries the amount or the reason.
    #[test]
    fn a_plan_view_reads_offered_or_not_offered() {
        let offered = PlanView { key: "cloud_pass_1m", months: 1, offer: Offer::Offered { price_id: "price_1".into(), amount_cents: 500 } };
        assert_eq!(
            serde_json::to_value(offered).unwrap(),
            serde_json::json!({"key":"cloud_pass_1m","months":1,"state":"offered","price_id":"price_1","amount_cents":500})
        );
        let inactive = PlanView { key: "cloud_pass_3m", months: 3, offer: Offer::NotOffered(NotOffered::Inactive) };
        assert_eq!(
            serde_json::to_value(inactive).unwrap(),
            serde_json::json!({"key":"cloud_pass_3m","months":3,"state":"not_offered","reason":"inactive"})
        );
    }

    #[test]
    fn the_attempt_view_hides_the_key_and_the_account() {
        let attempt = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "acct_1", 10);
        let view = serde_json::to_value(AttemptView::from(&attempt)).unwrap();
        assert_eq!(view["state"], "creating");
        assert_eq!(view["purchase"]["kind"], "top_up");
        assert!(view.get("idempotency_key").is_none() && view.get("account_id").is_none());
    }

    #[test]
    fn an_unreadable_record_is_kept_aside_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        std::fs::write(&file, "{ broken").unwrap();
        let account = Account::open(file.clone());
        assert!(!file.exists());
        assert!(dir.join("purchases.unreadable.json").exists());
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        account.save(&mut attempts).unwrap();
        let again = Account::open(file);
        assert_eq!(again.attempts.try_lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_newer_record_is_kept_and_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        let original = r#"{"version":2,"attempts":[]}"#;
        std::fs::write(&file, original).unwrap();
        let account = Account::open(file.clone());
        assert!(!account.writable.load(std::sync::atomic::Ordering::Relaxed));
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        assert!(account.save(&mut attempts).is_err(), "a newer file is never written over");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original, "the newer file is untouched");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_locked_or_unreadable_file_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        std::fs::create_dir_all(&file).unwrap();
        let account = Account::open(file.clone());
        assert!(!account.writable.load(std::sync::atomic::Ordering::Relaxed));
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        assert!(account.save(&mut attempts).is_err(), "a locked file is never written over");
        assert!(file.is_dir(), "the unreadable path is left where it was");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_server_allowance_parses_into_the_entitlements() {
        let parsed = pass_allowance(Some(Allowance { limit_micro_usd: 2_000_000, used_micro_usd: 450_000, resets_at: 1_802_592_000 }));
        assert_eq!(parsed, Some(PassAllowance { limit: MicroUsd(2_000_000), used: MicroUsd(450_000), resets_at: 1_802_592_000 }));
        assert_eq!(pass_allowance(None), None, "a gateway without an allowance leaves it unknown");
    }

    #[test]
    fn the_allowance_view_carries_the_share_and_reset_but_not_the_amounts() {
        let e = Entitlements {
            time_pass: TimePassState::Active { expires_at: 2_000 },
            credits: CreditState::Unknown,
            allowance: Some(PassAllowance { limit: MicroUsd(2_000_000), used: MicroUsd(900_000), resets_at: 1_500 }),
            server_time: 1_000,
            received_at: 10.0,
        };
        let view = serde_json::to_value(EntitlementsView::from_entitlements(&e, 10.0)).unwrap();
        assert_eq!(view["allowance"], serde_json::json!({"share_used_percent": 45, "resets_at": 1500}));
        let text = view["allowance"].to_string();
        assert!(
            !text.contains("limit") && !text.contains("900000") && !text.contains("2000000"),
            "OQ-10: no dollar figures cross into the interface: {text}"
        );
    }

    // A failed activity read is unknown, never an empty list: the interface says it does not
    // know, and how old the last successful read is.
    #[test]
    fn activity_failures_read_unknown_not_empty() {
        let mut read = ActivityRead::default();
        let never = serde_json::to_value(read.unknown(5.0)).unwrap();
        assert_eq!(never["state"], "unknown");
        assert_eq!(never["entries"], serde_json::json!([]));
        assert_eq!(never["next_cursor"], serde_json::Value::Null);
        assert_eq!(never["age_secs"], serde_json::Value::Null, "no successful read yet, so no age");

        read.recorded(10.0);
        let failed = read.unknown(70.0);
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["state"], "unknown");
        assert_eq!(json["entries"], serde_json::json!([]), "the old page is not passed off as current");
        assert_eq!(json["age_secs"], 60.0, "the last successful read's age is reported");
    }

    // The list carries the server's signed amount and kind, its route as a word, and no
    // vendor text: an unknown route reads "other" and a cause naming a vendor is dropped.
    #[test]
    fn activity_entries_keep_the_sign_and_never_name_a_vendor() {
        let view = ActivityView::known(ActivityPage {
            data: vec![
                ActivityEntry {
                    id: "act-1".into(),
                    at: 10,
                    kind: ActivityKind::UsageDay,
                    amount_micro_usd: -1_500_000,
                    route: Some("metered".into()),
                    cause: Some("usage_42".into()),
                },
                ActivityEntry {
                    id: "act-2".into(),
                    at: 9,
                    kind: ActivityKind::Refund,
                    amount_micro_usd: 250_000,
                    route: Some("openrouter-fallback".into()),
                    cause: Some("Stripe refund".into()),
                },
                ActivityEntry { id: "act-3".into(), at: 8, kind: ActivityKind::Other, amount_micro_usd: 0, route: None, cause: None },
            ],
            next_cursor: None,
        });
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["state"], "known");
        assert_eq!(json["entries"][0]["kind"], "usage_day");
        assert_eq!(json["entries"][0]["amount_micro_usd"], -1_500_000, "the sign is kept");
        assert_eq!(json["entries"][0]["route"], "metered");
        assert_eq!(json["entries"][0]["cause"], "usage_42");
        assert_eq!(json["entries"][1]["route"], "other", "a route string never reaches the interface as sent");
        assert_eq!(json["entries"][1]["cause"], serde_json::Value::Null, "a cause naming a vendor is dropped");
        assert_eq!(json["entries"][2]["kind"], "other", "an unknown kind is kept as other");
        assert_eq!(json["next_cursor"], serde_json::Value::Null);

        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["age_secs", "entries", "next_cursor", "state"], "no balance and no other field crosses into the interface");
    }

    #[test]
    fn open_attempts_are_never_pruned() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let account = Account::open(dir.join("purchases.json"));
        let mut attempts: Vec<PurchaseAttempt> = (0..80)
            .map(|i| {
                let mut a = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", i);
                if i % 2 == 0 {
                    a.refuse("test");
                }
                a
            })
            .collect();
        account.save(&mut attempts).unwrap();
        assert_eq!(attempts.iter().filter(|a| a.is_open()).count(), 40, "every open attempt survives");
        assert!(attempts.len() < 80);
        let _ = std::fs::remove_dir_all(dir);
    }
}
