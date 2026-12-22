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
        /// For `CreditsRequired`: the reservation that did not fit, in integer micro-dollars
        /// (SC-22). `None` for every other failure, and when the gateway did not report it.
        required_micro_usd: Option<i64>,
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
    /// The identity service could not be reached to refresh the session (SC-62). The session
    /// is kept; the interface says "can't reach sign-in" and a later attempt may succeed.
    SignInUnreachable,
    /// The session cannot be renewed because the settings have no sign-in connection. The
    /// identity-invalid and not-configured sentences already exist for these codes.
    IdentityNotConfigured,
    /// The session cannot be renewed because the sign-in connection's settings are invalid.
    IdentityInvalid,
    TimePassRequired,
    /// The pass's usage allowance is used up until it resets (D-016).
    AllowanceExhausted,
    CreditsRequired,
    /// The person's local pocket-money ceiling would be crossed by this metered request
    /// (D-068). The app decides it; the gateway is never called.
    SpendingCeiling,
    Refused,
    RateLimited,
    Unavailable,
    /// The model this turn asked for is gone from the gateway (a 404 on a chat): its route's
    /// service is switched off, the model was withdrawn, or the configured address does not
    /// carry that path. The interface refreshes the list and says the model is no longer
    /// offered, pointing at the connection settings as the other cause (SC-66). Never used
    /// for a bug on this side.
    ModelGone,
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
            ErrorKind::AllowanceExhausted => FailureCode::AllowanceExhausted,
            ErrorKind::Forbidden => FailureCode::Refused,
            ErrorKind::RateLimited => FailureCode::RateLimited,
            ErrorKind::Unavailable => FailureCode::Unavailable,
            ErrorKind::Interrupted => FailureCode::Interrupted,
            ErrorKind::NotFound => FailureCode::ModelGone,
            ErrorKind::BadRequest | ErrorKind::Protocol => FailureCode::Internal,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn gateway_error(kind: ErrorKind, status: Option<u16>) -> GatewayError {
        GatewayError { kind, status, retry_after: None, required_micro_usd: None, detail: String::new() }
    }

    #[test]
    fn an_allowance_refusal_maps_to_its_own_failure_code() {
        let error = gateway_error(ErrorKind::AllowanceExhausted, Some(402));
        assert_eq!(FailureCode::from(&error), FailureCode::AllowanceExhausted);
    }

    // SC-66: a 404 on a chat means the model is no longer offered. A malformed request or a
    // broken contract is still a bug on this side and must never read as a gone model.
    #[test]
    fn a_404_on_a_chat_is_a_gone_model_and_a_bad_request_stays_internal() {
        assert_eq!(FailureCode::from(&gateway_error(ErrorKind::NotFound, Some(404))), FailureCode::ModelGone);
        assert_eq!(FailureCode::from(&gateway_error(ErrorKind::BadRequest, Some(400))), FailureCode::Internal);
        assert_eq!(FailureCode::from(&gateway_error(ErrorKind::Protocol, Some(302))), FailureCode::Internal);
    }

    // SC-62: an identity service that cannot be reached is its own reading, distinct from a
    // refusal (which ends the session) and from a gateway that cannot be reached.
    #[test]
    fn an_unreachable_sign_in_has_its_own_serialized_code() {
        assert_eq!(serde_json::to_value(FailureCode::SignInUnreachable).unwrap(), "sign_in_unreachable");
        assert_eq!(serde_json::to_value(FailureCode::Unauthorized).unwrap(), "unauthorized");
        assert_eq!(serde_json::to_value(FailureCode::NotSignedIn).unwrap(), "not_signed_in");
        // A sign-in connection that cannot be renewed because it is missing or broken reads
        // with the words the interface already has for those settings states.
        assert_eq!(serde_json::to_value(FailureCode::IdentityNotConfigured).unwrap(), "identity_not_configured");
        assert_eq!(serde_json::to_value(FailureCode::IdentityInvalid).unwrap(), "identity_invalid");
    }
}
