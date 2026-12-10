//! The Checkout Session object, read leniently: every field this client uses is optional,
//! and an unrecognised status is "other", never mistaken for paid.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutSession {
    pub id: String,
    /// The hosted payment page. Present while the session is open.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub payment_status: Option<String>,
    #[serde(default)]
    pub client_reference_id: Option<String>,
    #[serde(default)]
    pub amount_total: Option<i64>,
    #[serde(default)]
    pub currency: Option<String>,
    /// Unix seconds after which the session can no longer be paid.
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Open,
    Complete,
    Expired,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentStatus {
    Paid,
    Unpaid,
    /// Nothing was owed (a full discount). Treated like paid: the order is complete.
    NoPaymentRequired,
    Other,
}

impl CheckoutSession {
    pub fn session_status(&self) -> SessionStatus {
        match self.status.as_deref() {
            Some("open") => SessionStatus::Open,
            Some("complete") => SessionStatus::Complete,
            Some("expired") => SessionStatus::Expired,
            _ => SessionStatus::Other,
        }
    }

    pub fn payment(&self) -> PaymentStatus {
        match self.payment_status.as_deref() {
            Some("paid") => PaymentStatus::Paid,
            Some("unpaid") => PaymentStatus::Unpaid,
            Some("no_payment_required") => PaymentStatus::NoPaymentRequired,
            _ => PaymentStatus::Other,
        }
    }

    /// Paid or nothing owed. A `complete` session can still be `unpaid` while a delayed
    /// payment method settles; that is not confirmed.
    pub fn is_settled(&self) -> bool {
        matches!(self.payment(), PaymentStatus::Paid | PaymentStatus::NoPaymentRequired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(status: &str, payment: &str) -> CheckoutSession {
        serde_json::from_value(serde_json::json!({"id":"cs_1","status":status,"payment_status":payment})).unwrap()
    }

    #[test]
    fn only_paid_or_nothing_owed_is_settled() {
        assert!(session("complete", "paid").is_settled());
        assert!(session("complete", "no_payment_required").is_settled());
        assert!(!session("complete", "unpaid").is_settled(), "a delayed method has not settled");
        assert!(!session("open", "unpaid").is_settled());
        assert!(!session("complete", "paid_maybe").is_settled());
        assert_eq!(session("weird", "x").session_status(), SessionStatus::Other);
    }

    #[test]
    fn a_minimal_object_parses() {
        let s: CheckoutSession = serde_json::from_str(r#"{"id":"cs_x","object":"checkout.session","livemode":false}"#).unwrap();
        assert_eq!(s.payment(), PaymentStatus::Other);
        assert!(s.metadata.is_empty());
    }
}
