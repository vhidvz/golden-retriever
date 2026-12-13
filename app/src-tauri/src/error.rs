//! The one error shape commands return: a code the interface words in each language.
//! Diagnostic detail is logged; it never crosses into the interface, so neither vendor
//! names nor internals can leak through an error message.

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CmdError {
    pub code: &'static str,
    /// Internal, never serialized: a paid gateway answered 401, so the session may be
    /// refreshed once and the same request retried once (SC-51). A 403 shares the
    /// `unauthorized` kind but is a policy refusal, not an expired token, so it never sets
    /// this. The interface reads `code` alone.
    #[serde(skip)]
    pub retry_auth: bool,
}

impl CmdError {
    pub fn new(code: &'static str) -> Self {
        CmdError { code, retry_auth: false }
    }
}

impl From<&gateway_payments::PaymentError> for CmdError {
    fn from(e: &gateway_payments::PaymentError) -> Self {
        use gateway_payments::PaymentErrorKind as K;
        let code = match e.kind {
            K::NotSignedIn => "not_signed_in",
            K::NotOffered => "not_offered",
            K::Unreachable => "unreachable",
            K::Timeout => "timeout",
            K::Unauthorized => "unauthorized",
            K::InvalidRequest => "invalid_request",
            K::RateLimited => "rate_limited",
            K::Unavailable => "unavailable",
            K::IdempotencyConflict | K::NotFound | K::Protocol => "protocol",
        };
        CmdError { code, retry_auth: e.status == Some(401) }
    }
}

impl From<buddy_account::TopUpError> for CmdError {
    fn from(e: buddy_account::TopUpError) -> Self {
        use buddy_account::TopUpError as E;
        CmdError::new(match e {
            E::Empty => "amount_empty",
            E::NotANumber => "amount_not_a_number",
            E::TooPrecise => "amount_too_precise",
            E::BelowMinimum { .. } => "amount_below_minimum",
            E::AboveMaximum { .. } => "amount_above_maximum",
        })
    }
}
