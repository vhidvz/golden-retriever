//! The one error shape commands return: a code the interface words in each language.
//! Diagnostic detail is logged; it never crosses into the interface, so neither vendor
//! names nor internals can leak through an error message.

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CmdError {
    pub code: &'static str,
}

impl CmdError {
    pub fn new(code: &'static str) -> Self {
        CmdError { code }
    }
}

impl From<&gateway_payments::PaymentError> for CmdError {
    fn from(e: &gateway_payments::PaymentError) -> Self {
        use gateway_payments::PaymentErrorKind as K;
        CmdError::new(match e.kind {
            K::NotSignedIn => "not_signed_in",
            K::NotOffered => "not_offered",
            K::Unreachable => "unreachable",
            K::Timeout => "timeout",
            K::Unauthorized => "unauthorized",
            K::InvalidRequest => "invalid_request",
            K::RateLimited => "rate_limited",
            K::Unavailable => "unavailable",
            K::IdempotencyConflict | K::NotFound | K::Protocol => "protocol",
        })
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
