//! What a usage record holds: the route, the two states, and what an observation may change.
//!
//! Every value here either identifies a request, counts tokens, holds an integer amount in
//! micro-dollars, or names one of a closed set of states. There is deliberately no field a
//! prompt or an answer could be put in (NFR-PRIV-1).

use serde::{Deserialize, Serialize};

/// Which route carried the request. This is the usage store's own vocabulary; the model
/// crates' route type never enters here (D-017).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageRoute {
    /// The model ran on this computer and nobody was charged.
    Local,
    /// A cloud model covered by an active time pass.
    TimePass,
    /// A cloud model charged to credit, metered by the server.
    Metered,
}

impl UsageRoute {
    /// The value stored in the `route` column. It is stable; the interface may translate it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::TimePass => "time_pass",
            Self::Metered => "metered",
        }
    }

    /// Reads a stored value; `None` if this build does not know it.
    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "time_pass" => Some(Self::TimePass),
            "metered" => Some(Self::Metered),
            _ => None,
        }
    }
}

/// What happened to the answer. It moves only away from [`RequestState::Open`], and only once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    /// The request was persisted and has not ended yet.
    Open,
    /// The answer ended normally.
    Completed,
    /// The person stopped it.
    Stopped,
    /// The stream was cut before it finished.
    Interrupted,
    /// The request failed before an answer ended.
    Failed,
    /// The app closed the record after finding it still open at startup.
    Abandoned,
}

impl RequestState {
    /// The value stored in the `request_state` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "completed" => Some(Self::Completed),
            "stopped" => Some(Self::Stopped),
            "interrupted" => Some(Self::Interrupted),
            "failed" => Some(Self::Failed),
            "abandoned" => Some(Self::Abandoned),
            _ => None,
        }
    }
}

/// What is known about the cost, kept independently of the request state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// Nothing to settle: the local route, or a request refused before processing (SRV-8).
    NotApplicable,
    /// The request has a generation id and the server has not answered a check yet.
    Pending,
    /// The stream reported a cost; the server's figure is still to be checked.
    Reported,
    /// The server's `GET generation?id=` answered; both cost figures are kept (SC-28).
    Reconciled,
    /// No figure could be obtained, or the 24-hour deadline passed without one (SC-29).
    Unavailable,
}

impl Settlement {
    /// The value stored in the `settlement` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::Pending => "pending",
            Self::Reported => "reported",
            Self::Reconciled => "reconciled",
            Self::Unavailable => "unavailable",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "not_applicable" => Some(Self::NotApplicable),
            "pending" => Some(Self::Pending),
            "reported" => Some(Self::Reported),
            "reconciled" => Some(Self::Reconciled),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

/// What the usage records in one time window say about credit spent: the known cost in
/// micro-dollars and how many accepted metered rows have no cost figure yet. Local and
/// time-pass rows are excluded: they never draw on credit. Server figures win over reported
/// ones when both are known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendWindow {
    pub spent_micro: i64,
    pub unknown: u32,
}

/// A request round about to be sent. The record is written before the request leaves the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRecord {
    /// Caller-chosen id of the turn or request, stable across this turn's rounds.
    pub request_id: String,
    /// Which round of the turn this is.
    pub round: u32,
    pub route: UsageRoute,
    /// The model the person asked for; the serving model arrives later.
    pub requested_model: String,
    /// Unix seconds.
    pub started_at: i64,
}

/// What an observation may add. A `None` never clears a value the store already knows, and
/// `accepted` only ever becomes true — a refusal observed before processing is the absence of
/// an acceptance, not a false that overwrites one (SRV-8).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    /// The gateway accepted the request for processing.
    pub accepted: bool,
    /// The gateway's id for the generation, used for a later `GET generation?id=`.
    pub generation_id: Option<String>,
    /// The model that actually answered, which may differ from the requested one.
    pub served_model: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    /// The cost the gateway reported while streaming, in micro-dollars.
    pub reported_cost_micro: Option<i64>,
}

/// The answer to one settlement check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckResult {
    /// `GET generation?id=` answered. Missing figures keep whatever the record already has.
    Found {
        server_cost_micro: Option<i64>,
        served_model: Option<String>,
        prompt_tokens: Option<u64>,
        completion_tokens: Option<u64>,
        reasoning_tokens: Option<u64>,
        cached_tokens: Option<u64>,
    },
    /// No figure yet (a 404 or no answer): check again on the schedule.
    NotYet,
}

/// One row of the store, read-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub request_id: String,
    pub round: u32,
    pub route: UsageRoute,
    pub requested_model: String,
    pub served_model: Option<String>,
    pub generation_id: Option<String>,
    /// Whether the gateway ever accepted the request. Stored NULL until it does.
    pub accepted: bool,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub request_state: RequestState,
    pub finish_reason: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reported_cost_micro: Option<i64>,
    pub server_cost_micro: Option<i64>,
    pub settlement: Settlement,
    pub next_check_at: Option<i64>,
    /// How many `NotYet` checks have run.
    pub checks: u32,
}
