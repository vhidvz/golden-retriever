//! One stream vocabulary for every route, and one set of failure codes the interface words
//! in each language. Codes never carry vendor names; the diagnostic detail stays in logs.

use crate::access::Route;
use crate::local::LocalError;
use gateway_models::{ErrorKind, GatewayError};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelEvent {
    Started {
        route: Route,
        model: String,
    },
    Delta {
        text: String,
    },
    /// Tokens, and for paid routes the cost in micro-dollars when reported. `round` says which
    /// request round of a turn the usage belongs to (D-017: one record per round).
    Usage {
        prompt_tokens: u64,
        completion_tokens: u64,
        cost_micro_usd: Option<i64>,
        round: u32,
    },
    /// A tool the model asked for ran and returned a result. Not emitted for a call a limit
    /// refused or that never reached a handler.
    ToolUsed {
        name: String,
    },
    Finished {
        reason: String,
    },
    Failed {
        code: FailureCode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    LocalRuntimeNotRunning,
    LocalModelMissing,
    GatewayNotConfigured,
    GatewayUnreachable,
    NotSignedIn,
    Unauthorized,
    TimePassRequired,
    CreditsRequired,
    Refused,
    RateLimited,
    Unavailable,
    Timeout,
    Interrupted,
    Cancelled,
    /// A bug on this side or a broken contract; the log has the detail.
    Internal,
}

impl From<&GatewayError> for FailureCode {
    fn from(e: &GatewayError) -> Self {
        match e.kind {
            ErrorKind::NotSignedIn => FailureCode::NotSignedIn,
            ErrorKind::Unreachable => FailureCode::GatewayUnreachable,
            ErrorKind::Timeout => FailureCode::Timeout,
            ErrorKind::Unauthorized => FailureCode::Unauthorized,
            ErrorKind::InsufficientCredits => FailureCode::CreditsRequired,
            ErrorKind::TimePassInactive => FailureCode::TimePassRequired,
            ErrorKind::Forbidden => FailureCode::Refused,
            ErrorKind::RateLimited => FailureCode::RateLimited,
            ErrorKind::Unavailable => FailureCode::Unavailable,
            ErrorKind::Interrupted => FailureCode::Interrupted,
            ErrorKind::NotFound | ErrorKind::BadRequest | ErrorKind::Protocol => FailureCode::Internal,
        }
    }
}

impl From<&LocalError> for FailureCode {
    fn from(e: &LocalError) -> Self {
        match e {
            LocalError::NotRunning(_) => FailureCode::LocalRuntimeNotRunning,
            LocalError::ModelMissing(_) => FailureCode::LocalModelMissing,
            LocalError::Timeout => FailureCode::Timeout,
            LocalError::Interrupted(_) => FailureCode::Interrupted,
            LocalError::Runtime(_) | LocalError::Protocol(_) => FailureCode::Internal,
        }
    }
}
