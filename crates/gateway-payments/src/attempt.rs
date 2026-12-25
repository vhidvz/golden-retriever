//! One purchase attempt, from "Buy" to a confirmed or abandoned checkout.
//!
//! An attempt is persisted by the app *before* its checkout is requested. Its idempotency
//! key is fixed at birth, so whatever happens to the network or the app between the request
//! and its answer, retrying the creation returns the same checkout instead of a second one.
//! States only move forward, and a settled payment wins over every other observation: a
//! late "paid" after an "expired" reading is still paid. A delayed payment that failed reads
//! `complete` + `unpaid` like one still settling; the expanded payment's status tells them
//! apart and closes the attempt as [`AttemptState::Failed`].

use crate::error::{PaymentError, PaymentErrorKind};
use crate::session::{CheckoutSession, PaymentStatus, SessionStatus};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Purchase {
    /// A time pass by plan key (`cloud_pass_1m`, …).
    TimePass { plan: String },
    /// Credit of a chosen amount, in cents of the configured currency.
    TopUp { amount_cents: i64 },
    /// A paid marketplace skill. The server decides the amount from the published listing
    /// price; `version_id` is the optional server version UUID, never the display number.
    Skill { listing_id: String, version_id: Option<String> },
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
    /// A delayed payment failed: after the checkout completed, the payment returned to
    /// `requires_payment_method` or was canceled. Closed; another attempt may be started.
    Failed { session_id: String },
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
            AttemptState::AwaitingPayment { session_id, .. }
            | AttemptState::Confirmed { session_id }
            | AttemptState::Expired { session_id }
            | AttemptState::Failed { session_id } => Some(session_id),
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
        if is_paid(session) {
            self.state = AttemptState::Confirmed { session_id: session.id.clone() };
            return Ok(());
        }
        let Some(url) = session.url.as_deref() else {
            // A replay can find the session already past its hosted page, with no page URL:
            // apply the reading's own rules instead of a protocol error that would trap every
            // later Buy for this purchase. Only an `open` session without a page is malformed.
            return match session.session_status() {
                SessionStatus::Complete => self.observe(session),
                SessionStatus::Expired => {
                    self.state = AttemptState::Expired { session_id: session.id.clone() };
                    Ok(())
                }
                _ => Err(PaymentError::new(PaymentErrorKind::Protocol, "the checkout has no page URL")),
            };
        };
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
        // Settled wins from any state, including a closed one: a paid session, or an expanded
        // payment reporting the funds available, cannot be undone by an earlier reading.
        if is_paid(session) {
            self.state = AttemptState::Confirmed { session_id: id };
            return Ok(());
        }
        // Otherwise a closed attempt is final. `Creating` may still be waiting on its first
        // answer (a replayed creation), so it can close too.
        if !matches!(self.state, AttemptState::Creating | AttemptState::AwaitingPayment { .. }) {
            return Ok(());
        }
        match session.session_status() {
            SessionStatus::Expired => self.state = AttemptState::Expired { session_id: id },
            // A `complete` session can still be `unpaid` while a delayed payment settles. The
            // payment's own status tells a settle from a failure; only after completion,
            // since an open checkout may sit at `requires_payment_method` before the customer
            // pays (SC-06, payment contract → Planned changes item 3).
            SessionStatus::Complete if session.payment() == PaymentStatus::Unpaid => {
                // `succeeded` is settled (above); `processing`, `requires_action`,
                // `requires_confirmation`, `requires_capture`, or an unknown/missing status
                // keep waiting.
                if let Some("requires_payment_method" | "canceled") = intent_status(session) {
                    self.state = AttemptState::Failed { session_id: id };
                }
            }
            // `open`: the customer has not finished. `other`: nothing settled, nothing failed.
            _ => {}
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

/// The expanded payment's status, when the response carried one.
fn intent_status(session: &CheckoutSession) -> Option<&str> {
    session.payment_intent.as_ref().and_then(|intent| intent.status.as_deref())
}

/// The reading that means "the funds are available": the session's own settled status, or an
/// expanded payment that succeeded. Either wins over any earlier reading, from any state.
fn is_paid(session: &CheckoutSession) -> bool {
    session.is_settled() || intent_status(session) == Some("succeeded")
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

    /// A session still waiting on its payment, with the expanded payment's status when given.
    fn delayed(intent: Option<&str>) -> CheckoutSession {
        let mut value = serde_json::json!({"id":"cs_1","status":"complete","payment_status":"unpaid","client_reference_id":"acct_1"});
        if let Some(status) = intent {
            value["payment_intent"] = serde_json::json!({"id":"pi_1","status":status});
        }
        session(value)
    }

    // SC-06: after a failed asynchronous payment the session still reads complete + unpaid,
    // exactly like one still settling; the payment's own status tells them apart.
    #[test]
    fn a_failed_delayed_payment_fails_the_attempt() {
        for failed in ["requires_payment_method", "canceled"] {
            let mut a = attempt();
            a.created(&open()).unwrap();
            a.observe(&delayed(Some(failed))).unwrap();
            assert_eq!(a.state, AttemptState::Failed { session_id: "cs_1".into() }, "{failed}");
            assert!(!a.is_open(), "{failed}: a failed attempt is closed, so Buy can start another");
            assert_eq!(a.session_id(), Some("cs_1"), "{failed}: the reference is kept");
        }
    }

    // Paid stays the last word: the failed-looking reading may arrive first, and a later
    // paid one still confirms. A failed reading after it cannot undo it.
    #[test]
    fn paid_still_wins_over_failed() {
        let mut a = attempt();
        a.created(&open()).unwrap();
        a.observe(&delayed(Some("canceled"))).unwrap();
        assert!(matches!(a.state, AttemptState::Failed { .. }));
        let mut paid = open();
        paid.status = Some("complete".into());
        paid.payment_status = Some("paid".into());
        a.observe(&paid).unwrap();
        assert_eq!(a.state, AttemptState::Confirmed { session_id: "cs_1".into() }, "a settled payment wins over the failed reading");
        a.observe(&delayed(Some("canceled"))).unwrap();
        assert_eq!(a.state, AttemptState::Confirmed { session_id: "cs_1".into() }, "a failed reading cannot undo a paid one");

        // The contract's reading: a succeeded payment intent means the funds are available.
        let mut b = attempt();
        b.created(&open()).unwrap();
        b.observe(&delayed(Some("succeeded"))).unwrap();
        assert_eq!(b.state, AttemptState::Confirmed { session_id: "cs_1".into() });

        // And it wins from a failed attempt too: the funds are available whatever an earlier
        // reading said.
        let mut c = attempt();
        c.created(&open()).unwrap();
        c.observe(&delayed(Some("canceled"))).unwrap();
        assert!(matches!(c.state, AttemptState::Failed { .. }));
        c.observe(&delayed(Some("succeeded"))).unwrap();
        assert_eq!(c.state, AttemptState::Confirmed { session_id: "cs_1".into() }, "a succeeded intent wins from Failed");
    }

    // A creation replayed after a crash may find a session already past its hosted page: with
    // no page URL the reading's own rules apply, instead of a protocol error that would trap
    // every later Buy for the purchase.
    #[test]
    fn a_replayed_creation_applies_the_reading_rules() {
        let mut failed = attempt();
        failed.created(&delayed(Some("requires_payment_method"))).unwrap();
        assert_eq!(failed.state, AttemptState::Failed { session_id: "cs_1".into() });
        assert!(!failed.is_open());

        let mut processing = attempt();
        processing.created(&delayed(Some("processing"))).unwrap();
        assert_eq!(processing.state, AttemptState::Creating, "a settling payment leaves the attempt resumable");
        assert!(processing.is_open());

        let mut succeeded = attempt();
        succeeded.created(&delayed(Some("succeeded"))).unwrap();
        assert_eq!(succeeded.state, AttemptState::Confirmed { session_id: "cs_1".into() });

        let mut expired = attempt();
        let mut lapsed = delayed(None);
        lapsed.status = Some("expired".into());
        expired.created(&lapsed).unwrap();
        assert_eq!(expired.state, AttemptState::Expired { session_id: "cs_1".into() });

        // An `open` session with no page URL is still a malformed answer: nothing to open and
        // nothing settled.
        let mut waiting = attempt();
        let mut no_page = delayed(None);
        no_page.status = Some("open".into());
        assert_eq!(waiting.created(&no_page).unwrap_err().kind, PaymentErrorKind::Protocol);
        assert_eq!(waiting.state, AttemptState::Creating);
    }

    #[test]
    fn processing_keeps_waiting() {
        for waiting in ["processing", "requires_action", "requires_confirmation", "requires_capture"] {
            let mut a = attempt();
            a.created(&open()).unwrap();
            a.observe(&delayed(Some(waiting))).unwrap();
            assert!(matches!(a.state, AttemptState::AwaitingPayment { .. }), "{waiting}: still settling, not failed");
            assert!(a.is_open(), "{waiting}");
        }
        // A missing payment, or one without a status, says nothing about failure.
        for session in [delayed(None), {
            let mut value = serde_json::json!({"id":"cs_1","status":"complete","payment_status":"unpaid","client_reference_id":"acct_1"});
            value["payment_intent"] = serde_json::json!({"id":"pi_1"});
            session(value)
        }] {
            let mut a = attempt();
            a.created(&open()).unwrap();
            a.observe(&session).unwrap();
            assert!(a.is_open(), "an unknown payment status keeps waiting");
        }
        // Only after the session is complete: while it is open the customer has not finished.
        let mut a = attempt();
        a.created(&open()).unwrap();
        let mut still_open = delayed(Some("requires_payment_method"));
        still_open.status = Some("open".into());
        a.observe(&still_open).unwrap();
        assert!(matches!(a.state, AttemptState::AwaitingPayment { .. }), "an open checkout at requires_payment_method may still be paid");
    }

    #[test]
    fn a_skill_purchase_keeps_its_listing_version_and_lifecycle() {
        let mut a = PurchaseAttempt::new(Purchase::Skill { listing_id: "listing-1".into(), version_id: Some("version-1".into()) }, "acct_1", 1_000);
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(
            json["purchase"],
            serde_json::json!({"kind":"skill","listing_id":"listing-1","version_id":"version-1"}),
            "the persisted attempt names the listing and optional version"
        );
        let back: PurchaseAttempt = serde_json::from_value(json).unwrap();
        assert_eq!(back.purchase, a.purchase);
        assert_eq!(back.idempotency_key, a.idempotency_key);

        let mut session = open();
        session.url = Some("https://checkout.pay.buddy.app/c/cs_1".into());
        session.metadata.insert("purchase".into(), "skill".into());
        session.metadata.insert("listing_id".into(), "listing-1".into());
        a.created(&session).unwrap();
        assert!(matches!(a.state, AttemptState::AwaitingPayment { .. }));

        let mut expired = session.clone();
        expired.status = Some("expired".into());
        a.observe(&expired).unwrap();
        assert_eq!(a.state, AttemptState::Expired { session_id: "cs_1".into() });
        assert!(!a.is_open(), "an expired checkout allows a fresh purchase attempt");

        let mut failed = PurchaseAttempt::new(Purchase::Skill { listing_id: "listing-1".into(), version_id: None }, "acct_1", 1_000);
        failed.created(&session).unwrap();
        let mut delayed = session.clone();
        delayed.status = Some("complete".into());
        delayed.payment_status = Some("unpaid".into());
        delayed.payment_intent = Some(crate::session::PaymentIntentRef { status: Some("requires_payment_method".into()) });
        failed.observe(&delayed).unwrap();
        assert_eq!(failed.state, AttemptState::Failed { session_id: "cs_1".into() });
        assert!(!failed.is_open());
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
