//! The sim's shared state: configuration, the wallet ledger, injected faults and the request
//! counter.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ledger::{Ledger, Violation};

/// A model route. The names are the server design's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    TimePass,
    #[default]
    Metered,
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
    pub allowed_operations: Vec<String>,
    pub max_output_tokens: u64,
    pub context_length: u64,
    pub prompt_rate_micro_per_mtok: i64,
    pub completion_rate_micro_per_mtok: i64,
    pub supported_parameters: Vec<String>,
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

/// The state every route and the control endpoint share.
pub(crate) struct SimState {
    /// Read by the route implementations for the plans, catalog and settings.
    #[allow(dead_code)]
    config: SimConfig,
    ledger: Mutex<Ledger>,
    faults: Mutex<Vec<Fault>>,
    requests: AtomicU64,
}

impl SimState {
    pub(crate) fn new(config: SimConfig) -> SimState {
        SimState { config, ledger: Mutex::new(Ledger::new()), faults: Mutex::new(Vec::new()), requests: AtomicU64::new(0) }
    }

    pub(crate) fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().expect("the sim ledger is not poisoned")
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
            Fault::ClockOffset(_) => faults.retain(|existing| !matches!(existing, Fault::ClockOffset(_))),
            Fault::RouteSwitch { route, .. } => {
                faults.retain(|existing| !matches!(existing, Fault::RouteSwitch { route: held, .. } if held == route));
            }
            Fault::Status { path, .. } => {
                faults.retain(|existing| !matches!(existing, Fault::Status { path: held, .. } if held == path));
            }
            _ => {}
        }
        faults.push(fault);
    }

    pub(crate) fn clear_faults(&self) {
        self.faults.lock().expect("the sim faults are not poisoned").clear();
    }

    /// Read by the route tasks and the core test; unused by a plain library build.
    #[allow(dead_code)]
    pub(crate) fn faults(&self) -> Vec<Fault> {
        self.faults.lock().expect("the sim faults are not poisoned").clone()
    }

    pub(crate) fn check_invariants(&self) -> Vec<Violation> {
        self.ledger().check_invariants()
    }
}
