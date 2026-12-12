//! The sim's shared state: configuration, the wallet ledger, the model book, the accounts,
//! injected faults and the request counter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ledger::{Ledger, Violation};
use crate::models::{ModelBook, SettleError};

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

/// The server-side settings a scenario starts the sim with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub currency: String,
    /// The pass's upstream-cost ceiling in one window. A test value, not a sold level (OQ-10).
    pub allowance_limit_micro: i64,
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
}

impl Default for ServerSettings {
    fn default() -> ServerSettings {
        ServerSettings {
            currency: "usd".to_owned(),
            allowance_limit_micro: 10_000_000,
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
    /// The identity route (T3.5) and the unit tests build accounts with this.
    #[allow(dead_code)]
    pub(crate) fn new(account_id: impl Into<String>, buddy_id: impl Into<String>) -> SimAccount {
        SimAccount { account_id: account_id.into(), buddy_id: buddy_id.into(), region: None }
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
    ledger: Mutex<Ledger>,
    models: Mutex<ModelBook>,
    tokens: Mutex<HashMap<String, SimAccount>>,
    faults: Mutex<Vec<StoredFault>>,
    /// The control command for the pre-stream failure (step 12): the next chat reserves,
    /// then the upstream fails before its first frame, and the hold is released.
    fail_next_answer: std::sync::atomic::AtomicBool,
    requests: AtomicU64,
}

impl SimState {
    pub(crate) fn new(config: SimConfig) -> SimState {
        SimState {
            config,
            ledger: Mutex::new(Ledger::new()),
            models: Mutex::new(ModelBook::default()),
            tokens: Mutex::new(HashMap::new()),
            faults: Mutex::new(Vec::new()),
            fail_next_answer: std::sync::atomic::AtomicBool::new(false),
            requests: AtomicU64::new(0),
        }
    }

    /// The scenario's configuration: plans, catalog and settings.
    pub(crate) fn config(&self) -> &SimConfig {
        &self.config
    }

    /// The lock order is ledger, then model book, then faults. No function takes them in any
    /// other order, so a route never deadlocks against another.
    pub(crate) fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().expect("the sim ledger is not poisoned")
    }

    pub(crate) fn models(&self) -> MutexGuard<'_, ModelBook> {
        self.models.lock().expect("the sim model book is not poisoned")
    }

    /// Registers a bearer token for an account. The identity route (T3.5) calls this when it
    /// issues a token; a model-gateway unit test calls it directly.
    #[allow(dead_code)]
    pub(crate) fn register_token(&self, token: &str, account: SimAccount) {
        self.tokens.lock().expect("the sim tokens are not poisoned").insert(token.to_owned(), account);
    }

    pub(crate) fn account_for(&self, token: &str) -> Option<SimAccount> {
        self.tokens.lock().expect("the sim tokens are not poisoned").get(token).cloned()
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

    pub(crate) fn check_invariants(&self) -> Vec<Violation> {
        let now = self.now_unix();
        let ledger = self.ledger();
        let models = self.models();
        let mut violations = ledger.check_invariants();
        violations.extend(models.check_invariants(&ledger, &self.config.settings, now));
        violations
    }
}
