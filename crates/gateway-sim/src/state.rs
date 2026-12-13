//! The sim's shared state: configuration, the wallet ledger, the model book, the accounts,
//! injected faults and the request counter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::identity::{IdentityBook, SIM_ACCOUNT_ID, SIM_BUDDY_ID, SIM_CLIENT_ID};
use crate::ledger::{Ledger, Violation};
use crate::models::{ModelBook, SettleError};
use crate::payments::PaymentsBook;
use crate::processor::{ProcessorBook, WebhookFaults};

/// A model route. The names are the server design's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    TimePass,
    #[default]
    Metered,
}

impl Route {
    /// The route's name as the wire and the design's fields spell it.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Route::TimePass => "time_pass",
            Route::Metered => "metered",
        }
    }
}

/// One row of the server's plan table, the authority for a pass price.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimPlan {
    pub key: String,
    pub months: u32,
    pub price_cents: i64,
    pub currency: String,
    pub lookup_key: String,
    pub active: bool,
}

/// One catalogue model the sim offers.
///
/// Rates are the sim's upstream cost, integer micro-dollars per million tokens. They stay
/// server-side: the client sees a price, never the cost behind it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimModel {
    pub public_id: String,
    pub display_name: String,
    pub route: Route,
    pub offered: bool,
    /// The operations this model offers. The sim implements `chat`; a model that does not
    /// list it is refused for a chat request (the design's *Resolve*, step 2).
    pub allowed_operations: Vec<String>,
    pub max_output_tokens: u64,
    pub context_length: u64,
    pub prompt_rate_micro_per_mtok: i64,
    pub completion_rate_micro_per_mtok: i64,
    pub supported_parameters: Vec<String>,
    /// Regions the model's terms do not serve. A session that reports one of them is
    /// refused 403 (the design's *Region*, step 3).
    #[serde(default)]
    pub restricted_regions: Vec<String>,
}

impl SimModel {
    /// The route the gateway actually serves this model on. A catalogue model whose upstream
    /// rate is above the pass ceiling is metered, whatever its configured route says: the
    /// pass covers only models under its ceiling (server design, section 6.4).
    pub fn effective_route(&self, settings: &ServerSettings) -> Route {
        let highest_rate = self.prompt_rate_micro_per_mtok.max(self.completion_rate_micro_per_mtok);
        if self.route == Route::TimePass && highest_rate > settings.pass_model_ceiling_micro_usd_per_mtok { Route::Metered } else { self.route }
    }
}

/// The server-side settings a scenario starts the sim with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub currency: String,
    /// The pass's upstream-cost ceiling in one window. A test value, not a sold level (OQ-10).
    pub allowance_limit_micro: i64,
    /// The highest upstream rate, in integer micro-dollars per million tokens, a model may
    /// have and still be sold on the pass (server design, section 6.4). A catalogue model
    /// above it is served as metered. A test value; the owner sets the real one.
    pub pass_model_ceiling_micro_usd_per_mtok: i64,
    /// Thirty days: the allowance window counted from the chain's start.
    pub allowance_window_secs: i64,
    pub top_up_min_cents: i64,
    pub top_up_max_cents: i64,
    /// The webhook timestamp tolerance, the processor contract's five minutes.
    pub webhook_tolerance_secs: i64,
    /// The marketplace split in basis points: 75% to the publisher by default.
    pub publisher_share_bp: u16,
    /// The policy's target margin in basis points. The sim prices with this and no other
    /// section 6.3 term: supplier and payment pools are zero, so the per-request price is
    /// `cost / (1 - margin)`, rounded up. The real policy version is the server's.
    pub price_margin_bp: u16,
    /// How long a reservation holds the wallet or the allowance before the sweeper expires it.
    pub reservation_ttl_secs: i64,
    /// Per-account chat requests allowed in a sliding minute.
    pub requests_per_minute: u32,
    pub max_concurrent_per_account: u32,
    pub max_concurrent_per_buddy: u32,
    /// Daily and monthly spend caps in upstream... customer micro-dollars. `None` is no cap.
    pub daily_spend_cap_micro: Option<i64>,
    pub monthly_spend_cap_micro: Option<i64>,
    /// The processor's percentage fee in basis points and its fixed fee in cents: the sim's
    /// test values, not a vendor's live table. The real fee comes from the balance
    /// transaction (server design, section 9.3).
    pub processor_fee_bp: u16,
    pub processor_fee_fixed_cents: i64,
    /// The webhook signing secrets the gateway accepts. Two values while a secret rotates;
    /// the events carry an HMAC-SHA256 under the processor's signing secret.
    pub webhook_secrets: Vec<String>,
    /// How long a checkout session can be paid. The control endpoint's `expire` action ends
    /// one early; the sim does not sweep expired sessions on its own.
    pub checkout_session_ttl_secs: i64,
    /// The product identifier a free-amount top-up is sold as.
    pub top_up_product: String,
    /// The identity service's one registered public client. The P4a client is configured
    /// with this id; a request that names another is refused.
    pub identity_client_id: String,
    /// The test account `authorize` approves at once, and the Buddy its token names.
    pub identity_account_id: String,
    pub identity_buddy_id: String,
    /// The access and refresh token lifetimes in seconds. The control endpoint changes them
    /// for the tokens issued afterwards (SC-51 uses a short access token).
    pub identity_access_ttl_secs: i64,
    pub identity_refresh_ttl_secs: i64,
}

impl Default for ServerSettings {
    fn default() -> ServerSettings {
        ServerSettings {
            currency: "usd".to_owned(),
            allowance_limit_micro: 10_000_000,
            pass_model_ceiling_micro_usd_per_mtok: 10_000_000,
            allowance_window_secs: 30 * 24 * 60 * 60,
            top_up_min_cents: 500,
            top_up_max_cents: 50_000,
            webhook_tolerance_secs: 300,
            publisher_share_bp: 7_500,
            price_margin_bp: 3_000,
            reservation_ttl_secs: 300,
            requests_per_minute: 120,
            max_concurrent_per_account: 8,
            max_concurrent_per_buddy: 32,
            daily_spend_cap_micro: None,
            monthly_spend_cap_micro: None,
            processor_fee_bp: 300,
            processor_fee_fixed_cents: 30,
            webhook_secrets: vec!["sim_test_webhook_secret".to_owned()],
            checkout_session_ttl_secs: 24 * 60 * 60,
            top_up_product: "prod_credit_top_up".to_owned(),
            identity_client_id: SIM_CLIENT_ID.to_owned(),
            identity_account_id: SIM_ACCOUNT_ID.to_owned(),
            identity_buddy_id: SIM_BUDDY_ID.to_owned(),
            identity_access_ttl_secs: 3_600,
            identity_refresh_ttl_secs: 30 * 24 * 60 * 60,
        }
    }
}

/// Everything a scenario configures before the sim starts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimConfig {
    pub plans: Vec<SimPlan>,
    pub catalog: Vec<SimModel>,
    pub settings: ServerSettings,
}

/// A fault a scenario injects through `POST /sim/control`.
///
/// The core stores the faults. The task that serves the affected route decides what each one
/// does: a lost response, a duplicated or delayed webhook, a cut stream, a switched route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Fault {
    LoseNextResponse { path: String },
    DuplicateWebhooks(u8),
    ReorderWebhooks,
    DelayWebhooks(#[serde(with = "duration_millis")] Duration),
    DropWebhooks,
    CutStreamAfter(u32),
    ErrorFrameAfter(u32),
    Silence(#[serde(with = "duration_millis")] Duration),
    Status { path: String, code: u16, retry_after: Option<u64> },
    OmitGenerationHeader,
    ServeModel(String),
    FragmentToolCalls(u8),
    GenerationNotFoundFor(#[serde(with = "duration_millis")] Duration),
    ClockOffset(i64),
    RouteSwitch { route: String, sales: bool, service: bool },
}

/// Durations travel as whole milliseconds, so the control body stays stable and readable.
mod duration_millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        serializer.serialize_u64(millis)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        let millis = u64::deserialize(deserializer)?;
        Ok(Duration::from_millis(millis))
    }
}

/// One account the sim knows. The token store maps a bearer token to it; the identity route
/// fills the store, and a unit test registers its account directly. A token here is a test
/// value, never a real credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SimAccount {
    pub account_id: String,
    pub buddy_id: String,
    /// The region the person's session reports, when the identity service knows one.
    pub region: Option<String>,
}

impl SimAccount {
    /// The identity route and the unit tests build accounts with this.
    pub(crate) fn new(account_id: impl Into<String>, buddy_id: impl Into<String>) -> SimAccount {
        SimAccount { account_id: account_id.into(), buddy_id: buddy_id.into(), region: None }
    }
}

/// One bearer token the sim accepts: the account it names, when it was issued and when it
/// stops working, and the identity session (family) that issued it. A token is a secret:
/// nothing prints this value, and the store has no debug representation. A token registered
/// by a unit test has no family and never expires.
pub(crate) struct StoredToken {
    pub account: SimAccount,
    pub issued_at: i64,
    pub expires_at: i64,
    pub family: Option<String>,
}

/// A clonable view of the sim's request counter that outlives the `Sim`, so a scenario that
/// kills the mock can still show a later local chat made no request (SC-72).
#[derive(Clone)]
pub struct RequestCounter {
    state: Arc<SimState>,
}

impl RequestCounter {
    pub(crate) fn new(state: Arc<SimState>) -> RequestCounter {
        RequestCounter { state }
    }

    /// The number of requests the sim has answered, control requests included.
    pub fn served(&self) -> u64 {
        self.state.requests_served()
    }
}

/// A fault and the moment it was injected. `GenerationNotFoundFor` turns its duration into a
/// window from this moment; the other effects read only the fault itself.
#[derive(Clone, Debug)]
pub(crate) struct StoredFault {
    pub fault: Fault,
    pub added: Instant,
}

/// The state every route and the control endpoint share.
pub(crate) struct SimState {
    config: SimConfig,
    /// The sim's own loopback root, so the processor can deliver its webhooks over HTTP.
    base_url: Url,
    ledger: Mutex<Ledger>,
    models: Mutex<ModelBook>,
    payments: Mutex<PaymentsBook>,
    processor: Mutex<ProcessorBook>,
    identity: Mutex<IdentityBook>,
    tokens: Mutex<HashMap<String, StoredToken>>,
    faults: Mutex<Vec<StoredFault>>,
    /// The control command for the pre-stream failure (step 12): the next chat reserves,
    /// then the upstream fails before its first frame, and the hold is released.
    fail_next_answer: std::sync::atomic::AtomicBool,
    /// The next answer's generation record reports this as its charge, though the stream and
    /// the settlement keep the real amount (SC-28). `i64::MIN` is "not set".
    reported_generation_cost: std::sync::atomic::AtomicI64,
    /// The next webhook delivery is answered 500, as a receiver outage would (SC-07).
    fail_next_webhook: std::sync::atomic::AtomicBool,
    /// Every answer that is offered tools asks for a tool call, even after a tool result, as a
    /// model that never stops calling tools would (SC-43). It still answers without tools when
    /// the request forbids them.
    always_call_tools: std::sync::atomic::AtomicBool,
    /// Set when the `Sim` is dropped: a running stream closes its body, as a killed mock does
    /// (SC-72). A detached connection task may outlive the listener, so the stream must stop
    /// itself.
    stopped: std::sync::atomic::AtomicBool,
    shutdown: tokio::sync::Notify,
    /// The account the next session reading reports as its `client_reference_id`, though the
    /// processor's own row keeps the true owner (SC-15's foreign session).
    claimed_session_owner: Mutex<Option<String>>,
    requests: AtomicU64,
}

impl SimState {
    pub(crate) fn new(config: SimConfig, base_url: Url) -> SimState {
        let processor = ProcessorBook::new(&config.settings);
        let identity = IdentityBook::new(&config.settings);
        SimState {
            config,
            base_url,
            ledger: Mutex::new(Ledger::new()),
            models: Mutex::new(ModelBook::default()),
            payments: Mutex::new(PaymentsBook::default()),
            processor: Mutex::new(processor),
            identity: Mutex::new(identity),
            tokens: Mutex::new(HashMap::new()),
            faults: Mutex::new(Vec::new()),
            fail_next_answer: std::sync::atomic::AtomicBool::new(false),
            reported_generation_cost: std::sync::atomic::AtomicI64::new(i64::MIN),
            fail_next_webhook: std::sync::atomic::AtomicBool::new(false),
            always_call_tools: std::sync::atomic::AtomicBool::new(false),
            stopped: std::sync::atomic::AtomicBool::new(false),
            shutdown: tokio::sync::Notify::new(),
            claimed_session_owner: Mutex::new(None),
            requests: AtomicU64::new(0),
        }
    }

    /// The scenario's configuration: plans, catalog and settings.
    pub(crate) fn config(&self) -> &SimConfig {
        &self.config
    }

    /// The lock order is ledger, model book, payment book, processor book, identity book,
    /// token store, then faults; the fault store is read alone or last, never held across
    /// another lock. No function takes them in any other order, so a route never deadlocks
    /// against another.
    pub(crate) fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().expect("the sim ledger is not poisoned")
    }

    pub(crate) fn models(&self) -> MutexGuard<'_, ModelBook> {
        self.models.lock().expect("the sim model book is not poisoned")
    }

    pub(crate) fn payments(&self) -> MutexGuard<'_, PaymentsBook> {
        self.payments.lock().expect("the sim payment book is not poisoned")
    }

    pub(crate) fn processor(&self) -> MutexGuard<'_, ProcessorBook> {
        self.processor.lock().expect("the sim processor book is not poisoned")
    }

    /// The identity book: codes, refresh families and the token lifetimes. It owns no access
    /// token; those live in the token store, linked by family.
    pub(crate) fn identity(&self) -> MutexGuard<'_, IdentityBook> {
        self.identity.lock().expect("the sim identity book is not poisoned")
    }

    /// The sim's own loopback root, for the identity service's discovery document.
    pub(crate) fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// The sim's own webhook endpoint, which the processor delivers its signed events to.
    pub(crate) fn webhook_url(&self) -> Url {
        self.base_url.join("pay/webhooks").expect("the sim's webhook url is valid")
    }

    /// The hosted checkout page a session's `url` points at.
    pub(crate) fn checkout_url(&self, session_id: &str) -> String {
        self.base_url.join(&format!("pay/checkout/{session_id}")).expect("the sim's checkout url is valid").to_string()
    }

    /// Registers a bearer token with no expiry for an account. A model-gateway or payment
    /// unit test calls this to reach the routes without the identity flow.
    #[allow(dead_code)]
    pub(crate) fn register_token(&self, token: &str, account: SimAccount) {
        let stored = StoredToken { account, issued_at: self.now_unix(), expires_at: i64::MAX, family: None };
        self.tokens.lock().expect("the sim tokens are not poisoned").insert(token.to_owned(), stored);
    }

    /// Registers an access token the identity service issued, with its family and expiry.
    pub(crate) fn register_issued_token(&self, token: &str, account: SimAccount, family: &str, issued_at: i64, expires_at: i64) {
        let stored = StoredToken { account, issued_at, expires_at, family: Some(family.to_owned()) };
        self.tokens.lock().expect("the sim tokens are not poisoned").insert(token.to_owned(), stored);
    }

    /// Removes every access token a refresh family issued. A replayed refresh token revokes
    /// the chain, so no token of that family may keep working.
    pub(crate) fn revoke_tokens_for_family(&self, family: &str) {
        self.tokens.lock().expect("the sim tokens are not poisoned").retain(|_, stored| stored.family.as_deref() != Some(family));
    }

    /// Removes one access token, for an explicit revocation.
    pub(crate) fn remove_token(&self, token: &str) {
        self.tokens.lock().expect("the sim tokens are not poisoned").remove(token);
    }

    /// The account a bearer token names, if the token was issued and has not expired. An
    /// expired token is dropped on the read.
    pub(crate) fn account_for(&self, token: &str) -> Option<SimAccount> {
        let now = self.now_unix();
        let mut tokens = self.tokens.lock().expect("the sim tokens are not poisoned");
        let expired = matches!(tokens.get(token), Some(stored) if now >= stored.expires_at);
        if expired {
            tokens.remove(token);
            return None;
        }
        tokens.get(token).map(|stored| stored.account.clone())
    }

    /// Sets the token lifetimes for the tokens issued afterwards. Already-issued tokens keep
    /// the expiry they were issued with.
    pub(crate) fn set_token_lifetimes(&self, access_secs: i64, refresh_secs: i64) {
        self.identity().set_lifetimes(access_secs, refresh_secs);
    }

    pub(crate) fn request_served(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn requests_served(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// Adds a fault. State-like faults replace their earlier value; one-shot faults stack.
    pub(crate) fn add_fault(&self, fault: Fault) {
        let mut faults = self.faults.lock().expect("the sim faults are not poisoned");
        match &fault {
            Fault::ClockOffset(_) => faults.retain(|stored| !matches!(stored.fault, Fault::ClockOffset(_))),
            Fault::RouteSwitch { route, .. } => {
                faults.retain(|stored| !matches!(&stored.fault, Fault::RouteSwitch { route: held, .. } if held == route));
            }
            Fault::Status { path, .. } => {
                faults.retain(|stored| !matches!(&stored.fault, Fault::Status { path: held, .. } if held == path));
            }
            // The payment delivery faults are settings, not one-shot events: a second value
            // replaces the first.
            Fault::DuplicateWebhooks(_) => faults.retain(|stored| !matches!(stored.fault, Fault::DuplicateWebhooks(_))),
            Fault::ReorderWebhooks => faults.retain(|stored| !matches!(stored.fault, Fault::ReorderWebhooks)),
            Fault::DelayWebhooks(_) => faults.retain(|stored| !matches!(stored.fault, Fault::DelayWebhooks(_))),
            Fault::DropWebhooks => faults.retain(|stored| !matches!(stored.fault, Fault::DropWebhooks)),
            _ => {}
        }
        faults.push(StoredFault { fault, added: Instant::now() });
    }

    pub(crate) fn clear_faults(&self) {
        self.faults.lock().expect("the sim faults are not poisoned").clear();
    }

    /// Read by the route tasks and the core test; unused by a plain library build.
    #[allow(dead_code)]
    pub(crate) fn faults(&self) -> Vec<Fault> {
        self.faults.lock().expect("the sim faults are not poisoned").iter().map(|stored| stored.fault.clone()).collect()
    }

    /// Every fault with the moment it was injected, for the effects that need a time window.
    pub(crate) fn fault_since(&self) -> Vec<(Fault, Instant)> {
        self.faults.lock().expect("the sim faults are not poisoned").iter().map(|stored| (stored.fault.clone(), stored.added)).collect()
    }

    /// Removes every fault the predicate accepts and returns them, in store order. A route
    /// takes a one-shot fault this way when the request it affects arrives.
    pub(crate) fn take_faults_where<F>(&self, mut take: F) -> Vec<Fault>
    where
        F: FnMut(&Fault) -> bool,
    {
        let mut faults = self.faults.lock().expect("the sim faults are not poisoned");
        let mut taken = Vec::new();
        let mut index = 0;
        while index < faults.len() {
            if take(&faults[index].fault) {
                taken.push(faults.remove(index).fault);
            } else {
                index += 1;
            }
        }
        taken
    }

    /// The server clock: unix seconds plus the injected offset.
    pub(crate) fn now_unix(&self) -> i64 {
        let system = SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)).unwrap_or(0);
        system.saturating_add(self.clock_offset())
    }

    fn clock_offset(&self) -> i64 {
        let faults = self.faults.lock().expect("the sim faults are not poisoned");
        faults
            .iter()
            .rev()
            .find_map(|stored| match stored.fault {
                Fault::ClockOffset(offset) => Some(offset),
                _ => None,
            })
            .unwrap_or(0)
    }

    /// Arms the pre-stream failure: the next chat request reserves, then the upstream fails
    /// before its first frame, so the hold is released and nothing is charged (step 12).
    pub(crate) fn fail_next_answer(&self) {
        self.fail_next_answer.store(true, Ordering::SeqCst);
    }

    /// Takes the one-shot pre-stream failure, if it was armed.
    pub(crate) fn take_fail_next_answer(&self) -> bool {
        self.fail_next_answer.swap(false, Ordering::SeqCst)
    }

    /// Arms the next answer's generation record to report a charge of its own, which may
    /// differ from the stream's reported cost (SC-28). The settlement still charges the real
    /// amount; only `GET generation` answers the armed figure.
    pub(crate) fn set_next_reported_generation_cost(&self, micro: i64) {
        self.reported_generation_cost.store(micro, Ordering::SeqCst);
    }

    /// Takes the one-shot reported cost, if it was armed.
    pub(crate) fn take_next_reported_generation_cost(&self) -> Option<i64> {
        let micro = self.reported_generation_cost.swap(i64::MIN, Ordering::SeqCst);
        (micro != i64::MIN).then_some(micro)
    }

    /// Arms the next webhook delivery to be answered 500, as a receiver outage would (SC-07).
    pub(crate) fn fail_next_webhook_delivery(&self) {
        self.fail_next_webhook.store(true, Ordering::SeqCst);
    }

    /// Takes the one-shot webhook refusal, if it was armed.
    pub(crate) fn take_fail_next_webhook(&self) -> bool {
        self.fail_next_webhook.swap(false, Ordering::SeqCst)
    }

    /// Makes every answer that is offered tools ask for a tool call, even after a tool result
    /// (SC-43's model that never stops), until it is turned off.
    pub(crate) fn set_always_call_tools(&self, on: bool) {
        self.always_call_tools.store(on, Ordering::SeqCst);
    }

    /// Whether the always-call mode is on.
    pub(crate) fn always_call_tools(&self) -> bool {
        self.always_call_tools.load(Ordering::SeqCst)
    }

    /// Marks the sim dead: a running stream closes its body instead of finishing, as the mock
    /// being killed mid-answer does (SC-72).
    pub(crate) fn begin_shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.shutdown.notify_waiters();
    }

    /// Whether the sim is shutting down.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Resolves when the sim shuts down; a stream waits on it beside a fault's silence.
    pub(crate) async fn shutdown_notified(&self) {
        self.shutdown.notified().await;
    }

    /// Makes the next session reading report this account as its `client_reference_id`: the
    /// processor's row keeps the true owner, so the gateway's own invariants stay clean and the
    /// client must refuse the foreign checkout (SC-15).
    pub(crate) fn claim_next_session_owner(&self, account_id: String) {
        *self.claimed_session_owner.lock().expect("the claimed-owner slot is not poisoned") = Some(account_id);
    }

    /// Takes the one-shot claimed owner, if it was armed.
    pub(crate) fn take_claimed_session_owner(&self) -> Option<String> {
        self.claimed_session_owner.lock().expect("the claimed-owner slot is not poisoned").take()
    }

    /// What the scenario asserts about an account's purchases: the processor's sessions, the
    /// purchases and the idempotency keys they were created under (SC-01, SC-15, SC-61).
    pub(crate) fn account_report(&self, account_id: &str) -> serde_json::Value {
        let payments = self.payments();
        let processor = self.processor();
        let purchases: Vec<&crate::payments::Purchase> = payments.purchases().iter().filter(|purchase| purchase.account_id == account_id).collect();
        let sessions: Vec<&str> =
            processor.sessions().iter().filter(|session| session.account_id == account_id).map(|session| session.id.as_str()).collect();
        let client_keys: Vec<&str> = purchases.iter().map(|purchase| purchase.client_key.as_str()).collect();
        serde_json::json!({
            "sessions": sessions.len(),
            "session_ids": sessions,
            "client_keys": client_keys,
            "purchases": purchases.len(),
        })
    }

    /// Settles one usage event from its generation record. This is the worker's pass after a
    /// disconnect, a cut stream or an error; a completed stream settles the same way. A failed
    /// money write is returned so the caller leaves the usage open.
    pub(crate) fn settle_usage(&self, usage_id: &str, now: i64, source: crate::models::CostSource) -> Result<(), SettleError> {
        let margin_bp = self.config.settings.price_margin_bp;
        let currency = self.config.settings.currency.clone();
        let mut ledger = self.ledger();
        let mut models = self.models();
        models.settle_usage(&mut ledger, usage_id, now, source, margin_bp, &currency)
    }

    /// Releases a reservation whose upstream failed before the first frame. The usage is
    /// marked failed; nothing is charged and no settlement or journal entry is created.
    pub(crate) fn release_usage(&self, usage_id: &str, now: i64) {
        self.models().release_usage(usage_id, now);
    }

    /// The reconciliation worker's pass: every open usage whose generation record can be read
    /// is settled from that record. A blocked lookup leaves its usage open. The payment
    /// task's reconciliation (T3.4) also calls this.
    #[allow(dead_code)]
    pub(crate) fn reconcile_open_usage(&self) {
        let now = self.now_unix();
        let blocked = self.generation_lookup_blocked();
        let margin_bp = self.config.settings.price_margin_bp;
        let currency = self.config.settings.currency.clone();
        let mut ledger = self.ledger();
        let mut models = self.models();
        models.reconcile_open_usage(&mut ledger, now, blocked, margin_bp, &currency);
    }

    /// Whether `GenerationNotFoundFor` covers this moment: the upstream's generation record
    /// is not visible yet.
    pub(crate) fn generation_lookup_blocked(&self) -> bool {
        let now = Instant::now();
        self.fault_since().iter().any(|(fault, added)| match fault {
            Fault::GenerationNotFoundFor(window) => added.checked_add(*window).is_some_and(|until| now < until),
            _ => false,
        })
    }

    /// The payment-only faults the processor's delivery gives effect to, read as one value.
    /// The last value of each kind wins; the faults are settings while they stay injected.
    pub(crate) fn webhook_faults(&self) -> WebhookFaults {
        let faults = self.faults.lock().expect("the sim faults are not poisoned");
        let mut out = WebhookFaults::default();
        for stored in faults.iter() {
            match &stored.fault {
                Fault::DuplicateWebhooks(count) => out.duplicate = *count,
                Fault::ReorderWebhooks => out.reorder = true,
                Fault::DelayWebhooks(delay) => out.delay = Some(*delay),
                Fault::DropWebhooks => out.drop = true,
                _ => {}
            }
        }
        out
    }

    /// Aggregates the checks of every entity the sim models. The SRV rows this covers, and the
    /// rows it does not, are named on the public `Sim::check_invariants`.
    pub(crate) fn check_invariants(&self) -> Vec<Violation> {
        let now = self.now_unix();
        let ledger = self.ledger();
        let models = self.models();
        let payments = self.payments();
        let processor = self.processor();
        let identity = self.identity();
        let tokens = self.tokens.lock().expect("the sim tokens are not poisoned");
        let mut violations = ledger.check_invariants();
        violations.extend(models.check_invariants(&ledger, &self.config.settings, now));
        violations.extend(payments.check_invariants(&ledger, &models, &processor, now));
        violations.extend(identity.check_invariants(&tokens));
        violations
    }
}
