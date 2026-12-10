//! The Checkout Session object, read leniently: every field this client uses is optional,
//! and an unrecognised status is "other", never mistaken for paid.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// The payment behind a checkout, as far as this client reads it. The client asks for it
/// expanded (`expand[]=payment_intent`); an answer that still carries only the bare id has an
/// unknown status, which is read as "nothing to conclude", never as a failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PaymentIntentRef {
    pub status: Option<String>,
}

impl<'de> Deserialize<'de> for PaymentIntentRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// The processor returns the object when expanded and its id string when not.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Object {
                #[serde(default)]
                status: Option<String>,
            },
            /// A bare id: the object was not expanded, so it carries no status here. The id
            /// itself is not used.
            Id(#[allow(dead_code)] String),
        }
        Ok(match Repr::deserialize(deserializer)? {
            Repr::Id(_) => PaymentIntentRef { status: None },
            Repr::Object { status } => PaymentIntentRef { status },
        })
    }
}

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
    /// The payment, when the response expanded it. Absent otherwise.
    #[serde(default)]
    pub payment_intent: Option<PaymentIntentRef>,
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

    // The payment behind a checkout is read leniently: expanded it carries a status; a bare
    // id (the object was not expanded) is an unknown status, never a parse error.
    #[test]
    fn the_payment_behind_a_session_is_read_leniently() {
        let expanded: CheckoutSession =
            serde_json::from_str(r#"{"id":"cs_1","payment_intent":{"id":"pi_1","object":"payment_intent","status":"processing"}}"#).unwrap();
        assert_eq!(expanded.payment_intent, Some(PaymentIntentRef { status: Some("processing".into()) }));

        let bare: CheckoutSession = serde_json::from_str(r#"{"id":"cs_1","payment_intent":"pi_1"}"#).unwrap();
        assert_eq!(bare.payment_intent, Some(PaymentIntentRef { status: None }), "a bare id has no status here");

        let statusless: CheckoutSession = serde_json::from_str(r#"{"id":"cs_1","payment_intent":{"id":"pi_1"}}"#).unwrap();
        assert_eq!(statusless.payment_intent, Some(PaymentIntentRef { status: None }));

        let absent: CheckoutSession = serde_json::from_str(r#"{"id":"cs_1"}"#).unwrap();
        assert_eq!(absent.payment_intent, None);
    }
}
