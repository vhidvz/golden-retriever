//! One purchase attempt, from "Buy" to a confirmed or abandoned checkout.
//!
//! An attempt is persisted by the app *before* its checkout is requested. Its idempotency
//! key is fixed at birth, so whatever happens to the network or the app between the request
//! and its answer, retrying the creation returns the same checkout instead of a second one.
//! States only move forward, and a settled payment wins over every other observation: a
//! late "paid" after an "expired" reading is still paid.

use crate::error::{PaymentError, PaymentErrorKind};
use crate::session::{CheckoutSession, SessionStatus};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Purchase {
    /// A time pass by plan key (`cloud_pass_1m`, …).
    TimePass { plan: String },
    /// Credit of a chosen amount, in cents of the configured currency.
    TopUp { amount_cents: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AttemptState {
    /// The checkout has been requested and not yet answered. Retrying is safe.
    Creating,
    /// The hosted page exists; the person may be paying now.
    AwaitingPayment { session_id: String, checkout_url: String, expires_at: Option<i64> },
    /// The gateway's own record says paid. Access changes when the server fulfils the order,
    /// which the entitlement view shows; this state alone grants nothing.
    Confirmed { session_id: String },
    /// The checkout lapsed or was abandoned without payment.
    Expired { session_id: String },
    /// Creation was refused for a reason retrying will not fix.
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurchaseAttempt {
    /// Local identifier, also sent as metadata so support can trace an attempt end to end.
    pub id: String,
    pub idempotency_key: String,
    pub purchase: Purchase,
    /// Sent as `client_reference_id`: the account a confirmed payment is credited to.
    pub account_id: String,
    pub created_at: i64,
    pub state: AttemptState,
}

impl PurchaseAttempt {
    pub fn new(purchase: Purchase, account_id: impl Into<String>, now: i64) -> Self {
        PurchaseAttempt {
            id: uuid::Uuid::new_v4().to_string(),
            idempotency_key: uuid::Uuid::new_v4().to_string(),
            purchase,
            account_id: account_id.into(),
            created_at: now,
            state: AttemptState::Creating,
        }
    }

    /// Still in progress: creation pending, or the page open.
    pub fn is_open(&self) -> bool {
        matches!(self.state, AttemptState::Creating | AttemptState::AwaitingPayment { .. })
    }

    pub fn session_id(&self) -> Option<&str> {
        match &self.state {
            AttemptState::AwaitingPayment { session_id, .. } | AttemptState::Confirmed { session_id } | AttemptState::Expired { session_id } => {
                Some(session_id)
            }
            AttemptState::Creating | AttemptState::Refused { .. } => None,
        }
    }

    /// Records the gateway's answer to the creation request.
    pub fn created(&mut self, session: &CheckoutSession) -> Result<(), PaymentError> {
        if self.state != AttemptState::Creating {
            // A replayed answer for an attempt that already moved on changes nothing.
            return self.observe(session);
        }
        self.check_owner(session)?;
        if session.is_settled() {
            self.state = AttemptState::Confirmed { session_id: session.id.clone() };
            return Ok(());
        }
        let url = session.url.as_deref().ok_or_else(|| PaymentError::new(PaymentErrorKind::Protocol, "the checkout has no page URL"))?;
        safe_checkout_url(url)?;
        self.state = AttemptState::AwaitingPayment { session_id: session.id.clone(), checkout_url: url.to_owned(), expires_at: session.expires_at };
        Ok(())
    }

    /// Records a later reading of the session.
    pub fn observe(&mut self, session: &CheckoutSession) -> Result<(), PaymentError> {
        if self.session_id().is_some_and(|id| id != session.id) {
            return Err(PaymentError::new(PaymentErrorKind::Protocol, "a reading for a different checkout"));
        }
        self.check_owner(session)?;
        let id = session.id.clone();
        if session.is_settled() {
            self.state = AttemptState::Confirmed { session_id: id };
            return Ok(());
        }
        // Otherwise `open`, or `complete` with a delayed payment still settling: keep waiting.
        if matches!(self.state, AttemptState::AwaitingPayment { .. }) && session.session_status() == SessionStatus::Expired {
            self.state = AttemptState::Expired { session_id: id };
        }
        Ok(())
    }

    pub fn refuse(&mut self, reason: impl Into<String>) {
        if self.state == AttemptState::Creating {
            self.state = AttemptState::Refused { reason: reason.into() };
        }
    }

    fn check_owner(&self, session: &CheckoutSession) -> Result<(), PaymentError> {
        match session.client_reference_id.as_deref() {
            Some(owner) if owner != self.account_id => {
                Err(PaymentError::new(PaymentErrorKind::Protocol, "the checkout belongs to a different account"))
            }
            _ => Ok(()),
        }
    }
}

/// The app opens this URL in the person's browser, so it must be a real web page: https,
/// or plain http only on this computer (development gateways).
pub fn safe_checkout_url(text: &str) -> Result<Url, PaymentError> {
    let url = Url::parse(text).map_err(|_| PaymentError::new(PaymentErrorKind::Protocol, "the checkout page URL is not a URL"))?;
    match url.scheme() {
        "https" if url.host_str().is_some() => Ok(url),
        "http" if crate::config::is_loopback(&url) => Ok(url),
        _ => Err(PaymentError::new(PaymentErrorKind::Protocol, "the checkout page URL is not https")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(json: serde_json::Value) -> CheckoutSession {
        serde_json::from_value(json).unwrap()
    }

    fn open() -> CheckoutSession {
        session(
            serde_json::json!({"id":"cs_1","url":"https://checkout.pay.buddy.app/c/cs_1","status":"open","payment_status":"unpaid","client_reference_id":"acct_1","expires_at":1900000000}),
        )
    }

    fn attempt() -> PurchaseAttempt {
        PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1_000)
    }

    #[test]
    fn keys_are_unique_per_attempt_and_fixed_for_its_life() {
        let a = attempt();
        let b = attempt();
        assert_ne!(a.idempotency_key, b.idempotency_key);
        assert_ne!(a.id, a.idempotency_key);
        let json = serde_json::to_string(&a).unwrap();
        let back: PurchaseAttempt = serde_json::from_str(&json).unwrap();
        assert_eq!(back.idempotency_key, a.idempotency_key, "a persisted attempt keeps its key");
    }

    #[test]
    fn happy_path_creating_awaiting_confirmed() {
        let mut a = attempt();
        a.created(&open()).unwrap();
        assert!(matches!(a.state, AttemptState::AwaitingPayment { ref checkout_url, .. } if checkout_url.starts_with("https://")));
        let mut paid = open();
        paid.status = Some("complete".into());
        paid.payment_status = Some("paid".into());
        a.observe(&paid).unwrap();
        assert_eq!(a.state, AttemptState::Confirmed { session_id: "cs_1".into() });
        assert!(!a.is_open());
    }

    #[test]
    fn a_delayed_payment_keeps_waiting_and_expiry_closes() {
        let mut a = attempt();
        a.created(&open()).unwrap();
        let mut pending = open();
        pending.status = Some("complete".into());
        a.observe(&pending).unwrap();
        assert!(a.is_open(), "complete but unpaid is a settling bank payment, not a failure");
        let mut expired = open();
        expired.status = Some("expired".into());
        a.observe(&expired).unwrap();
        assert_eq!(a.state, AttemptState::Expired { session_id: "cs_1".into() });
    }

    #[test]
    fn paid_wins_and_never_regresses() {
        let mut a = attempt();
        a.created(&open()).unwrap();
        let mut expired = open();
        expired.status = Some("expired".into());
        a.observe(&expired).unwrap();
        let mut paid = open();
        paid.payment_status = Some("paid".into());
        a.observe(&paid).unwrap();
        assert_eq!(a.state, AttemptState::Confirmed { session_id: "cs_1".into() }, "a late paid reading is still paid");
        a.observe(&open()).unwrap();
        assert!(matches!(a.state, AttemptState::Confirmed { .. }), "an older open reading cannot undo it");
    }

    #[test]
    fn foreign_sessions_and_unsafe_pages_are_refused() {
        let mut a = attempt();
        let mut other = open();
        other.client_reference_id = Some("acct_2".into());
        assert_eq!(a.created(&other).unwrap_err().kind, PaymentErrorKind::Protocol);
        let mut javascript = open();
        javascript.url = Some("javascript:alert(1)".into());
        assert_eq!(a.created(&javascript).unwrap_err().kind, PaymentErrorKind::Protocol);
        let mut cleartext = open();
        cleartext.url = Some("http://checkout.pay.buddy.app/c".into());
        assert_eq!(a.created(&cleartext).unwrap_err().kind, PaymentErrorKind::Protocol);
        assert_eq!(a.state, AttemptState::Creating, "nothing was recorded");
        a.created(&open()).unwrap();
        let mut different = open();
        different.id = "cs_other".into();
        assert_eq!(a.observe(&different).unwrap_err().kind, PaymentErrorKind::Protocol);
    }

    #[test]
    fn refusal_only_applies_while_creating() {
        let mut a = attempt();
        a.refuse("bad price");
        assert!(matches!(a.state, AttemptState::Refused { .. }));
        let mut b = attempt();
        b.created(&open()).unwrap();
        b.refuse("late");
        assert!(matches!(b.state, AttemptState::AwaitingPayment { .. }));
    }
}
