//! The simulated payment processor behind the payment gateway.
//!
//! The gateway (`payments`) serves the checkout API the app speaks. This module is the
//! processor behind it: it hosts the checkout sessions and payment intents, emits the signed
//! webhook events the gateway verifies, and lets a test drive the hosted page through the
//! control endpoint (`pay`, `decline`, `pay_async`, `async_succeed`, `async_fail`, `expire`,
//! `refund`, `dispute`, `dispute_lost`, `dispute_won`).
//!
//! Money here is integer cents: the processor speaks cents, and the gateway converts to
//! micro-dollars when it posts to the wallet and the journal (one cent is 10,000
//! micro-dollars, the server design's convention).
//!
//! The events emitted, and their objects:
//!
//! - `checkout.session.completed` after an immediate payment (`payment_status` `paid`) and
//!   after a delayed method completes its checkout (`payment_status` `unpaid`);
//! - `checkout.session.async_payment_succeeded` and `.async_payment_failed` for a delayed
//!   payment's outcome;
//! - `checkout.session.expired` for an abandoned checkout;
//! - `charge.refunded` carrying `refund_id` and `refund_amount`, this refund's delta, so the
//!   gateway can reverse exactly what was returned even when refunds are partial;
//! - `charge.dispute.created`, `charge.dispute.funds_withdrawn` and
//!   `charge.dispute.funds_reinstated`.
//!
//! The signature is the processor's usual shape: `t` is the signing moment in Unix seconds
//! and each `v1` is the lowercase hex HMAC-SHA256 of `"<t>.<raw body>"` under a signing
//! secret. The gateway accepts every configured secret, so a rotation window with two active
//! secrets verifies. A test can choose which configured secret the processor signs with
//! through the control endpoint.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

use crate::state::ServerSettings;

/// The lookup key of the free-amount top-up price. The contract names it; a client may not.
pub(crate) const TOP_UP_LOOKUP_KEY: &str = "credit_top_up";

/// What a checkout buys. The names are the design's purchase kinds; the marketplace's skill
/// purchases are outside this simulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PurchaseKind {
    TimePass,
    CreditTopUp,
}

impl PurchaseKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PurchaseKind::TimePass => "time_pass",
            PurchaseKind::CreditTopUp => "credit_top_up",
        }
    }
}

/// The checkout session's own lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionStatus {
    Open,
    Complete,
    Expired,
}

impl SessionStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Open => "open",
            SessionStatus::Complete => "complete",
            SessionStatus::Expired => "expired",
        }
    }
}

/// Whether the money behind a session has settled.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaymentStatus {
    Unpaid,
    Paid,
    NoPaymentRequired,
}

impl PaymentStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PaymentStatus::Unpaid => "unpaid",
            PaymentStatus::Paid => "paid",
            PaymentStatus::NoPaymentRequired => "no_payment_required",
        }
    }
}

/// The payment's lifecycle, as the app reads it expanded from the session. The statuses are
/// the processor's names; the app turns `succeeded` into paid and `requires_payment_method` or
/// `canceled` into failed after the session is complete (SC-06).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntentStatus {
    RequiresPaymentMethod,
    Processing,
    Succeeded,
    Canceled,
}

impl IntentStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            IntentStatus::RequiresPaymentMethod => "requires_payment_method",
            IntentStatus::Processing => "processing",
            IntentStatus::Succeeded => "succeeded",
            IntentStatus::Canceled => "canceled",
        }
    }
}

/// One checkout session. The gateway answers its API from this row; the fields the app reads
/// are the contract's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckoutSession {
    pub id: String,
    pub account_id: String,
    /// The creation idempotency key the session was opened under.
    pub client_key: String,
    pub status: SessionStatus,
    pub payment_status: PaymentStatus,
    pub amount_cents: i64,
    pub currency: String,
    pub payment_intent_id: String,
    /// Created when the payment succeeds; a refund or a dispute names it.
    pub charge_id: Option<String>,
    pub expires_at: i64,
    pub created_at: i64,
    /// The checkout's metadata: purchase kind, plan key and the app's attempt id.
    pub metadata: BTreeMap<String, String>,
}

/// One payment intent, the payment behind a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaymentIntent {
    pub id: String,
    pub session_id: String,
    pub status: IntentStatus,
    pub amount_cents: i64,
}

/// A signed webhook body, ready to deliver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignedEvent {
    pub body: String,
    pub signature: String,
}

/// One delivery of a signed event: how many copies, and how late.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Delivery {
    pub body: String,
    pub signature: String,
    /// Total deliveries, the original included.
    pub copies: u8,
    pub delay: Option<Duration>,
}

/// The payment-only faults the processor's delivery gives effect to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebhookFaults {
    /// Every event is delivered this many times in total (at least once).
    pub duplicate: u8,
    /// Deliveries are held and flushed newest-first when a second one is generated.
    pub reorder: bool,
    /// Every delivery waits this long before it is sent.
    pub delay: Option<Duration>,
    /// Events are generated but never delivered; reconciliation must repair them.
    pub drop: bool,
}

/// Why a page action could not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionError {
    UnknownSession,
    NotPaid,
    RefundTooLarge,
    /// The payment has an open or lost dispute; its funds are not refundable while the
    /// dispute owns them.
    DisputeOpen,
    UnknownDispute,
}

/// One page action a scenario drives through the control endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcessorAction {
    Pay(String),
    Decline(String),
    PayAsync(String),
    AsyncSucceed(String),
    AsyncFail(String),
    Expire(String),
    Refund { session_id: String, amount_cents: i64 },
    Dispute(String),
    DisputeLost(String),
    DisputeWon(String),
}

/// A dispute the processor is handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisputeStage {
    Opened,
    FundsWithdrawn,
    Won,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessorDispute {
    pub id: String,
    pub session_id: String,
    pub charge_id: String,
    pub amount_cents: i64,
    pub stage: DisputeStage,
    /// Whether the funds left; a win after a loss reinstates them.
    pub withdrawn: bool,
}

/// Everything the processor simulates: sessions, intents, the signing secret, the held
/// deliveries of the reorder fault, the refunded totals and the disputes.
#[derive(Debug)]
pub(crate) struct ProcessorBook {
    sessions: Vec<CheckoutSession>,
    intents: Vec<PaymentIntent>,
    /// The secret deliveries are signed with. It is a test value.
    signing_secret: String,
    /// Deliveries the reorder fault holds back.
    pending: Vec<Delivery>,
    refunded_by_session: HashMap<String, i64>,
    disputes: Vec<ProcessorDispute>,
}

impl ProcessorBook {
    pub(crate) fn new(settings: &ServerSettings) -> ProcessorBook {
        let signing_secret = settings.webhook_secrets.first().cloned().unwrap_or_default();
        ProcessorBook {
            sessions: Vec::new(),
            intents: Vec::new(),
            signing_secret,
            pending: Vec::new(),
            refunded_by_session: HashMap::new(),
            disputes: Vec::new(),
        }
    }

    pub(crate) fn sessions(&self) -> &[CheckoutSession] {
        &self.sessions
    }

    pub(crate) fn session(&self, id: &str) -> Option<&CheckoutSession> {
        self.sessions.iter().find(|session| session.id == id)
    }

    pub(crate) fn intent(&self, id: &str) -> Option<&PaymentIntent> {
        self.intents.iter().find(|intent| intent.id == id)
    }

    pub(crate) fn sign_webhooks_with(&mut self, secret: String) {
        self.signing_secret = secret;
    }

    /// Opens a checkout session and its payment intent. The gateway has already validated the
    /// request; this only records what the processor would record.
    pub(crate) fn open_session(&mut self, request: &SessionRequest, client_key: &str, now: i64, ttl_secs: i64) -> CheckoutSession {
        let session_id = format!("cs_{}", Uuid::new_v4().simple());
        let intent_id = format!("pi_{}", Uuid::new_v4().simple());
        let mut metadata = BTreeMap::new();
        metadata.insert("purchase".to_owned(), request.kind.as_str().to_owned());
        if let Some(plan) = &request.plan_key {
            metadata.insert("plan".to_owned(), plan.clone());
        }
        if let Some(attempt) = &request.attempt {
            metadata.insert("attempt".to_owned(), attempt.clone());
        }
        self.intents.push(PaymentIntent {
            id: intent_id.clone(),
            session_id: session_id.clone(),
            status: IntentStatus::RequiresPaymentMethod,
            amount_cents: request.amount_cents,
        });
        let session = CheckoutSession {
            id: session_id,
            account_id: request.account_id.clone(),
            client_key: client_key.to_owned(),
            status: SessionStatus::Open,
            payment_status: PaymentStatus::Unpaid,
            amount_cents: request.amount_cents,
            currency: request.currency.clone(),
            payment_intent_id: intent_id,
            charge_id: None,
            expires_at: now.saturating_add(ttl_secs),
            created_at: now,
            metadata,
        };
        self.sessions.push(session.clone());
        session
    }

    /// Applies one page action and returns the events it emits. Nothing is delivered here.
    pub(crate) fn apply(&mut self, action: ProcessorAction, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        match action {
            ProcessorAction::Pay(session_id) => self.pay(&session_id, now),
            ProcessorAction::Decline(session_id) => self.decline(&session_id),
            ProcessorAction::PayAsync(session_id) => self.pay_async(&session_id, now),
            ProcessorAction::AsyncSucceed(session_id) => self.async_succeed(&session_id, now),
            ProcessorAction::AsyncFail(session_id) => self.async_fail(&session_id, now),
            ProcessorAction::Expire(session_id) => self.expire(&session_id, now),
            ProcessorAction::Refund { session_id, amount_cents } => self.refund(&session_id, amount_cents, now),
            ProcessorAction::Dispute(session_id) => self.dispute(&session_id, now),
            ProcessorAction::DisputeLost(session_id) => self.dispute_lost(&session_id, now),
            ProcessorAction::DisputeWon(session_id) => self.dispute_won(&session_id, now),
        }
    }

    fn index(&self, session_id: &str) -> Result<usize, ActionError> {
        self.sessions.iter().position(|session| session.id == session_id).ok_or(ActionError::UnknownSession)
    }

    /// The person completes the payment on the hosted page.
    fn pay(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            // Paying an already paid session changes nothing and emits nothing.
            return Ok(Vec::new());
        }
        self.complete_payment(index, true);
        let object = self.session_object(index);
        Ok(vec![self.sign_event("checkout.session.completed", object, now)])
    }

    /// The first card is declined. The checkout stays open so the person can pay later
    /// (SC-03); nothing is recorded financially and no event is emitted.
    fn decline(&mut self, session_id: &str) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            return Ok(Vec::new());
        }
        let intent_id = self.sessions[index].payment_intent_id.clone();
        if let Some(intent) = self.intents.iter_mut().find(|intent| intent.id == intent_id) {
            intent.status = IntentStatus::RequiresPaymentMethod;
        }
        Ok(Vec::new())
    }

    /// A delayed payment method completes the checkout: the session reads complete and
    /// unpaid until the payment settles.
    fn pay_async(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            return Ok(Vec::new());
        }
        self.complete_payment(index, false);
        let object = self.session_object(index);
        Ok(vec![self.sign_event("checkout.session.completed", object, now)])
    }

    fn async_succeed(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            return Ok(Vec::new());
        }
        self.complete_payment(index, true);
        let object = self.session_object(index);
        Ok(vec![self.sign_event("checkout.session.async_payment_succeeded", object, now)])
    }

    fn async_fail(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            // A settled payment is final; a late asynchronous failure cannot undo it, and its
            // intent stays succeeded (a paid session with a failed intent would break the
            // session-consistency invariant).
            return Ok(Vec::new());
        }
        let intent_id = self.sessions[index].payment_intent_id.clone();
        if let Some(intent) = self.intents.iter_mut().find(|intent| intent.id == intent_id) {
            intent.status = IntentStatus::RequiresPaymentMethod;
        }
        let session = &mut self.sessions[index];
        session.status = SessionStatus::Complete;
        session.payment_status = PaymentStatus::Unpaid;
        let object = self.session_object(index);
        Ok(vec![self.sign_event("checkout.session.async_payment_failed", object, now)])
    }

    /// The checkout lapses unpaid (SC-04). A paid session never expires (SC-09: paid wins).
    fn expire(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        if self.sessions[index].payment_status == PaymentStatus::Paid {
            return Ok(Vec::new());
        }
        self.sessions[index].status = SessionStatus::Expired;
        self.sessions[index].payment_status = PaymentStatus::Unpaid;
        let object = self.session_object(index);
        Ok(vec![self.sign_event("checkout.session.expired", object, now)])
    }

    fn refund(&mut self, session_id: &str, amount_cents: i64, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        let Some(charge_id) = self.sessions[index].charge_id.clone() else {
            return Err(ActionError::NotPaid);
        };
        // A dispute owns the funds until it is won; a refund while it is open or lost would
        // reverse the same money twice.
        if self.disputes.iter().any(|dispute| dispute.session_id == session_id && dispute.stage != DisputeStage::Won) {
            return Err(ActionError::DisputeOpen);
        }
        if amount_cents <= 0 {
            return Err(ActionError::RefundTooLarge);
        }
        let already = self.refunded_by_session.get(session_id).copied().unwrap_or(0);
        let total = self.sessions[index].amount_cents;
        if already.saturating_add(amount_cents) > total {
            return Err(ActionError::RefundTooLarge);
        }
        let cumulative = already.saturating_add(amount_cents);
        self.refunded_by_session.insert(session_id.to_owned(), cumulative);
        let refund_id = format!("re_{}", Uuid::new_v4().simple());
        let object = json!({
            "id": charge_id,
            "object": "charge",
            "payment_intent": self.sessions[index].payment_intent_id,
            "amount": total,
            "amount_refunded": cumulative,
            "currency": self.sessions[index].currency,
            "refund_id": refund_id,
            "refund_amount": amount_cents,
        });
        Ok(vec![self.sign_event("charge.refunded", object, now)])
    }

    fn dispute_amount(&self, session_id: &str) -> i64 {
        match self.session(session_id) {
            Some(session) => session.amount_cents.saturating_sub(self.refunded_by_session.get(session_id).copied().unwrap_or(0)),
            None => 0,
        }
    }

    fn dispute(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let index = self.index(session_id)?;
        let Some(charge_id) = self.sessions[index].charge_id.clone() else {
            return Err(ActionError::NotPaid);
        };
        let amount_cents = self.dispute_amount(session_id);
        let dispute_id = format!("dp_{}", Uuid::new_v4().simple());
        self.disputes.push(ProcessorDispute {
            id: dispute_id.clone(),
            session_id: session_id.to_owned(),
            charge_id: charge_id.clone(),
            amount_cents,
            stage: DisputeStage::Opened,
            withdrawn: false,
        });
        let object = self.dispute_object(index, &dispute_id, &charge_id, amount_cents, "needs_response");
        Ok(vec![self.sign_event("charge.dispute.created", object, now)])
    }

    /// The dispute is lost: the funds leave. A second loss of the same dispute emits nothing.
    fn dispute_lost(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let position = self.disputes.iter().position(|dispute| dispute.session_id == session_id).ok_or(ActionError::UnknownDispute)?;
        let index = self.index(session_id)?;
        let mut events = Vec::new();
        let dispute = self.disputes[position].clone();
        match dispute.stage {
            DisputeStage::Opened => {
                self.disputes[position].stage = DisputeStage::FundsWithdrawn;
                self.disputes[position].withdrawn = true;
                let object = self.dispute_object(index, &dispute.id, &dispute.charge_id, dispute.amount_cents, "lost");
                events.push(self.sign_event("charge.dispute.funds_withdrawn", object, now));
            }
            DisputeStage::FundsWithdrawn => {}
            DisputeStage::Won => {}
        }
        Ok(events)
    }

    /// The dispute is won: what a withdrawal took is reinstated. A win from `opened` first
    /// withdraws the funds so the reinstatement reverses a real movement.
    fn dispute_won(&mut self, session_id: &str, now: i64) -> Result<Vec<SignedEvent>, ActionError> {
        let position = self.disputes.iter().position(|dispute| dispute.session_id == session_id).ok_or(ActionError::UnknownDispute)?;
        let index = self.index(session_id)?;
        let mut events = Vec::new();
        let dispute = self.disputes[position].clone();
        match dispute.stage {
            DisputeStage::Opened => {
                let object = self.dispute_object(index, &dispute.id, &dispute.charge_id, dispute.amount_cents, "won");
                events.push(self.sign_event("charge.dispute.funds_withdrawn", object.clone(), now));
                events.push(self.sign_event("charge.dispute.funds_reinstated", object, now));
                self.disputes[position].stage = DisputeStage::Won;
                self.disputes[position].withdrawn = true;
            }
            DisputeStage::FundsWithdrawn => {
                let object = self.dispute_object(index, &dispute.id, &dispute.charge_id, dispute.amount_cents, "won");
                events.push(self.sign_event("charge.dispute.funds_reinstated", object, now));
                self.disputes[position].stage = DisputeStage::Won;
            }
            DisputeStage::Won => {}
        }
        Ok(events)
    }

    fn dispute_object(&self, session_index: usize, dispute_id: &str, charge_id: &str, amount_cents: i64, status: &str) -> Value {
        json!({
            "id": dispute_id,
            "object": "dispute",
            "charge": charge_id,
            "payment_intent": self.sessions[session_index].payment_intent_id,
            "amount": amount_cents,
            "currency": self.sessions[session_index].currency,
            "status": status,
        })
    }

    fn complete_payment(&mut self, index: usize, paid: bool) {
        let intent_id = self.sessions[index].payment_intent_id.clone();
        if let Some(intent) = self.intents.iter_mut().find(|intent| intent.id == intent_id) {
            intent.status = if paid { IntentStatus::Succeeded } else { IntentStatus::Processing };
        }
        let session = &mut self.sessions[index];
        session.status = SessionStatus::Complete;
        if paid {
            session.payment_status = PaymentStatus::Paid;
            if session.charge_id.is_none() {
                session.charge_id = Some(format!("ch_{}", Uuid::new_v4().simple()));
            }
        } else if session.payment_status != PaymentStatus::Paid {
            session.payment_status = PaymentStatus::Unpaid;
        }
    }

    /// Applies the state a verified event claims for its session. The processor's own record
    /// moves forward only: a paid session never regresses, and an expired one stays expired
    /// for an unpaid claim.
    pub(crate) fn apply_session_claim(&mut self, session_id: &str, status: &str, payment_status: &str) {
        let Some(index) = self.sessions.iter().position(|session| session.id == session_id) else { return };
        let intent_id = self.sessions[index].payment_intent_id.clone();
        let session = &mut self.sessions[index];
        let paid = matches!(payment_status, "paid" | "no_payment_required");
        if paid {
            session.payment_status = PaymentStatus::Paid;
            session.status = SessionStatus::Complete;
            if session.charge_id.is_none() {
                session.charge_id = Some(format!("ch_{}", Uuid::new_v4().simple()));
            }
        } else {
            match status {
                "complete" if session.status != SessionStatus::Expired => session.status = SessionStatus::Complete,
                "expired" if session.payment_status != PaymentStatus::Paid => session.status = SessionStatus::Expired,
                _ => {}
            }
        }
        if paid {
            // A paid claim always means the payment succeeded; the processor's own page
            // actions set `processing` and `requires_payment_method` before the event.
            if let Some(intent) = self.intents.iter_mut().find(|intent| intent.id == intent_id) {
                intent.status = IntentStatus::Succeeded;
            }
        }
    }

    fn session_object(&self, index: usize) -> Value {
        let session = &self.sessions[index];
        let intent = self.intent(&session.payment_intent_id);
        json!({
            "id": session.id,
            "object": "checkout.session",
            "status": session.status.as_str(),
            "payment_status": session.payment_status.as_str(),
            "client_reference_id": session.account_id,
            "amount_total": session.amount_cents,
            "currency": session.currency,
            "expires_at": session.expires_at,
            "metadata": session.metadata,
            "payment_intent": intent.map(|intent| json!({
                "id": intent.id,
                "object": "payment_intent",
                "status": intent.status.as_str(),
            })),
        })
    }

    fn sign_event(&self, event_type: &str, object: Value, at: i64) -> SignedEvent {
        let body = json!({
            "id": format!("evt_{}", Uuid::new_v4().simple()),
            "object": "event",
            "type": event_type,
            "created": at,
            "livemode": false,
            "data": {"object": object},
        })
        .to_string();
        let signature = sign_payload(&self.signing_secret, at, body.as_bytes());
        SignedEvent { body, signature }
    }

    /// Applies the delivery faults to the emitted events: drops them, duplicates them, delays
    /// them or holds them for the reorder flush.
    pub(crate) fn queue(&mut self, events: Vec<SignedEvent>, faults: &WebhookFaults) -> Vec<Delivery> {
        if faults.drop {
            return Vec::new();
        }
        let copies = faults.duplicate.max(1);
        let mut ready = Vec::new();
        for event in events {
            let delivery = Delivery { body: event.body, signature: event.signature, copies, delay: faults.delay };
            if faults.reorder {
                self.pending.push(delivery);
                if self.pending.len() >= 2 {
                    let mut flush: Vec<Delivery> = self.pending.drain(..).collect();
                    flush.reverse();
                    ready.extend(flush);
                }
            } else {
                ready.push(delivery);
            }
        }
        ready
    }

    /// The deliveries the reorder fault held back, newest generation first.
    pub(crate) fn flush_pending(&mut self) -> Vec<Delivery> {
        let mut flush: Vec<Delivery> = self.pending.drain(..).collect();
        flush.reverse();
        flush
    }
}

/// A checkout request the gateway has validated and passes to the processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionRequest {
    pub account_id: String,
    pub kind: PurchaseKind,
    pub plan_key: Option<String>,
    pub plan_months: Option<u32>,
    pub amount_cents: i64,
    pub currency: String,
    pub attempt: Option<String>,
}

/// Signs `"<t>.<body>"` with the secret and renders the processor's signature header.
pub(crate) fn sign_payload(secret: &str, at: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(&signed_payload(at, body));
    format!("t={at},v1={}", hex(&mac.finalize().into_bytes()))
}

/// The exact bytes a signature covers: the timestamp, a dot, the raw body.
fn signed_payload(at: i64, body: &[u8]) -> Vec<u8> {
    let mut signed = Vec::with_capacity(body.len() + 24);
    signed.extend_from_slice(at.to_string().as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(body);
    signed
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Decodes a lowercase or uppercase hex string; a malformed value is not a signature.
pub(crate) fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        bytes.push((high << 4) | low);
    }
    Some(bytes)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// Calendar arithmetic for the pass's months (OQ-3): a pass extends by calendar months in UTC,
// clamped to the target month's last day (31 January plus one month is 28 or 29 February).

pub(crate) fn add_months(unix: i64, months: u32) -> i64 {
    let days = unix.div_euclid(86_400);
    let seconds = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let total = year.saturating_mul(12).saturating_add(month - 1).saturating_add(i64::from(months));
    let new_year = total.div_euclid(12);
    let new_month = total.rem_euclid(12) + 1;
    let new_day = day.min(days_in_month(new_year, new_month));
    days_from_civil(new_year, new_month, new_day).saturating_mul(86_400).saturating_add(seconds)
}

/// Howard Hinnant's civil-from-days: a Unix day count to a proleptic Gregorian date in UTC.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 30,
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i64, month: i64, day: i64) -> i64 {
        days_from_civil(year, month, day) * 86_400
    }

    fn parts(unix: i64) -> (i64, i64, i64) {
        civil_from_days(unix.div_euclid(86_400))
    }

    #[test]
    fn a_month_is_a_calendar_month_clamped_to_the_months_last_day() {
        assert_eq!(parts(add_months(date(2026, 1, 31), 1)), (2026, 2, 28), "31 January plus one month is 28 February");
        assert_eq!(parts(add_months(date(2028, 1, 31), 1)), (2028, 2, 29), "a leap year has 29 February");
        assert_eq!(parts(add_months(date(2026, 1, 15), 3)), (2026, 4, 15));
        assert_eq!(parts(add_months(date(2026, 11, 30), 9)), (2027, 8, 30), "a pass spans a year boundary");
        assert_eq!(parts(add_months(date(2026, 1, 1), 12)), (2027, 1, 1));
    }

    #[test]
    fn the_time_of_day_is_kept() {
        let moment = date(2026, 5, 10) + 3_600 * 7 + 59;
        assert_eq!(add_months(moment, 1) - date(2026, 6, 10), 3_600 * 7 + 59);
    }

    #[test]
    fn signatures_round_trip_through_the_verifier_shape() {
        let body = b"{\"id\":\"evt_1\"}";
        let signature = sign_payload("secret-a", 1_700_000_000, body);
        assert!(signature.starts_with("t=1700000000,v1="));
        let (_, tag) = signature.split_once("v1=").expect("a v1 tag");
        let decoded = decode_hex(tag).expect("the tag is hex");
        let mut mac = Hmac::<Sha256>::new_from_slice(b"secret-a").expect("HMAC accepts any key");
        mac.update(&signed_payload(1_700_000_000, body));
        assert!(mac.verify_slice(&decoded).is_ok(), "the tag verifies over the timestamped body");
        assert!(decode_hex("zz").is_none(), "a non-hex tag is not a signature");
    }
}
