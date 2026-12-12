//! The payment gateway's routes, its webhook endpoint and its side of the payment book.
//!
//! The routes implement the payment gateway contract in
//! `docs/golden-retriever/contracts/payment-gateway.md` over the processor simulator in
//! `processor`:
//!
//! - `GET /pay/v1/prices` lists the plan prices and the top-up price by lookup key; a route's
//!   sales switch deactivates its prices (SC-16, SC-65);
//! - `POST /pay/v1/checkout/sessions` creates a checkout idempotently under
//!   `<account>:<Idempotency-Key>`, binds the account from the token, and refuses a price that
//!   is not the server's own table;
//! - `GET /pay/v1/checkout/sessions/{id}` answers only the owner, forwards
//!   `expand[]=payment_intent`, and fulfils a paid session on the read when the webhook missed
//!   it;
//! - `POST /pay/webhooks` verifies the processor's signature over the raw body with a
//!   five-minute tolerance and every configured secret, deduplicates by event id and by
//!   `(object id, type)` for fulfilment events, and fulfils exactly once (SRV-4);
//! - `GET /pay/checkout/{id}` is the hosted page the app opens; a test drives the page
//!   through the control endpoint, never through this page.
//!
//! Money is integer micro-dollars in the book and the journal, and integer cents on the
//! processor's wire. The gateway converts at the boundary with one cent = 10,000 micro-dollars
//! (server design, section 4.1). A top-up posts the wallet liability and a balanced journal
//! entry with the processor's fee capitalized; a pass purchase posts deferred pass revenue and
//! extends the account's pass from the later of now and the current end by the plan's calendar
//! months (OQ-3).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::control::loopback_client;
use crate::ledger::{CauseType, EntryKind, JournalEntry, JournalLine, Ledger, LedgerError, Posting, Violation, WalletTransaction};
use crate::models::{ModelBook, authenticate, consume_lost_response, lost_body, status_fault, status_response};
use crate::processor::{
    ActionError, CheckoutSession, Delivery, IntentStatus, PaymentStatus, ProcessorAction, ProcessorBook, PurchaseKind, SessionRequest, SessionStatus,
    add_months, decode_hex, hex,
};
use crate::state::{Fault, Route, ServerSettings, SimAccount, SimConfig, SimState};

const PRICES_PATH: &str = "/pay/v1/prices";
const CREATE_PATH: &str = "/pay/v1/checkout/sessions";
const SESSION_PATH: &str = "/pay/v1/checkout/sessions";
const WEBHOOK_PATH: &str = "/pay/webhooks";

/// One cent is 10,000 micro-dollars of the same currency (server design, section 4.1).
fn micro(cents: i64) -> i64 {
    cents.saturating_mul(10_000)
}

/// The gateway's sub-router, nested at `/pay`.
pub(crate) fn router() -> Router<Arc<SimState>> {
    Router::new()
        .route("/v1/prices", get(prices))
        .route("/v1/checkout/sessions", post(create_session))
        .route("/v1/checkout/sessions/{id}", get(read_session))
        .route("/webhooks", post(webhook))
        .route("/checkout/{id}", get(checkout_page))
}

// --- The payment book (the gateway's side) ------------------------------------------------

/// Where a purchase is in its life. The names are the design's `purchase` states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PurchaseState {
    Pending,
    Paid,
    Fulfilled,
    Failed,
    Expired,
    PartiallyRefunded,
    Refunded,
    Disputed,
}

impl PurchaseState {
    #[allow(dead_code)]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PurchaseState::Pending => "pending",
            PurchaseState::Paid => "paid",
            PurchaseState::Fulfilled => "fulfilled",
            PurchaseState::Failed => "failed",
            PurchaseState::Expired => "expired",
            PurchaseState::PartiallyRefunded => "partially_refunded",
            PurchaseState::Refunded => "refunded",
            PurchaseState::Disputed => "disputed",
        }
    }

    /// A fulfilled purchase has had its one fulfilment; a refund or a dispute happens after.
    pub(crate) fn is_fulfilled(self) -> bool {
        matches!(self, PurchaseState::Fulfilled | PurchaseState::PartiallyRefunded | PurchaseState::Refunded | PurchaseState::Disputed)
    }
}

/// One purchase, following the design's `purchase` row: the account's idempotency key and the
/// session are unique, the state moves forward, and the effects are idempotent (SRV-4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Purchase {
    pub id: String,
    pub account_id: String,
    pub buddy_id: String,
    pub kind: PurchaseKind,
    pub plan_key: Option<String>,
    pub plan_months: Option<u32>,
    pub amount_cents: i64,
    /// The processor's fee on this payment, fixed when the checkout was created.
    pub fee_cents: i64,
    pub currency: String,
    pub client_key: String,
    pub attempt: Option<String>,
    pub session_id: String,
    pub payment_intent_id: String,
    pub state: PurchaseState,
    /// Refunds and dispute withdrawals net of reinstatements.
    pub amount_reversed_cents: i64,
    pub created_at: i64,
    pub paid_at: Option<i64>,
    pub fulfilled_at: Option<i64>,
}

/// One refund the processor reported, following the design's `refund_record`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RefundRecord {
    pub id: String,
    pub purchase_id: String,
    pub amount_cents: i64,
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisputeState {
    Opened,
    FundsWithdrawn,
    Won,
}

/// One dispute the processor reported, following the design's `dispute_record`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisputeRecord {
    pub id: String,
    pub purchase_id: String,
    pub amount_cents: i64,
    pub state: DisputeState,
    /// Whether the funds left for this dispute.
    pub withdrawn: bool,
    /// Whether a win reinstated them.
    pub reinstated: bool,
    /// A win arrived before its withdrawal (a reordered pair); it is applied with the
    /// withdrawal so the net movement is zero and the win stands.
    pub pending_reinstatement: bool,
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventOutcome {
    Fulfilled,
    Recorded,
    Duplicate,
    Ignored,
    Refunded,
    DisputeOpened,
    DisputeWithdrawn,
    DisputeReinstated,
}

impl EventOutcome {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EventOutcome::Fulfilled => "fulfilled",
            EventOutcome::Recorded => "recorded",
            EventOutcome::Duplicate => "duplicate",
            EventOutcome::Ignored => "ignored",
            EventOutcome::Refunded => "refunded",
            EventOutcome::DisputeOpened => "dispute_opened",
            EventOutcome::DisputeWithdrawn => "dispute_withdrawn",
            EventOutcome::DisputeReinstated => "dispute_reinstated",
        }
    }
}

/// One received processor event, following the design's `processor_event` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessorEvent {
    pub row_id: String,
    pub event_id: String,
    pub event_type: String,
    pub object_id: String,
    pub received_at: i64,
    pub processed_at: Option<i64>,
    pub outcome: EventOutcome,
    pub payload_hash: String,
}

/// What a creation request must be to be the same attempt: the idempotency key's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CreationPrint {
    pub kind: String,
    pub plan_key: String,
    pub amount_cents: i64,
    pub currency: String,
    pub product: String,
    pub success_url: String,
    pub cancel_url: String,
    pub attempt: String,
}

/// The gateway's payment rows.
#[derive(Debug, Default)]
pub(crate) struct PaymentsBook {
    purchases: Vec<Purchase>,
    events: Vec<ProcessorEvent>,
    refunds: Vec<RefundRecord>,
    disputes: Vec<DisputeRecord>,
    /// `<account>:<Idempotency-Key>` to its request print and session id.
    creations: HashMap<(String, String), (CreationPrint, String)>,
    /// The `(object id, type)` of each processed fulfilment event (SRV-4).
    fulfilment_marks: HashSet<(String, String)>,
    /// Duplicate deliveries answered 2xx without a second effect.
    duplicate_deliveries: u64,
}

impl PaymentsBook {
    pub(crate) fn purchases(&self) -> &[Purchase] {
        &self.purchases
    }

    #[cfg(test)]
    pub(crate) fn purchase_for_session(&self, session_id: &str) -> Option<&Purchase> {
        self.purchases.iter().find(|purchase| purchase.session_id == session_id)
    }

    #[cfg(test)]
    pub(crate) fn disputes(&self) -> &[DisputeRecord] {
        &self.disputes
    }

    #[cfg(test)]
    pub(crate) fn events(&self) -> &[ProcessorEvent] {
        &self.events
    }

    /// The pass purchases of one account, oldest first, for the activity list.
    pub(crate) fn pass_purchases<'a>(&'a self, account_id: &'a str) -> impl Iterator<Item = &'a Purchase> {
        self.purchases
            .iter()
            .filter(move |purchase| purchase.account_id == account_id && purchase.kind == PurchaseKind::TimePass && purchase.state.is_fulfilled())
    }

    fn creation(&self, account_id: &str, key: &str) -> Option<&(CreationPrint, String)> {
        self.creations.get(&(account_id.to_owned(), key.to_owned()))
    }

    fn record_creation(&mut self, account_id: &str, key: &str, print: &CreationPrint, session_id: &str) {
        self.creations.insert((account_id.to_owned(), key.to_owned()), (print.clone(), session_id.to_owned()));
    }

    fn record_purchase(&mut self, purchase: Purchase) {
        self.purchases.push(purchase);
    }

    /// Marks a purchase paid. Paid wins over a late, failed or expired reading (SC-09); a
    /// purchase already fulfilled never regresses.
    fn mark_paid(&mut self, index: usize, now: i64) {
        let purchase = &mut self.purchases[index];
        if matches!(purchase.state, PurchaseState::Pending | PurchaseState::Paid | PurchaseState::Failed | PurchaseState::Expired) {
            purchase.state = PurchaseState::Paid;
            purchase.paid_at.get_or_insert(now);
        }
    }

    fn mark_failed(&mut self, index: usize) {
        if self.purchases[index].state == PurchaseState::Pending {
            self.purchases[index].state = PurchaseState::Failed;
        }
    }

    fn mark_expired(&mut self, index: usize) {
        if self.purchases[index].state == PurchaseState::Pending {
            self.purchases[index].state = PurchaseState::Expired;
        }
    }

    /// Fulfils a paid purchase exactly once. The journal and the wallet entry are posted
    /// before the state moves to fulfilled, so a failed money write leaves the purchase paid
    /// for reconciliation to retry.
    fn fulfil(&mut self, index: usize, ledger: &mut Ledger, models: &mut ModelBook, now: i64) -> Result<(), LedgerError> {
        if self.purchases[index].state != PurchaseState::Paid {
            return Ok(());
        }
        let purchase = self.purchases[index].clone();
        match purchase.kind {
            PurchaseKind::CreditTopUp => fulfil_top_up(&purchase, ledger, now)?,
            PurchaseKind::TimePass => fulfil_pass(&purchase, ledger, models, now)?,
        }
        let purchase = &mut self.purchases[index];
        purchase.state = PurchaseState::Fulfilled;
        purchase.fulfilled_at = Some(now);
        Ok(())
    }

    /// A refund or a dispute proves the payment succeeded: an unfulfilled purchase is
    /// fulfilled before the reversal, so a reversal that arrives before the completion event
    /// still leaves a fulfilled and then reversed purchase with balanced books.
    fn ensure_fulfilled(&mut self, index: usize, ledger: &mut Ledger, models: &mut ModelBook, now: i64) -> Result<(), LedgerError> {
        if self.purchases[index].state.is_fulfilled() {
            return Ok(());
        }
        self.mark_paid(index, now);
        self.fulfil(index, ledger, models, now)
    }

    /// The read path: a session the processor reports paid fulfils its purchase even when the
    /// webhook never arrived (SC-08). Idempotent, like every fulfilment.
    pub(crate) fn fulfil_paid_session(&mut self, session_id: &str, ledger: &mut Ledger, models: &mut ModelBook, now: i64) {
        let Some(index) = self.purchases.iter().position(|purchase| purchase.session_id == session_id) else { return };
        self.mark_paid(index, now);
        // A failed money write leaves the purchase paid; reconciliation retries it and it is
        // never reported as fulfilled without its charge.
        let _ = self.fulfil(index, ledger, models, now);
    }

    /// Every paid session whose purchase has not been fulfilled, for reconciliation. An
    /// expired or failed purchase whose session later reads paid is included: paid wins, and
    /// `mark_paid` revives both states (SC-09).
    pub(crate) fn unfulfilled_paid(&self, processor: &ProcessorBook) -> Vec<String> {
        self.purchases
            .iter()
            .filter(|purchase| !purchase.state.is_fulfilled())
            .filter(|purchase| processor.session(&purchase.session_id).is_some_and(|session| session.payment_status == PaymentStatus::Paid))
            .map(|purchase| purchase.id.clone())
            .collect()
    }

    /// Receives one verified event: dedupe, process, record. The caller answers 2xx whatever
    /// the outcome; an error means the event could not be applied and is worth a retry.
    pub(crate) fn receive(
        &mut self,
        event: &Value,
        raw: &[u8],
        ledger: &mut Ledger,
        models: &mut ModelBook,
        processor: &mut ProcessorBook,
        now: i64,
    ) -> Result<EventOutcome, &'static str> {
        let event_id = event["id"].as_str().filter(|id| !id.is_empty()).ok_or("the event has no id")?;
        if self.events.iter().any(|held| held.event_id == event_id) {
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        let event_type = event["type"].as_str().filter(|kind| !kind.is_empty()).ok_or("the event has no type")?.to_owned();
        let object = event.get("data").and_then(|data| data.get("object")).ok_or("the event has no object")?;
        let object_id = object["id"].as_str().unwrap_or("").to_owned();

        let outcome = match event_type.as_str() {
            "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
                if !self.fulfilment_marks.insert((object_id.clone(), event_type.clone())) {
                    EventOutcome::Duplicate
                } else {
                    self.apply_session_event(&event_type, object, ledger, models, processor, now)?
                }
            }
            "checkout.session.async_payment_failed" | "checkout.session.expired" => {
                self.apply_session_event(&event_type, object, ledger, models, processor, now)?
            }
            "charge.refunded" => self.apply_refund(object, ledger, models, now)?,
            "charge.dispute.created" => self.apply_dispute_created(object, now)?,
            "charge.dispute.funds_withdrawn" => self.apply_dispute_withdrawn(object, ledger, models, now)?,
            "charge.dispute.funds_reinstated" => self.apply_dispute_reinstated(object, ledger, models, now)?,
            _ => EventOutcome::Ignored,
        };
        self.events.push(ProcessorEvent {
            row_id: Uuid::new_v4().to_string(),
            event_id: event_id.to_owned(),
            event_type,
            object_id,
            received_at: now,
            processed_at: Some(now),
            outcome,
            payload_hash: hex(&Sha256::digest(raw)),
        });
        Ok(outcome)
    }

    fn apply_session_event(
        &mut self,
        event_type: &str,
        object: &Value,
        ledger: &mut Ledger,
        models: &mut ModelBook,
        processor: &mut ProcessorBook,
        now: i64,
    ) -> Result<EventOutcome, &'static str> {
        let session_id = object["id"].as_str().filter(|id| !id.is_empty()).ok_or("the session event names no session")?;
        let Some(index) = self.purchases.iter().position(|purchase| purchase.session_id == session_id) else {
            return Ok(EventOutcome::Ignored);
        };
        let status = object["status"].as_str().unwrap_or("");
        let payment_status = object["payment_status"].as_str().unwrap_or("");
        processor.apply_session_claim(session_id, status, payment_status);
        let paid = matches!(payment_status, "paid" | "no_payment_required");
        match event_type {
            "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
                if !paid {
                    return Ok(EventOutcome::Recorded);
                }
                self.mark_paid(index, now);
                self.fulfil(index, ledger, models, now).map_err(|_| "the fulfilment could not be posted")?;
                Ok(EventOutcome::Fulfilled)
            }
            "checkout.session.async_payment_failed" => {
                self.mark_failed(index);
                Ok(EventOutcome::Recorded)
            }
            "checkout.session.expired" => {
                self.mark_expired(index);
                Ok(EventOutcome::Recorded)
            }
            _ => Ok(EventOutcome::Ignored),
        }
    }

    fn purchase_index_for_intent(&self, object: &Value) -> Option<usize> {
        let intent_id = object["payment_intent"].as_str()?;
        self.purchases.iter().position(|purchase| purchase.payment_intent_id == intent_id)
    }

    fn apply_refund(&mut self, object: &Value, ledger: &mut Ledger, models: &mut ModelBook, now: i64) -> Result<EventOutcome, &'static str> {
        let Some(index) = self.purchase_index_for_intent(object) else { return Ok(EventOutcome::Ignored) };
        let refund_id = object["refund_id"].as_str().filter(|id| !id.is_empty()).ok_or("the refund names no refund")?;
        if self.refunds.iter().any(|refund| refund.id == refund_id) {
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        let amount_cents = object["refund_amount"].as_i64().ok_or("the refund has no amount")?;
        if amount_cents <= 0 {
            return Err("the refund has no amount");
        }
        self.ensure_fulfilled(index, ledger, models, now).map_err(|_| "the payment could not be fulfilled before the refund")?;
        let purchase = self.purchases[index].clone();
        if purchase.amount_reversed_cents.saturating_add(amount_cents) > purchase.amount_cents {
            return Err("the refund exceeds the payment");
        }
        let fee_share = share(purchase.fee_cents, amount_cents, purchase.amount_cents);
        let reversed_after = purchase.amount_reversed_cents.saturating_add(amount_cents);
        let full = reversed_after == purchase.amount_cents;
        // Post before recording: a failed money write leaves no refund row that a retry would
        // then treat as a duplicate (the settlement's rule).
        reverse_money(&purchase, amount_cents, fee_share, refund_id, "refund", "refund", EntryKind::Refund, ledger, models, full, now)
            .map_err(|_| "the refund could not be posted")?;
        self.refunds.push(RefundRecord { id: refund_id.to_owned(), purchase_id: purchase.id.clone(), amount_cents, at: now });
        self.purchases[index].amount_reversed_cents = reversed_after;
        let disputed = self.disputes.iter().any(|dispute| dispute.purchase_id == purchase.id && dispute.state == DisputeState::Opened);
        self.purchases[index].state = if disputed {
            PurchaseState::Disputed
        } else if full {
            PurchaseState::Refunded
        } else {
            PurchaseState::PartiallyRefunded
        };
        Ok(EventOutcome::Refunded)
    }

    fn apply_dispute_created(&mut self, object: &Value, now: i64) -> Result<EventOutcome, &'static str> {
        let Some(index) = self.purchase_index_for_intent(object) else { return Ok(EventOutcome::Ignored) };
        let dispute_id = object["id"].as_str().filter(|id| !id.is_empty()).ok_or("the dispute names no dispute")?;
        if self.disputes.iter().any(|dispute| dispute.id == dispute_id) {
            // The record already exists, possibly because its withdrawal arrived first; its
            // creation never moves a dispute backwards.
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        let purchase = self.purchases[index].clone();
        let amount_cents = object["amount"].as_i64().unwrap_or(0);
        if amount_cents <= 0 || purchase.amount_reversed_cents.saturating_add(amount_cents) > purchase.amount_cents {
            return Err("the dispute exceeds the payment");
        }
        if self.disputes.iter().any(|dispute| dispute.purchase_id == purchase.id && !matches!(dispute.state, DisputeState::Won)) {
            return Err("the payment already has an open dispute");
        }
        self.disputes.push(DisputeRecord {
            id: dispute_id.to_owned(),
            purchase_id: purchase.id,
            amount_cents,
            state: DisputeState::Opened,
            withdrawn: false,
            reinstated: false,
            pending_reinstatement: false,
            at: now,
        });
        if self.purchases[index].state.is_fulfilled() {
            self.purchases[index].state = PurchaseState::Disputed;
        }
        Ok(EventOutcome::DisputeOpened)
    }

    /// Records a dispute whose withdrawal or reinstatement arrived before its creation event,
    /// so a reordered pair still applies its money movement; the later creation event reads
    /// as a duplicate.
    fn dispute_from_event(&mut self, object: &Value, index: usize, now: i64) -> Result<usize, &'static str> {
        let dispute_id = object["id"].as_str().filter(|id| !id.is_empty()).ok_or("the dispute names no dispute")?;
        let amount_cents = object["amount"].as_i64().unwrap_or(0);
        let purchase = &self.purchases[index];
        if amount_cents <= 0 || purchase.amount_reversed_cents.saturating_add(amount_cents) > purchase.amount_cents {
            return Err("the dispute exceeds the payment");
        }
        let purchase_id = purchase.id.clone();
        self.disputes.push(DisputeRecord {
            id: dispute_id.to_owned(),
            purchase_id,
            amount_cents,
            state: DisputeState::Opened,
            withdrawn: false,
            reinstated: false,
            pending_reinstatement: false,
            at: now,
        });
        Ok(self.disputes.len() - 1)
    }

    fn dispute_position(&mut self, object: &Value, index: usize, now: i64) -> Result<usize, &'static str> {
        let dispute_id = object["id"].as_str().filter(|id| !id.is_empty()).ok_or("the dispute names no dispute")?;
        match self.disputes.iter().position(|dispute| dispute.id == dispute_id) {
            Some(position) => Ok(position),
            None => self.dispute_from_event(object, index, now),
        }
    }

    fn apply_dispute_withdrawn(
        &mut self,
        object: &Value,
        ledger: &mut Ledger,
        models: &mut ModelBook,
        now: i64,
    ) -> Result<EventOutcome, &'static str> {
        let Some(purchase_index) = self.purchase_index_for_intent(object) else { return Ok(EventOutcome::Ignored) };
        let position = self.dispute_position(object, purchase_index, now)?;
        if self.disputes[position].reinstated || self.disputes[position].state == DisputeState::Won {
            // The dispute was already won and its funds reinstated. A withdrawal that
            // arrives now must not debit them again, and the state never moves backwards.
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        if self.disputes[position].withdrawn {
            // The withdrawal already posted. A held reinstatement whose posting failed is
            // finished on the retry; the state only ever moves forward.
            if self.disputes[position].pending_reinstatement && !self.disputes[position].reinstated {
                let dispute = self.disputes[position].clone();
                self.apply_held_reinstatement(position, &dispute, ledger, models, now)?;
            }
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        let dispute = self.disputes[position].clone();
        let Some(index) = self.purchases.iter().position(|purchase| purchase.id == dispute.purchase_id) else {
            return Err("the dispute names no purchase");
        };
        self.ensure_fulfilled(index, ledger, models, now).map_err(|_| "the payment could not be fulfilled before the dispute")?;
        let purchase = self.purchases[index].clone();
        // Reversals on one payment never exceed the charge: a refund already took its share.
        if purchase.amount_reversed_cents.saturating_add(dispute.amount_cents) > purchase.amount_cents {
            return Err("the dispute exceeds the payment");
        }
        let fee_share = share(purchase.fee_cents, dispute.amount_cents, purchase.amount_cents);
        reverse_money(
            &purchase,
            dispute.amount_cents,
            fee_share,
            &dispute.id,
            "dispute",
            "dispute_withdrawal",
            EntryKind::DisputeWithdrawn,
            ledger,
            models,
            false,
            now,
        )
        .map_err(|_| "the dispute withdrawal could not be posted")?;
        self.purchases[index].amount_reversed_cents = purchase.amount_reversed_cents.saturating_add(dispute.amount_cents);
        self.purchases[index].state = PurchaseState::Disputed;
        self.disputes[position].withdrawn = true;
        self.disputes[position].state = DisputeState::FundsWithdrawn;
        if self.disputes[position].pending_reinstatement {
            // The win arrived before the withdrawal (a reordered pair); apply it with the
            // withdrawal so the net movement is zero and the win stands.
            let dispute = self.disputes[position].clone();
            self.apply_held_reinstatement(position, &dispute, ledger, models, now)?;
        }
        Ok(EventOutcome::DisputeWithdrawn)
    }

    /// Applies a reinstatement that a reordered pair held before its withdrawal: the credit
    /// is posted, the reversal total falls back, and the dispute ends won.
    fn apply_held_reinstatement(
        &mut self,
        position: usize,
        dispute: &DisputeRecord,
        ledger: &mut Ledger,
        models: &mut ModelBook,
        now: i64,
    ) -> Result<(), &'static str> {
        let Some(index) = self.purchases.iter().position(|purchase| purchase.id == dispute.purchase_id) else {
            return Err("the dispute names no purchase");
        };
        let purchase = self.purchases[index].clone();
        let fee_share = share(purchase.fee_cents, dispute.amount_cents, purchase.amount_cents);
        reinstate_money(&purchase, dispute.amount_cents, fee_share, &dispute.id, ledger, models, now)
            .map_err(|_| "the dispute reinstatement could not be posted")?;
        self.purchases[index].amount_reversed_cents = purchase.amount_reversed_cents.saturating_sub(dispute.amount_cents);
        self.purchases[index].state = self.state_after_refunds(&purchase);
        self.disputes[position].reinstated = true;
        self.disputes[position].pending_reinstatement = false;
        self.disputes[position].state = DisputeState::Won;
        Ok(())
    }

    fn apply_dispute_reinstated(
        &mut self,
        object: &Value,
        ledger: &mut Ledger,
        models: &mut ModelBook,
        now: i64,
    ) -> Result<EventOutcome, &'static str> {
        let Some(purchase_index) = self.purchase_index_for_intent(object) else { return Ok(EventOutcome::Ignored) };
        let position = self.dispute_position(object, purchase_index, now)?;
        if self.disputes[position].reinstated || self.disputes[position].state == DisputeState::Won {
            self.duplicate_deliveries = self.duplicate_deliveries.saturating_add(1);
            return Ok(EventOutcome::Duplicate);
        }
        let dispute = self.disputes[position].clone();
        if !dispute.withdrawn {
            // The win arrived before its withdrawal: hold it until the withdrawal applies.
            self.disputes[position].pending_reinstatement = true;
            return Ok(EventOutcome::DisputeReinstated);
        }
        self.apply_held_reinstatement(position, &dispute, ledger, models, now)?;
        Ok(EventOutcome::DisputeReinstated)
    }

    /// The purchase's state after a reinstatement: a refund may also stand on it.
    fn state_after_refunds(&self, purchase: &Purchase) -> PurchaseState {
        let refunded: i64 = self.refunds.iter().filter(|refund| refund.purchase_id == purchase.id).map(|refund| refund.amount_cents).sum();
        if refunded == 0 {
            PurchaseState::Fulfilled
        } else if refunded >= purchase.amount_cents {
            PurchaseState::Refunded
        } else {
            PurchaseState::PartiallyRefunded
        }
    }
}

/// The fee's share of a partial reversal, in cents: floor, so a reversal never returns more
/// fee than the processor kept.
fn share(total_cents: i64, part_cents: i64, whole_cents: i64) -> i64 {
    if whole_cents <= 0 {
        return 0;
    }
    i64::try_from(i128::from(total_cents) * i128::from(part_cents) / i128::from(whole_cents)).unwrap_or(0)
}

fn journal_line(entry_id: &str, account: &str, debit_micro: i64, credit_micro: i64, memo: String) -> JournalLine {
    JournalLine { id: Uuid::new_v4().to_string(), entry_id: entry_id.to_owned(), account: account.to_owned(), debit_micro, credit_micro, memo }
}

/// Posts a reversal of what a payment bought: a top-up is debited, a pass shortened. The
/// journal reverses the liability or deferred revenue and keeps the processor's fee as an
/// expense; the fee pool, when there was one, is released to the same expense.
#[allow(clippy::too_many_arguments)]
fn reverse_money(
    purchase: &Purchase,
    amount_cents: i64,
    fee_cents: i64,
    cause_id: &str,
    source_type: &str,
    journal_kind: &str,
    entry_kind: EntryKind,
    ledger: &mut Ledger,
    models: &mut ModelBook,
    full: bool,
    now: i64,
) -> Result<(), LedgerError> {
    let amount_micro = micro(amount_cents);
    let fee_micro = micro(fee_cents);
    let entry_id = Uuid::new_v4().to_string();
    let mut lines = Vec::new();
    match purchase.kind {
        PurchaseKind::CreditTopUp => {
            if amount_micro > 0 {
                lines.push(journal_line(&entry_id, "wallet_liability", amount_micro, 0, format!("{journal_kind} of {}", purchase.id)));
                lines.push(journal_line(&entry_id, "cash", 0, amount_micro, format!("{journal_kind} of {}", purchase.id)));
            }
            if fee_micro > 0 {
                lines.push(journal_line(&entry_id, "refund_expense", fee_micro, 0, format!("fee retained on {journal_kind} of {}", purchase.id)));
                lines.push(journal_line(
                    &entry_id,
                    "payment_cost_pool",
                    0,
                    fee_micro,
                    format!("fee pool released on {journal_kind} of {}", purchase.id),
                ));
            }
        }
        PurchaseKind::TimePass => {
            if amount_micro > 0 {
                lines.push(journal_line(&entry_id, "deferred_pass_revenue", amount_micro, 0, format!("{journal_kind} of {}", purchase.id)));
                lines.push(journal_line(&entry_id, "cash", 0, amount_micro, format!("{journal_kind} of {}", purchase.id)));
            }
        }
    }
    let journal = JournalEntry {
        id: entry_id,
        at: now,
        kind: journal_kind.to_owned(),
        source_type: source_type.to_owned(),
        source_id: cause_id.to_owned(),
        currency: purchase.currency.clone(),
        description: format!("{journal_kind} of {}", purchase.id),
        correlation_id: purchase.session_id.clone(),
        reversed_by_id: None,
        lines,
    };
    let journal = ledger.post_journal(journal)?;
    match purchase.kind {
        PurchaseKind::CreditTopUp => {
            let wallet = ledger.wallet_for(&purchase.account_id).ok_or_else(|| LedgerError::UnknownWallet(purchase.account_id.clone()))?;
            let wallet_id = wallet.id.clone();
            ledger.post(
                Posting::new(wallet_id, now, -amount_micro, entry_kind, CauseType::Event, cause_id.to_owned())
                    .with_idempotency_key(format!("{journal_kind}:{cause_id}"))
                    .with_journal_entry(journal.id)
                    .with_note(format!("{journal_kind} of {}", purchase.id)),
            )?;
        }
        PurchaseKind::TimePass => {
            models.reverse_pass(&purchase.id, amount_cents, purchase.amount_cents, full, now);
        }
    }
    Ok(())
}

/// Reverses a dispute withdrawal with a new entry, never by editing the old one.
fn reinstate_money(
    purchase: &Purchase,
    amount_cents: i64,
    fee_cents: i64,
    cause_id: &str,
    ledger: &mut Ledger,
    models: &mut ModelBook,
    now: i64,
) -> Result<(), LedgerError> {
    let amount_micro = micro(amount_cents);
    let fee_micro = micro(fee_cents);
    let entry_id = Uuid::new_v4().to_string();
    let mut lines = Vec::new();
    match purchase.kind {
        PurchaseKind::CreditTopUp => {
            if amount_micro > 0 {
                lines.push(journal_line(&entry_id, "cash", amount_micro, 0, format!("dispute reinstated for {}", purchase.id)));
                lines.push(journal_line(&entry_id, "wallet_liability", 0, amount_micro, format!("dispute reinstated for {}", purchase.id)));
            }
            if fee_micro > 0 {
                lines.push(journal_line(&entry_id, "payment_cost_pool", fee_micro, 0, format!("fee pool restored for {}", purchase.id)));
                lines.push(journal_line(&entry_id, "refund_expense", 0, fee_micro, format!("fee expense reversed for {}", purchase.id)));
            }
        }
        PurchaseKind::TimePass => {
            if amount_micro > 0 {
                lines.push(journal_line(&entry_id, "cash", amount_micro, 0, format!("dispute reinstated for {}", purchase.id)));
                lines.push(journal_line(&entry_id, "deferred_pass_revenue", 0, amount_micro, format!("dispute reinstated for {}", purchase.id)));
            }
        }
    }
    let journal = JournalEntry {
        id: entry_id,
        at: now,
        kind: "dispute_reinstatement".to_owned(),
        source_type: "dispute".to_owned(),
        source_id: cause_id.to_owned(),
        currency: purchase.currency.clone(),
        description: format!("dispute reinstated for {}", purchase.id),
        correlation_id: purchase.session_id.clone(),
        reversed_by_id: None,
        lines,
    };
    let journal = ledger.post_journal(journal)?;
    match purchase.kind {
        PurchaseKind::CreditTopUp => {
            let wallet = ledger.wallet_for(&purchase.account_id).ok_or_else(|| LedgerError::UnknownWallet(purchase.account_id.clone()))?;
            let wallet_id = wallet.id.clone();
            ledger.post(
                Posting::new(wallet_id, now, amount_micro, EntryKind::DisputeReinstated, CauseType::Event, cause_id.to_owned())
                    .with_idempotency_key(format!("dispute_reinstatement:{cause_id}"))
                    .with_journal_entry(journal.id)
                    .with_note(format!("dispute reinstated for {}", purchase.id)),
            )?;
        }
        PurchaseKind::TimePass => {
            models.restore_pass(&purchase.id, amount_cents, purchase.amount_cents);
        }
    }
    Ok(())
}

/// A top-up fulfilment: the wallet liability and a balanced journal entry. The design's
/// top-up posting is cash (gross less the fee), the payment cost pool (the fee), and the
/// customer wallet liability (gross).
fn fulfil_top_up(purchase: &Purchase, ledger: &mut Ledger, now: i64) -> Result<(), LedgerError> {
    let amount_micro = micro(purchase.amount_cents);
    let fee_micro = micro(purchase.fee_cents);
    let wallet = ledger.open_wallet(&purchase.account_id, &purchase.currency);
    let entry_id = Uuid::new_v4().to_string();
    let mut lines = Vec::new();
    if amount_micro - fee_micro > 0 {
        lines.push(journal_line(&entry_id, "cash", amount_micro - fee_micro, 0, format!("top-up {}", purchase.id)));
    }
    if fee_micro > 0 {
        lines.push(journal_line(&entry_id, "payment_cost_pool", fee_micro, 0, format!("processor fee on {}", purchase.id)));
    }
    lines.push(journal_line(&entry_id, "wallet_liability", 0, amount_micro, format!("top-up {}", purchase.id)));
    let journal = JournalEntry {
        id: entry_id,
        at: now,
        kind: "top_up".to_owned(),
        source_type: "purchase".to_owned(),
        source_id: purchase.id.clone(),
        currency: purchase.currency.clone(),
        description: format!("top-up {}", purchase.id),
        correlation_id: purchase.session_id.clone(),
        reversed_by_id: None,
        lines,
    };
    let journal = ledger.post_journal(journal)?;
    ledger.post(
        Posting::new(wallet.id, now, amount_micro, EntryKind::TopUp, CauseType::Purchase, purchase.id.clone())
            .with_idempotency_key(format!("top-up:{}", purchase.id))
            .with_journal_entry(journal.id)
            .with_note(format!("top-up {}", purchase.id)),
    )?;
    Ok(())
}

/// A pass fulfilment: the pass period and a balanced journal entry. The design posts cash
/// (gross less the fee), the payment processing fee, and deferred pass revenue.
fn fulfil_pass(purchase: &Purchase, ledger: &mut Ledger, models: &mut ModelBook, now: i64) -> Result<(), LedgerError> {
    let amount_micro = micro(purchase.amount_cents);
    let fee_micro = micro(purchase.fee_cents);
    let entry_id = Uuid::new_v4().to_string();
    let mut lines = Vec::new();
    if amount_micro - fee_micro > 0 {
        lines.push(journal_line(&entry_id, "cash", amount_micro - fee_micro, 0, format!("pass purchase {}", purchase.id)));
    }
    if fee_micro > 0 {
        lines.push(journal_line(&entry_id, "payment_processing_fee", fee_micro, 0, format!("processor fee on {}", purchase.id)));
    }
    lines.push(journal_line(&entry_id, "deferred_pass_revenue", 0, amount_micro, format!("pass purchase {}", purchase.id)));
    let journal = JournalEntry {
        id: entry_id,
        at: now,
        kind: "pass_purchase".to_owned(),
        source_type: "purchase".to_owned(),
        source_id: purchase.id.clone(),
        currency: purchase.currency.clone(),
        description: format!("pass purchase {}", purchase.id),
        correlation_id: purchase.session_id.clone(),
        reversed_by_id: None,
        lines,
    };
    ledger.post_journal(journal)?;
    let months = purchase.plan_months.unwrap_or(1);
    let starts_at = models.chain_end(&purchase.account_id).map_or(now, |end| end.max(now));
    let ends_at = add_months(starts_at, months);
    models.add_pass_purchase(&purchase.account_id, starts_at, ends_at, &purchase.id);
    Ok(())
}

// --- The route handlers -------------------------------------------------------------------

fn unauthorized() -> Response {
    payment_error(StatusCode::UNAUTHORIZED, "unauthorized", "the sign-in was not accepted")
}

fn not_found() -> Response {
    payment_error(StatusCode::NOT_FOUND, "not_found", "the checkout is not available")
}

fn invalid(message: &str) -> Response {
    payment_error(StatusCode::BAD_REQUEST, "invalid_request", message)
}

fn idempotency_conflict() -> Response {
    payment_error(StatusCode::CONFLICT, "idempotency_error", "the key was reused with different parameters")
}

/// The contract's error envelope: `{ "error": { "type", "message" } }`. The payment gateway's
/// envelope names the type; the model gateway's names a code. They are different contracts.
fn payment_error(status: StatusCode, kind: &str, message: &str) -> Response {
    (status, Json(json!({"error": {"type": kind, "message": message}}))).into_response()
}

fn sales_on(state: &SimState, route: Route) -> bool {
    !state.fault_since().iter().any(|(fault, _)| matches!(fault, Fault::RouteSwitch { route: name, sales: false, .. } if name == route.as_str()))
}

fn query_values(query: Option<&str>, key: &str) -> Vec<String> {
    query
        .map(|text| url::form_urlencoded::parse(text.as_bytes()).filter(|(name, _)| name == key).map(|(_, value)| value.into_owned()).collect())
        .unwrap_or_default()
}

fn query_has(query: Option<&str>, key: &str, value: &str) -> bool {
    query_values(query, key).iter().any(|held| held == value)
}

fn field_map(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).map(|(name, value)| (name.into_owned(), value.into_owned())).collect()
}

fn form_value<'a>(fields: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    fields.get(key).map(String::as_str)
}

async fn prices(State(state): State<Arc<SimState>>, headers: HeaderMap, RawQuery(query): RawQuery) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, PRICES_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, PRICES_PATH) {
        return lost_body();
    }
    if authenticate(&state, &headers).is_none() {
        return unauthorized();
    }
    let keys = query_values(query.as_deref(), "lookup_keys[]");
    let settings = &state.config().settings;
    let mut data = Vec::new();
    for plan in &state.config().plans {
        if !keys.is_empty() && !keys.iter().any(|key| key == &plan.lookup_key) {
            continue;
        }
        data.push(json!({
            "id": format!("price_{}", plan.lookup_key),
            "object": "price",
            "lookup_key": plan.lookup_key,
            "unit_amount": plan.price_cents,
            "currency": plan.currency,
            "active": plan.active && sales_on(&state, Route::TimePass),
            "product": format!("prod_{}", plan.lookup_key),
        }));
    }
    if keys.is_empty() || keys.iter().any(|key| key == crate::processor::TOP_UP_LOOKUP_KEY) {
        data.push(json!({
            "id": format!("price_{}", crate::processor::TOP_UP_LOOKUP_KEY),
            "object": "price",
            "lookup_key": crate::processor::TOP_UP_LOOKUP_KEY,
            "unit_amount": Value::Null,
            "currency": settings.currency,
            "active": sales_on(&state, Route::Metered),
            "product": settings.top_up_product,
        }));
    }
    Json(json!({"object": "list", "data": data})).into_response()
}

/// The processor's fee in cents: its percentage of the amount, rounded up, plus its fixed
/// fee, never above the amount itself.
fn processor_fee_cents(amount_cents: i64, settings: &ServerSettings) -> i64 {
    if amount_cents <= 0 {
        return 0;
    }
    let percentage = i64::try_from((i128::from(amount_cents) * i128::from(settings.processor_fee_bp) + 9_999) / 10_000).unwrap_or(i64::MAX);
    percentage.saturating_add(settings.processor_fee_fixed_cents).clamp(0, amount_cents)
}

/// A validated checkout creation.
struct CheckoutRequest {
    session: SessionRequest,
    fee_cents: i64,
    print: CreationPrint,
}

struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: String,
}

fn refuse(message: impl Into<String>) -> Refusal {
    Refusal { status: StatusCode::BAD_REQUEST, kind: "invalid_request", message: message.into() }
}

/// Validates the creation form the app sends. The server's own plan table decides a pass's
/// price and its own limits decide a top-up's; a request that names another account is
/// refused, never re-bound (server design, section 9.1).
fn parse_checkout(fields: &HashMap<String, String>, account: &SimAccount, config: &SimConfig) -> Result<CheckoutRequest, Refusal> {
    if form_value(fields, "mode") != Some("payment") {
        return Err(refuse("the checkout mode is not payment"));
    }
    if let Some(owner) = form_value(fields, "client_reference_id")
        && owner != account.account_id
    {
        return Err(Refusal { status: StatusCode::FORBIDDEN, kind: "unauthorized", message: "the checkout names another account".to_owned() });
    }
    if form_value(fields, "line_items[0][quantity]").unwrap_or("1") != "1" {
        return Err(refuse("a checkout buys one line"));
    }
    let attempt = form_value(fields, "metadata[attempt]").map(str::to_owned).unwrap_or_default();
    let success_url = form_value(fields, "success_url").unwrap_or_default().to_owned();
    let cancel_url = form_value(fields, "cancel_url").unwrap_or_default().to_owned();
    let kind = form_value(fields, "metadata[purchase]").ok_or_else(|| refuse("the checkout names no purchase"))?;
    let settings = &config.settings;
    let (session, fee_cents, plan_key, product) = match kind {
        "time_pass" => {
            let plan_key = form_value(fields, "metadata[plan]").ok_or_else(|| refuse("the checkout names no plan"))?;
            let plan = config.plans.iter().find(|plan| plan.key == plan_key).ok_or_else(|| refuse("the plan is not sold"))?;
            if !plan.active {
                return Err(refuse("the plan is not active"));
            }
            let expected = format!("price_{}", plan.lookup_key);
            if form_value(fields, "line_items[0][price]") != Some(expected.as_str()) {
                return Err(refuse("the checkout price is not the plan's price"));
            }
            let request = SessionRequest {
                account_id: account.account_id.clone(),
                kind: PurchaseKind::TimePass,
                plan_key: Some(plan.key.clone()),
                plan_months: Some(plan.months),
                amount_cents: plan.price_cents,
                currency: plan.currency.clone(),
                attempt: Some(attempt.clone()),
            };
            (request, processor_fee_cents(plan.price_cents, settings), plan.key.clone(), plan.lookup_key.clone())
        }
        "credit_top_up" => {
            let currency = form_value(fields, "line_items[0][price_data][currency]").ok_or_else(|| refuse("the top-up names no currency"))?;
            if !currency.eq_ignore_ascii_case(&settings.currency) {
                return Err(refuse("the top-up currency is not the server's currency"));
            }
            let product = form_value(fields, "line_items[0][price_data][product]").ok_or_else(|| refuse("the top-up names no product"))?;
            if product != settings.top_up_product {
                return Err(refuse("the top-up product is not the server's product"));
            }
            let amount_cents = form_value(fields, "line_items[0][price_data][unit_amount]")
                .and_then(|text| text.parse::<i64>().ok())
                .ok_or_else(|| refuse("the top-up has no amount"))?;
            if amount_cents < settings.top_up_min_cents || amount_cents > settings.top_up_max_cents {
                return Err(refuse("the top-up amount is outside the server's limits"));
            }
            let request = SessionRequest {
                account_id: account.account_id.clone(),
                kind: PurchaseKind::CreditTopUp,
                plan_key: None,
                plan_months: None,
                amount_cents,
                currency: settings.currency.clone(),
                attempt: Some(attempt.clone()),
            };
            (request, processor_fee_cents(amount_cents, settings), String::new(), product.to_owned())
        }
        _ => return Err(refuse("the purchase kind is not sold")),
    };
    let print = CreationPrint {
        kind: kind.to_owned(),
        plan_key,
        amount_cents: session.amount_cents,
        currency: session.currency.clone(),
        product,
        success_url,
        cancel_url,
        attempt,
    };
    Ok(CheckoutRequest { session, fee_cents, print })
}

fn session_json(session: &CheckoutSession, state: &SimState, expand: bool) -> Value {
    let mut value = json!({
        "id": session.id,
        "object": "checkout.session",
        "status": session.status.as_str(),
        "payment_status": session.payment_status.as_str(),
        "client_reference_id": session.account_id,
        "amount_total": session.amount_cents,
        "currency": session.currency,
        "expires_at": session.expires_at,
        "metadata": session.metadata,
    });
    if session.status == SessionStatus::Open {
        value["url"] = json!(state.checkout_url(&session.id));
    }
    let intent_status = state.processor().intent(&session.payment_intent_id).map(|intent| intent.status);
    value["payment_intent"] = if expand {
        json!({
            "id": session.payment_intent_id,
            "object": "payment_intent",
            "status": intent_status.map(IntentStatus::as_str),
        })
    } else {
        json!(session.payment_intent_id)
    };
    value
}

async fn create_session(State(state): State<Arc<SimState>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, CREATE_PATH) {
        return status_response(code, retry_after);
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    let Some(key) = headers.get("idempotency-key").and_then(|value| value.to_str().ok()).map(str::trim) else {
        return invalid("the Idempotency-Key header is missing");
    };
    if key.is_empty() || key.len() > 255 {
        return invalid("the Idempotency-Key header is not a key");
    }
    let fields = field_map(&body);
    let request = match parse_checkout(&fields, &account, state.config()) {
        Ok(request) => request,
        Err(refusal) => return payment_error(refusal.status, refusal.kind, &refusal.message),
    };
    if !sales_on(&state, Route::from(request.session.kind)) {
        return invalid("sales are off for this route");
    }
    let now = state.now_unix();
    let ttl = state.config().settings.checkout_session_ttl_secs;
    let session = {
        let mut payments = state.payments();
        match payments.creation(&account.account_id, key) {
            Some((print, session_id)) => {
                if print != &request.print {
                    return idempotency_conflict();
                }
                let session_id = session_id.clone();
                drop(payments);
                state.processor().session(&session_id).cloned()
            }
            None => {
                let mut processor = state.processor();
                let session = processor.open_session(&request.session, key, now, ttl);
                let purchase = Purchase {
                    id: format!("pu_{}", Uuid::new_v4().simple()),
                    account_id: account.account_id.clone(),
                    buddy_id: account.buddy_id.clone(),
                    kind: request.session.kind,
                    plan_key: request.session.plan_key.clone(),
                    plan_months: request.session.plan_months,
                    amount_cents: request.session.amount_cents,
                    fee_cents: request.fee_cents,
                    currency: request.session.currency.clone(),
                    client_key: key.to_owned(),
                    attempt: request.session.attempt.clone(),
                    session_id: session.id.clone(),
                    payment_intent_id: session.payment_intent_id.clone(),
                    state: PurchaseState::Pending,
                    amount_reversed_cents: 0,
                    created_at: now,
                    paid_at: None,
                    fulfilled_at: None,
                };
                payments.record_purchase(purchase);
                payments.record_creation(&account.account_id, key, &request.print, &session.id);
                Some(session)
            }
        }
    };
    let Some(session) = session else { return not_found() };
    // The creation exists before its answer can be lost; the retry with the same key meets
    // the idempotency record and returns this session (SC-01).
    if consume_lost_response(&state, CREATE_PATH) {
        return lost_body();
    }
    Json(session_json(&session, &state, false)).into_response()
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

async fn read_session(State(state): State<Arc<SimState>>, headers: HeaderMap, Path(id): Path<String>, RawQuery(query): RawQuery) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, SESSION_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, SESSION_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    if !valid_session_id(&id) {
        return invalid("the checkout id is not a checkout id");
    }
    let expand = query_has(query.as_deref(), "expand[]", "payment_intent");
    let now = state.now_unix();
    let session = {
        let mut ledger = state.ledger();
        let mut models = state.models();
        let mut payments = state.payments();
        let processor = state.processor();
        let Some(session) = processor.session(&id).cloned() else { return not_found() };
        if session.account_id != account.account_id {
            return not_found();
        }
        if session.payment_status == PaymentStatus::Paid {
            payments.fulfil_paid_session(&session.id, &mut ledger, &mut models, now);
        }
        session
    };
    let mut value = session_json(&session, &state, expand);
    // SC-15: a scenario can make this one reading name another account's
    // `client_reference_id`; the processor's row keeps the true owner, so the client must
    // refuse the foreign checkout and the sim's invariants stay clean.
    if let Some(owner) = state.take_claimed_session_owner() {
        value["client_reference_id"] = json!(owner);
    }
    Json(value).into_response()
}

async fn checkout_page(State(state): State<Arc<SimState>>, Path(id): Path<String>) -> Response {
    if !valid_session_id(&id) {
        return not_found();
    }
    let Some(session) = state.processor().session(&id).cloned() else { return not_found() };
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Test checkout</title></head>\
         <body><h1>Test checkout</h1>\
         <p>This is the simulator's payment page. The test controls complete the payment; \
         return to the app afterwards.</p>\
         <p>Amount: {} {}, status: {}, payment: {}</p></body></html>",
        session.amount_cents,
        session.currency,
        session.status.as_str(),
        session.payment_status.as_str()
    );
    Html(html).into_response()
}

/// Verifies the processor's signature: the `t` timestamp within the tolerance, and one `v1`
/// HMAC-SHA256 of `"<t>.<raw body>"` matching any configured secret. Other schemes are
/// ignored; the comparison is constant-time. Two secrets are accepted during a rotation.
fn verify_signature(headers: &HeaderMap, body: &[u8], secrets: &[String], now: i64, tolerance_secs: i64) -> Result<(), &'static str> {
    let header = headers.get("stripe-signature").and_then(|value| value.to_str().ok()).ok_or("the signature header is missing")?;
    let mut timestamp: Option<i64> = None;
    let mut signatures: Vec<Vec<u8>> = Vec::new();
    for part in header.split(',') {
        let Some((name, value)) = part.trim().split_once('=') else { continue };
        match name {
            "t" => timestamp = value.parse::<i64>().ok(),
            "v1" => {
                if let Some(bytes) = decode_hex(value) {
                    signatures.push(bytes);
                }
            }
            _ => {}
        }
    }
    let timestamp = timestamp.ok_or("the signature timestamp is missing or not a time")?;
    let skew = now.saturating_sub(timestamp).unsigned_abs();
    if skew > u64::try_from(tolerance_secs.max(0)).unwrap_or(0) {
        return Err("the signature timestamp is outside the tolerance");
    }
    if signatures.is_empty() {
        return Err("the signature carries no v1 value");
    }
    let signed = {
        let mut signed = Vec::with_capacity(body.len() + 24);
        signed.extend_from_slice(timestamp.to_string().as_bytes());
        signed.push(b'.');
        signed.extend_from_slice(body);
        signed
    };
    for secret in secrets {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| "the signature cannot be checked")?;
        mac.update(&signed);
        for signature in &signatures {
            if mac.clone().verify_slice(signature).is_ok() {
                return Ok(());
            }
        }
    }
    Err("the signature does not match a configured secret")
}

async fn webhook(State(state): State<Arc<SimState>>, headers: HeaderMap, body: Bytes) -> Response {
    // SC-07: a receiver outage answers one delivery with 500; the processor's duplicate
    // deliveries (or reconciliation) then complete the fulfilment exactly once.
    if state.take_fail_next_webhook() {
        return payment_error(StatusCode::INTERNAL_SERVER_ERROR, "unavailable", "the webhook receiver is unavailable");
    }
    if let Some((code, retry_after)) = status_fault(&state, WEBHOOK_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, WEBHOOK_PATH) {
        return lost_body();
    }
    let now = state.now_unix();
    let settings = &state.config().settings;
    if let Err(reason) = verify_signature(&headers, &body, &settings.webhook_secrets, now, settings.webhook_tolerance_secs) {
        return invalid(reason);
    }
    let event: Value = match serde_json::from_slice(&body) {
        Ok(event) => event,
        Err(_) => return invalid("the webhook body is not a signed event"),
    };
    let outcome = {
        let mut ledger = state.ledger();
        let mut models = state.models();
        let mut payments = state.payments();
        let mut processor = state.processor();
        payments.receive(&event, &body, &mut ledger, &mut models, &mut processor, now)
    };
    match outcome {
        Ok(outcome) => (StatusCode::OK, Json(json!({"received": true, "outcome": outcome.as_str()}))).into_response(),
        Err(reason) => invalid(reason),
    }
}

// --- Control: the page actions and reconciliation -----------------------------------------

fn refusal_status(error: ActionError) -> StatusCode {
    match error {
        ActionError::UnknownSession | ActionError::UnknownDispute => StatusCode::NOT_FOUND,
        ActionError::NotPaid | ActionError::RefundTooLarge | ActionError::DisputeOpen => StatusCode::BAD_REQUEST,
    }
}

/// Runs one page action: the processor records it, the delivery faults shape the events, and
/// the signed events are delivered over HTTP to the gateway's own webhook endpoint.
pub(crate) async fn run_control(state: &Arc<SimState>, action: ProcessorAction) -> Result<(), StatusCode> {
    let now = state.now_unix();
    let events = { state.processor().apply(action, now).map_err(refusal_status)? };
    let faults = state.webhook_faults();
    let deliveries = { state.processor().queue(events, &faults) };
    deliver(state, deliveries).await;
    Ok(())
}

pub(crate) fn sign_webhooks_with(state: &Arc<SimState>, secret: String) {
    state.processor().sign_webhooks_with(secret);
}

/// Delivers signed events to the gateway's webhook endpoint. A refused, lost or dropped
/// delivery is not retried here: the server's reconciliation repairs a paid session, and the
/// scenarios that need a retry use the duplicate fault. Nothing is awaited under a lock.
async fn deliver(state: &Arc<SimState>, deliveries: Vec<Delivery>) {
    if deliveries.is_empty() {
        return;
    }
    let client = loopback_client();
    let url = state.webhook_url();
    for delivery in deliveries {
        if let Some(delay) = delivery.delay {
            tokio::time::sleep(delay).await;
        }
        for _ in 0..delivery.copies.max(1) {
            let result = client
                .post(url.clone())
                .header(header::CONTENT_TYPE, "application/json")
                .header("stripe-signature", &delivery.signature)
                .body(delivery.body.clone())
                .send()
                .await;
            let _ = result;
        }
    }
}

/// The reconciliation run, triggered through control: flush the deliveries the reorder fault
/// held (the processor's queue), settle the model worker's open usages, and fulfil every paid
/// session the webhooks missed. Every effect is idempotent, so a repeated run changes nothing.
pub(crate) async fn reconcile(state: &Arc<SimState>) {
    let pending = { state.processor().flush_pending() };
    deliver(state, pending).await;
    state.reconcile_open_usage();

    let now = state.now_unix();
    let paid: Vec<String> = {
        let payments = state.payments();
        let processor = state.processor();
        payments.unfulfilled_paid(&processor)
    };
    for purchase_id in paid {
        let mut ledger = state.ledger();
        let mut models = state.models();
        let mut payments = state.payments();
        if let Some(index) = payments.purchases.iter().position(|purchase| purchase.id == purchase_id) {
            payments.mark_paid(index, now);
            let _ = payments.fulfil(index, &mut ledger, &mut models, now);
        }
    }
}

// --- Invariants ---------------------------------------------------------------------------

impl PaymentsBook {
    /// The checks the payment entities make possible. SRV-4 is the core: a purchase is
    /// fulfilled once whatever the event order or duplication. The rest links each money
    /// movement to its record and its journal entry; none of them is a stub.
    pub(crate) fn check_invariants(&self, ledger: &Ledger, models: &ModelBook, processor: &ProcessorBook, now: i64) -> Vec<Violation> {
        let mut violations = Vec::new();
        let _ = now;

        // Every session the processor hosts names one intent, and a paid session's intent
        // succeeded.
        for session in processor.sessions() {
            match processor.intent(&session.payment_intent_id) {
                Some(intent) => {
                    if intent.session_id != session.id {
                        violations.push(Violation::new("SRV-4", format!("intent {} names session {}", intent.id, intent.session_id)));
                    }
                    if session.payment_status == PaymentStatus::Paid && intent.status != IntentStatus::Succeeded {
                        violations
                            .push(Violation::new("SRV-4", format!("session {} is paid but its intent is {}", session.id, intent.status.as_str())));
                    }
                }
                None => {
                    violations.push(Violation::new("SRV-4", format!("session {} names missing intent {}", session.id, session.payment_intent_id)))
                }
            }
        }

        // SRV-4: one purchase per (account, client key) and per session.
        let mut keys: HashSet<(&str, &str)> = HashSet::new();
        let mut sessions: HashSet<&str> = HashSet::new();
        for purchase in &self.purchases {
            if !keys.insert((purchase.account_id.as_str(), purchase.client_key.as_str())) {
                violations
                    .push(Violation::new("SRV-4", format!("account {} has two purchases under key {}", purchase.account_id, purchase.client_key)));
            }
            if !sessions.insert(purchase.session_id.as_str()) {
                violations.push(Violation::new("SRV-4", format!("session {} names more than one purchase", purchase.session_id)));
            }
            if purchase.amount_cents <= 0 {
                violations.push(Violation::new("SRV-4", format!("purchase {} has no amount", purchase.id)));
            }
            match processor.session(&purchase.session_id) {
                Some(session) => {
                    if session.account_id != purchase.account_id {
                        violations.push(Violation::new("SRV-4", format!("purchase {} belongs to another account", purchase.id)));
                    }
                    if session.payment_intent_id != purchase.payment_intent_id {
                        violations.push(Violation::new("SRV-4", format!("purchase {} names another intent", purchase.id)));
                    }
                    if session.amount_cents != purchase.amount_cents || session.currency != purchase.currency {
                        violations.push(Violation::new("SRV-4", format!("purchase {} disagrees with its session", purchase.id)));
                    }
                }
                None => violations.push(Violation::new("SRV-4", format!("purchase {} names missing session {}", purchase.id, purchase.session_id))),
            }

            self.check_fulfilment_once(purchase, ledger, models, &mut violations);
            self.check_reversal_records(purchase, ledger, &mut violations);
        }

        // SRV-4: every processed fulfilment event names its object and type once.
        let mut event_ids: HashSet<&str> = HashSet::new();
        let mut fulfilment_marks: HashSet<(&str, &str)> = HashSet::new();
        for event in &self.events {
            if !event_ids.insert(event.event_id.as_str()) {
                violations.push(Violation::new("SRV-4", format!("event {} was recorded twice", event.event_id)));
            }
            if event.outcome == EventOutcome::Fulfilled {
                if !fulfilment_marks.insert((event.object_id.as_str(), event.event_type.as_str())) {
                    violations.push(Violation::new("SRV-4", format!("{} {} was fulfilled twice", event.event_type, event.object_id)));
                }
                if !self.purchases.iter().any(|purchase| purchase.session_id == event.object_id && purchase.state.is_fulfilled()) {
                    violations.push(Violation::new("SRV-4", format!("fulfilled event {} names no fulfilled purchase", event.event_id)));
                }
            }
            if event.object_id.trim().is_empty() {
                violations.push(Violation::new("SRV-10", format!("event {} names no object", event.event_id)));
            }
        }

        // A refund or a dispute never reverses more than the payment, and the purchase's
        // reversal total is exactly its records net of reinstatements.
        for purchase in &self.purchases {
            if purchase.amount_reversed_cents < 0 || purchase.amount_reversed_cents > purchase.amount_cents {
                violations.push(Violation::new(
                    "SRV-4",
                    format!("purchase {} reversed {} of {}", purchase.id, purchase.amount_reversed_cents, purchase.amount_cents),
                ));
            }
            let refunded: i64 = self.refunds.iter().filter(|refund| refund.purchase_id == purchase.id).map(|refund| refund.amount_cents).sum();
            let withdrawn: i64 = self
                .disputes
                .iter()
                .filter(|dispute| dispute.purchase_id == purchase.id && dispute.withdrawn)
                .map(|dispute| dispute.amount_cents)
                .sum();
            let reinstated: i64 = self
                .disputes
                .iter()
                .filter(|dispute| dispute.purchase_id == purchase.id && dispute.reinstated)
                .map(|dispute| dispute.amount_cents)
                .sum();
            let expected = refunded.saturating_add(withdrawn).saturating_sub(reinstated);
            if purchase.amount_reversed_cents != expected {
                violations.push(Violation::new(
                    "SRV-4",
                    format!("purchase {} reversed {}, its records say {expected}", purchase.id, purchase.amount_reversed_cents),
                ));
            }
            if refunded.saturating_add(withdrawn).saturating_sub(reinstated) > purchase.amount_cents {
                violations.push(Violation::new("SRV-4", format!("purchase {} over-reversed", purchase.id)));
            }
        }
        violations
    }

    fn check_fulfilment_once(&self, purchase: &Purchase, ledger: &Ledger, models: &ModelBook, violations: &mut Vec<Violation>) {
        let top_ups: Vec<&WalletTransaction> = ledger
            .entries()
            .filter(|entry| entry.kind == EntryKind::TopUp && entry.cause_type == CauseType::Purchase && entry.cause_id == purchase.id)
            .collect();
        match purchase.kind {
            PurchaseKind::CreditTopUp => {
                if !purchase.state.is_fulfilled() {
                    if !top_ups.is_empty() {
                        violations.push(Violation::new("SRV-4", format!("unfulfilled purchase {} was credited", purchase.id)));
                    }
                    return;
                }
                if top_ups.len() != 1 {
                    violations
                        .push(Violation::new("SRV-4", format!("purchase {} has {} top-up transactions, expected one", purchase.id, top_ups.len())));
                    return;
                }
                let entry = top_ups[0];
                let expected_micro = micro(purchase.amount_cents);
                if entry.amount_micro != expected_micro {
                    violations.push(Violation::new(
                        "SRV-4",
                        format!("purchase {} was credited {} micro, expected {expected_micro}", purchase.id, entry.amount_micro),
                    ));
                }
                match &entry.journal_entry_id {
                    Some(journal_id) => match ledger.journal_entry(journal_id) {
                        Some(journal) => {
                            if journal.source_type != "purchase" || journal.source_id != purchase.id || journal.kind != "top_up" {
                                violations.push(Violation::new("SRV-11", format!("purchase {} names the wrong journal entry", purchase.id)));
                            }
                            let credit: i64 =
                                journal.lines.iter().filter(|line| line.account == "wallet_liability").map(|line| line.credit_micro).sum();
                            if credit != expected_micro {
                                violations.push(Violation::new(
                                    "SRV-11",
                                    format!("purchase {} journal credits {credit}, expected {expected_micro}", purchase.id),
                                ));
                            }
                        }
                        None => {
                            violations.push(Violation::new("SRV-11", format!("purchase {} names missing journal entry {journal_id}", purchase.id)))
                        }
                    },
                    None => violations.push(Violation::new("SRV-11", format!("purchase {} was credited without a journal entry", purchase.id))),
                }
            }
            PurchaseKind::TimePass => {
                let period = models.pass_period_for_purchase(&purchase.id);
                if !purchase.state.is_fulfilled() {
                    if period.is_some() {
                        violations.push(Violation::new("SRV-4", format!("unfulfilled purchase {} has a pass period", purchase.id)));
                    }
                    return;
                }
                if !top_ups.is_empty() {
                    violations.push(Violation::new("SRV-4", format!("pass purchase {} credited the wallet", purchase.id)));
                }
                match period {
                    Some(period) => {
                        if period.ends_at < period.starts_at {
                            violations.push(Violation::new("SRV-4", format!("pass period of {} ends before it starts", purchase.id)));
                        }
                    }
                    None => violations.push(Violation::new("SRV-4", format!("fulfilled pass purchase {} has no pass period", purchase.id))),
                }
                let journals: Vec<&JournalEntry> = ledger
                    .journal_entries()
                    .iter()
                    .filter(|entry| entry.source_type == "purchase" && entry.source_id == purchase.id && entry.kind == "pass_purchase")
                    .collect();
                if journals.len() != 1 {
                    violations
                        .push(Violation::new("SRV-4", format!("pass purchase {} has {} journal entries, expected one", purchase.id, journals.len())));
                } else {
                    let credit: i64 =
                        journals[0].lines.iter().filter(|line| line.account == "deferred_pass_revenue").map(|line| line.credit_micro).sum();
                    if credit != micro(purchase.amount_cents) {
                        violations.push(Violation::new("SRV-11", format!("pass purchase {} journal credits {credit}", purchase.id)));
                    }
                }
            }
        }
    }

    fn check_reversal_records(&self, purchase: &Purchase, ledger: &Ledger, violations: &mut Vec<Violation>) {
        for refund in self.refunds.iter().filter(|refund| refund.purchase_id == purchase.id) {
            let refunds: Vec<&WalletTransaction> = ledger
                .entries()
                .filter(|entry| entry.kind == EntryKind::Refund && entry.cause_type == CauseType::Event && entry.cause_id == refund.id)
                .collect();
            match purchase.kind {
                PurchaseKind::CreditTopUp => {
                    if refunds.len() != 1 {
                        violations.push(Violation::new("SRV-4", format!("refund {} has {} wallet entries, expected one", refund.id, refunds.len())));
                    } else if refunds[0].amount_micro != -micro(refund.amount_cents) {
                        violations.push(Violation::new("SRV-4", format!("refund {} debited {} micro", refund.id, refunds[0].amount_micro)));
                    }
                }
                PurchaseKind::TimePass => {
                    if !refunds.is_empty() {
                        violations.push(Violation::new("SRV-4", format!("pass refund {} debited the wallet", refund.id)));
                    }
                }
            }
            let journal = ledger.journal_entries().iter().find(|entry| entry.source_type == "refund" && entry.source_id == refund.id);
            if journal.is_none() {
                violations.push(Violation::new("SRV-11", format!("refund {} has no journal entry", refund.id)));
            }
        }
        for dispute in self.disputes.iter().filter(|dispute| dispute.purchase_id == purchase.id) {
            let withdrawal = ledger
                .entries()
                .find(|entry| entry.kind == EntryKind::DisputeWithdrawn && entry.cause_type == CauseType::Event && entry.cause_id == dispute.id);
            let reinstatement = ledger
                .entries()
                .find(|entry| entry.kind == EntryKind::DisputeReinstated && entry.cause_type == CauseType::Event && entry.cause_id == dispute.id);
            if dispute.state == DisputeState::Won && !dispute.withdrawn && withdrawal.is_none() && reinstatement.is_none() {
                // Nothing ever moved: a dispute closed without a withdrawal has no entries.
                continue;
            }
            if dispute.withdrawn && withdrawal.is_none() {
                violations.push(Violation::new("SRV-4", format!("dispute {} withdrew without a wallet entry", dispute.id)));
            }
            if dispute.reinstated && reinstatement.is_none() {
                violations.push(Violation::new("SRV-4", format!("dispute {} reinstated without a wallet entry", dispute.id)));
            }
            if let Some(entry) = withdrawal
                && entry.amount_micro != -micro(dispute.amount_cents)
            {
                violations.push(Violation::new("SRV-4", format!("dispute {} withdrew {} micro", dispute.id, entry.amount_micro)));
            }
            if let Some(entry) = reinstatement
                && entry.amount_micro != micro(dispute.amount_cents)
            {
                violations.push(Violation::new("SRV-4", format!("dispute {} reinstated {} micro", dispute.id, entry.amount_micro)));
            }
            if dispute.state == DisputeState::Won && dispute.withdrawn && reinstatement.is_none() {
                violations.push(Violation::new("SRV-4", format!("winning dispute {} did not reinstate", dispute.id)));
            }
            if let Some(journal) = ledger.journal_entries().iter().find(|entry| entry.source_type == "dispute" && entry.source_id == dispute.id)
                && journal.lines.iter().all(|line| line.debit_micro == 0 && line.credit_micro == 0)
            {
                violations.push(Violation::new("SRV-11", format!("dispute {} journal entry is empty", dispute.id)));
            }
        }
    }
}

impl From<PurchaseKind> for Route {
    fn from(kind: PurchaseKind) -> Route {
        match kind {
            PurchaseKind::TimePass => Route::TimePass,
            PurchaseKind::CreditTopUp => Route::Metered,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::Sim;
    use crate::processor::sign_payload;
    use crate::state::{ServerSettings, SimConfig, SimPlan};

    const TOKEN: &str = "token-account-1";
    const OTHER_TOKEN: &str = "token-account-2";
    const ACCOUNT: &str = "account-1";
    const OTHER_ACCOUNT: &str = "account-2";
    const BUDDY: &str = "buddy-1";

    fn plan(key: &str, months: u32, price_cents: i64) -> SimPlan {
        SimPlan { key: key.to_owned(), months, price_cents, currency: "usd".to_owned(), lookup_key: key.to_owned(), active: true }
    }

    fn config(secrets: &[&str]) -> SimConfig {
        let settings = ServerSettings { webhook_secrets: secrets.iter().map(|secret| (*secret).to_owned()).collect(), ..ServerSettings::default() };
        SimConfig {
            plans: vec![plan("cloud_pass_1m", 1, 500), plan("cloud_pass_3m", 3, 1000), plan("cloud_pass_9m", 9, 2000)],
            catalog: Vec::new(),
            settings,
        }
    }

    async fn start(secrets: &[&str]) -> Sim {
        let sim = Sim::start(config(secrets)).await;
        sim.state().register_token(TOKEN, SimAccount::new(ACCOUNT, BUDDY));
        sim.state().register_token(OTHER_TOKEN, SimAccount::new(OTHER_ACCOUNT, BUDDY));
        sim
    }

    fn form(fields: &[(String, String)]) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            serializer.append_pair(name, value);
        }
        serializer.finish()
    }

    fn field(name: &str, value: impl Into<String>) -> (String, String) {
        (name.to_owned(), value.into())
    }

    fn top_up_fields(account: &str, amount_cents: i64, attempt: &str) -> Vec<(String, String)> {
        vec![
            field("mode", "payment"),
            field("client_reference_id", account),
            field("success_url", "http://127.0.0.1:9/done"),
            field("cancel_url", "http://127.0.0.1:9/cancelled"),
            field("line_items[0][quantity]", "1"),
            field("line_items[0][price_data][currency]", "usd"),
            field("line_items[0][price_data][product]", "prod_credit_top_up"),
            field("line_items[0][price_data][unit_amount]", amount_cents.to_string()),
            field("metadata[purchase]", "credit_top_up"),
            field("metadata[attempt]", attempt),
        ]
    }

    fn pass_fields(account: &str, plan_key: &str, attempt: &str) -> Vec<(String, String)> {
        vec![
            field("mode", "payment"),
            field("client_reference_id", account),
            field("success_url", "http://127.0.0.1:9/done"),
            field("cancel_url", "http://127.0.0.1:9/cancelled"),
            field("line_items[0][quantity]", "1"),
            field("line_items[0][price]", format!("price_{plan_key}")),
            field("metadata[purchase]", "time_pass"),
            field("metadata[plan]", plan_key),
            field("metadata[attempt]", attempt),
        ]
    }

    async fn create(sim: &Sim, token: Option<&str>, key: Option<&str>, fields: &[(String, String)]) -> reqwest::Response {
        let mut request = loopback_client()
            .post(sim.base_url().join("pay/v1/checkout/sessions").expect("a valid creation path"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form(fields));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(key) = key {
            request = request.header("Idempotency-Key", key);
        }
        request.send().await.expect("reach the sim")
    }

    async fn create_top_up(sim: &Sim, amount_cents: i64, key: &str) -> Value {
        let fields = top_up_fields(ACCOUNT, amount_cents, &format!("attempt-{key}"));
        let response = create(sim, Some(TOKEN), Some(key), &fields).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK, "the top-up checkout is created");
        response.json().await.expect("the session is JSON")
    }

    async fn create_pass(sim: &Sim, plan_key: &str, key: &str) -> Value {
        let fields = pass_fields(ACCOUNT, plan_key, &format!("attempt-{key}"));
        let response = create(sim, Some(TOKEN), Some(key), &fields).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK, "the pass checkout is created");
        response.json().await.expect("the session is JSON")
    }

    async fn get_json(sim: &Sim, token: Option<&str>, path: &str) -> (reqwest::StatusCode, Value) {
        let mut request = loopback_client().get(sim.base_url().join(path).expect("a valid sim path"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.expect("reach the sim");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn post_webhook(sim: &Sim, body: &str, signature: &str) -> reqwest::Response {
        loopback_client()
            .post(sim.base_url().join("pay/webhooks").expect("a valid webhook path"))
            .header("stripe-signature", signature)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_owned())
            .send()
            .await
            .expect("reach the sim")
    }

    /// A hand-made completion event for a session, the shape the processor emits.
    fn completed_event(event_id: &str, session: &Value, at: i64) -> String {
        json!({
            "id": event_id,
            "object": "event",
            "type": "checkout.session.completed",
            "created": at,
            "livemode": false,
            "data": {"object": {
                "id": session["id"],
                "object": "checkout.session",
                "status": "complete",
                "payment_status": "paid",
                "client_reference_id": ACCOUNT,
                "amount_total": session["amount_total"],
                "currency": "usd",
                "metadata": session["metadata"],
                "payment_intent": {"id": session["payment_intent"], "object": "payment_intent", "status": "succeeded"},
            }}
        })
        .to_string()
    }

    fn session_id(session: &Value) -> String {
        session["id"].as_str().expect("a session id").to_owned()
    }

    fn balance(sim: &Sim) -> i64 {
        let ledger = sim.state().ledger();
        ledger.wallet_for(ACCOUNT).map(|wallet| ledger.balance(&wallet.id)).unwrap_or(0)
    }

    fn top_up_count(sim: &Sim) -> usize {
        sim.state().ledger().entries().filter(|entry| entry.kind == EntryKind::TopUp).count()
    }

    fn purchase_state(sim: &Sim, session_id: &str) -> PurchaseState {
        sim.state().payments().purchase_for_session(session_id).expect("the purchase exists").state
    }

    #[tokio::test]
    async fn a_bad_signature_or_an_old_timestamp_is_refused() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-bad-signature").await;
        let session_id = session_id(&session);
        let now = sim.state().now_unix();
        let event = completed_event("evt-hand-bad", &session, now);

        let wrong_secret = post_webhook(&sim, &event, &sign_payload("secret-b", now, event.as_bytes())).await;
        assert_eq!(wrong_secret.status(), reqwest::StatusCode::BAD_REQUEST, "a wrong secret is refused");
        let old = post_webhook(&sim, &event, &sign_payload("secret-a", now - 301, event.as_bytes())).await;
        assert_eq!(old.status(), reqwest::StatusCode::BAD_REQUEST, "an old timestamp is refused");
        let other_body = post_webhook(&sim, &event, &sign_payload("secret-a", now, b"{\"id\":\"evt-other\"}")).await;
        assert_eq!(other_body.status(), reqwest::StatusCode::BAD_REQUEST, "a signature over another body is refused");
        assert_eq!(balance(&sim), 0, "a refused webhook credited nothing");
        assert_eq!(purchase_state(&sim, &session_id), PurchaseState::Pending);
        assert!(sim.state().payments().events().is_empty(), "a refused webhook was not recorded");

        let accepted = post_webhook(&sim, &event, &sign_payload("secret-a", now, event.as_bytes())).await;
        assert_eq!(accepted.status(), reqwest::StatusCode::OK, "the correctly signed event is accepted");
        assert_eq!(balance(&sim), 10_000_000, "the accepted event fulfils");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn both_secrets_verify_during_rotation() {
        let sim = start(&["secret-a", "secret-b"]).await;
        sim.control().sign_webhooks_with("secret-a").await.expect("sign with the first secret");
        let first = create_top_up(&sim, 1000, "key-a").await;
        sim.control().pay(&session_id(&first)).await.expect("the first payment");
        assert_eq!(balance(&sim), 10_000_000);

        sim.control().sign_webhooks_with("secret-b").await.expect("rotate the signing secret");
        let second = create_top_up(&sim, 500, "key-b").await;
        sim.control().pay(&session_id(&second)).await.expect("the second payment");
        assert_eq!(balance(&sim), 15_000_000, "an event signed with the rotated secret verifies");

        // An unconfigured secret delivers an event the gateway refuses; the paid session is
        // repaired by reconciliation, so a bad rotation never loses a payment.
        sim.control().sign_webhooks_with("secret-c").await.expect("sign with an unknown secret");
        let third = create_top_up(&sim, 1200, "key-c").await;
        sim.control().pay(&session_id(&third)).await.expect("the third payment");
        assert_eq!(balance(&sim), 15_000_000, "an unknown secret fulfils nothing");
        sim.control().reconcile().await.expect("the reconciliation run");
        assert_eq!(balance(&sim), 27_000_000, "reconciliation fulfils the paid session the refusal missed");

        // A rotation window carries one v1 per active secret in one header; either verifies.
        let rotated = create_top_up(&sim, 500, "key-two-tags").await;
        let rotated_id = session_id(&rotated);
        let now = sim.state().now_unix();
        let event = completed_event("evt-two-tags", &rotated, now);
        let tag_a = sign_payload("secret-a", now, event.as_bytes());
        let tag_b = sign_payload("secret-b", now, event.as_bytes());
        let header =
            format!("t={now},v1={},v1={}", tag_a.split("v1=").nth(1).expect("a first v1 tag"), tag_b.split("v1=").nth(1).expect("a second v1 tag"));
        let response = post_webhook(&sim, &event, &header).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK, "either active secret in one header verifies");
        assert_eq!(purchase_state(&sim, &rotated_id), PurchaseState::Fulfilled);
        assert_eq!(balance(&sim), 32_000_000);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn the_account_report_counts_sessions_and_their_keys() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-report").await;
        // A replay under the same key returns the same session and creates nothing.
        let replay = create_top_up(&sim, 1000, "key-report").await;
        assert_eq!(session_id(&replay), session_id(&session));

        let report = sim.control().account_report(ACCOUNT).await.expect("read the account report");
        assert_eq!(report["data"]["sessions"], 1, "one processor session");
        assert_eq!(report["data"]["purchases"], 1, "one purchase");
        assert_eq!(report["data"]["client_keys"], json!(["key-report"]), "the one key it was created under");
        assert_eq!(report["data"]["session_ids"], json!([session_id(&session)]));

        let second = create_top_up(&sim, 500, "key-other").await;
        let report = sim.control().account_report(ACCOUNT).await.expect("read the account report");
        assert_eq!(report["data"]["sessions"], 2);
        assert_eq!(report["data"]["client_keys"], json!(["key-report", "key-other"]));
        assert_eq!(report["data"]["session_ids"], json!([session_id(&session), session_id(&second)]));
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_claimed_session_owner_is_returned_once() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-claim").await;
        let id = session_id(&session);
        sim.control().claim_next_session_owner("another-person").await.expect("claim the next reading");

        let (status, reading) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}?expand[]=payment_intent")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(reading["client_reference_id"], "another-person", "the reading names another account");
        let (_, again) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}")).await;
        assert_eq!(again["client_reference_id"], ACCOUNT, "the injection is one-shot");
        assert!(sim.check_invariants().is_empty(), "the processor's own row keeps the true owner");
    }

    #[tokio::test]
    async fn a_webhook_delivery_refused_with_500_is_repaired_by_reconciliation() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-refused").await;
        let first_session = session_id(&session);
        sim.control().fail_next_webhook_delivery().await.expect("arm the receiver outage");

        sim.control().pay(&first_session).await.expect("the payment");
        assert_eq!(balance(&sim), 0, "a delivery answered 500 credits nothing");
        assert_eq!(purchase_state(&sim, &first_session), PurchaseState::Pending, "the paid session is still unfulfilled");
        assert!(sim.state().payments().events().is_empty(), "the refused delivery was not recorded");

        sim.control().reconcile().await.expect("the reconciliation run");
        assert_eq!(balance(&sim), 10_000_000, "reconciliation fulfils the paid session the refusal missed");
        assert_eq!(top_up_count(&sim), 1, "one fulfilment");
        assert_eq!(purchase_state(&sim, &first_session), PurchaseState::Fulfilled);
        assert!(sim.check_invariants().is_empty());

        // The refusal is one-shot: the next payment's delivery is accepted directly.
        let next = create_top_up(&sim, 500, "key-accepted").await;
        sim.control().pay(&session_id(&next)).await.expect("the next payment");
        assert_eq!(balance(&sim), 15_000_000);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn fulfilment_happens_once_whatever_the_order() {
        let sim = start(&["secret-a"]).await;

        // Duplicates: every event is delivered three times, and a distinct event object for
        // the same session and type follows.
        sim.control().set_fault(Fault::DuplicateWebhooks(3)).await.expect("duplicate the webhooks");
        let duplicate = create_top_up(&sim, 1000, "key-dup").await;
        let duplicate_id = session_id(&duplicate);
        sim.control().pay(&duplicate_id).await.expect("the duplicated payment");
        assert_eq!(balance(&sim), 10_000_000, "three deliveries credit once");
        assert_eq!(top_up_count(&sim), 1);
        assert_eq!(purchase_state(&sim, &duplicate_id), PurchaseState::Fulfilled);
        sim.control().clear_faults().await.expect("clear the faults");
        let now = sim.state().now_unix();
        let distinct = completed_event("evt-distinct-object", &duplicate, now);
        let response = post_webhook(&sim, &distinct, &sign_payload("secret-a", now, distinct.as_bytes())).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(top_up_count(&sim), 1, "a distinct event for the same object and type changes nothing");

        // Reordered: the completion (unpaid) arrives after the delayed payment's success.
        sim.control().set_fault(Fault::ReorderWebhooks).await.expect("reorder the webhooks");
        let reordered = create_top_up(&sim, 500, "key-order").await;
        let reordered_id = session_id(&reordered);
        sim.control().pay_async(&reordered_id).await.expect("the delayed checkout completes");
        assert_eq!(top_up_count(&sim), 1, "an unpaid completion fulfils nothing");
        sim.control().async_succeed(&reordered_id).await.expect("the delayed payment succeeds and flushes the pair");
        assert_eq!(balance(&sim), 15_000_000, "the delayed payment is fulfilled once");
        assert_eq!(top_up_count(&sim), 2);
        sim.control().clear_faults().await.expect("clear the faults");

        // Paid after expired: the settled payment still wins and fulfils once (SC-09).
        let late = create_top_up(&sim, 1000, "key-late").await;
        let late_id = session_id(&late);
        sim.control().expire(&late_id).await.expect("the checkout lapses");
        assert_eq!(purchase_state(&sim, &late_id), PurchaseState::Expired);
        sim.control().pay(&late_id).await.expect("the payment arrives late");
        assert_eq!(balance(&sim), 25_000_000, "a paid event after expiry still fulfils");
        assert_eq!(top_up_count(&sim), 3);
        assert_eq!(purchase_state(&sim, &late_id), PurchaseState::Fulfilled);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_checkout_is_created_once_and_read_only_by_its_owner() {
        let sim = start(&["secret-a"]).await;
        let fields = top_up_fields(ACCOUNT, 1000, "attempt-one");
        let first = create(&sim, Some(TOKEN), Some("key-one"), &fields).await;
        assert_eq!(first.status(), reqwest::StatusCode::OK);
        let first: Value = first.json().await.expect("the session");
        let replay = create(&sim, Some(TOKEN), Some("key-one"), &fields).await;
        let replay: Value = replay.json().await.expect("the replayed session");
        assert_eq!(replay["id"], first["id"], "the same key returns the same session");

        let changed = top_up_fields(ACCOUNT, 2000, "attempt-one");
        let conflict = create(&sim, Some(TOKEN), Some("key-one"), &changed).await;
        assert_eq!(conflict.status(), reqwest::StatusCode::CONFLICT);
        let body: Value = conflict.json().await.expect("the conflict envelope");
        assert_eq!(body["error"]["type"], "idempotency_error");

        let id = session_id(&first);
        let (status, expanded) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}?expand%5B%5D=payment_intent")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(expanded["payment_intent"]["status"], "requires_payment_method", "the expansion is forwarded");
        let (status, bare) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(bare["payment_intent"].as_str(), first["payment_intent"].as_str(), "without the expansion the bare id is returned");
        let (status, _) = get_json(&sim, Some(OTHER_TOKEN), &format!("pay/v1/checkout/sessions/{id}")).await;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "only the owner may read a session");

        let page = loopback_client()
            .get(sim.base_url().join(&format!("pay/checkout/{id}")).expect("a valid page path"))
            .send()
            .await
            .expect("reach the page");
        assert_eq!(page.status(), reqwest::StatusCode::OK);
        assert!(page.text().await.expect("the page").contains("Test checkout"));

        // The key is namespaced by account: the same key from another account is another
        // checkout, and a request that names another account is refused.
        let other_fields = top_up_fields(OTHER_ACCOUNT, 500, "attempt-other");
        let other = create(&sim, Some(OTHER_TOKEN), Some("key-one"), &other_fields).await;
        assert_eq!(other.status(), reqwest::StatusCode::OK);
        let other: Value = other.json().await.expect("the other account's session");
        assert_ne!(other["id"], first["id"], "one account's key never matches another's");
        let foreign_fields = top_up_fields(OTHER_ACCOUNT, 500, "attempt-foreign");
        let foreign = create(&sim, Some(TOKEN), Some("key-foreign"), &foreign_fields).await;
        assert_eq!(foreign.status(), reqwest::StatusCode::FORBIDDEN, "a checkout cannot name another account");
        assert_eq!(sim.state().payments().purchases().len(), 2, "two purchases, one per account");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_paid_top_up_credits_the_wallet_and_journals_the_fee() {
        let sim = start(&["secret-a"]).await;
        let (status, prices) = get_json(&sim, Some(TOKEN), "pay/v1/prices?lookup_keys%5B%5D=cloud_pass_1m&lookup_keys%5B%5D=credit_top_up").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let listed = prices["data"].as_array().expect("a price list");
        assert_eq!(listed.len(), 2, "only the requested keys are listed");
        assert!(listed.iter().any(|price| price["lookup_key"] == "cloud_pass_1m" && price["unit_amount"] == 500 && price["active"] == true));
        assert!(
            listed
                .iter()
                .any(|price| price["lookup_key"] == "credit_top_up" && price["unit_amount"].is_null() && price["product"] == "prod_credit_top_up")
        );

        let session = create_top_up(&sim, 1000, "key-credit").await;
        sim.control().pay(&session_id(&session)).await.expect("the payment");
        assert_eq!(balance(&sim), 10_000_000);
        {
            let ledger = sim.state().ledger();
            let journals: Vec<&JournalEntry> = ledger.journal_entries().iter().filter(|entry| entry.kind == "top_up").collect();
            assert_eq!(journals.len(), 1, "one journal entry per top-up");
            let debit: i64 = journals[0].lines.iter().map(|line| line.debit_micro).sum();
            let credit: i64 = journals[0].lines.iter().map(|line| line.credit_micro).sum();
            assert_eq!(debit, credit, "SRV-11: the entry balances");
            assert_eq!(debit, 10_000_000);
            assert!(journals[0].lines.iter().any(|line| line.account == "cash" && line.debit_micro == 9_400_000), "gross less the 60-cent fee");
            assert!(
                journals[0].lines.iter().any(|line| line.account == "payment_cost_pool" && line.debit_micro == 600_000),
                "the fee is capitalized"
            );
            assert!(journals[0].lines.iter().any(|line| line.account == "wallet_liability" && line.credit_micro == 10_000_000));
        }
        let (status, credits) = get_json(&sim, Some(TOKEN), "models/v1/credits").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(credits["data"]["total_credits"], 10.0);
        let (status, activity) = get_json(&sim, Some(TOKEN), "models/v1/activity").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let rows = activity["data"].as_array().expect("activity rows");
        assert!(rows.iter().any(|row| row["kind"] == "top_up" && row["amount_micro_usd"] == 10_000_000));
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_paid_pass_extends_from_the_later_end_and_is_journalled_once() {
        let sim = start(&["secret-a"]).await;
        let before = sim.state().now_unix();
        let first = create_pass(&sim, "cloud_pass_1m", "key-pass-1").await;
        sim.control().pay(&session_id(&first)).await.expect("the pass payment");
        let (status, pass) = get_json(&sim, Some(TOKEN), "models/v1/access/time-pass").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(pass["data"]["active"], true);
        let first_end = pass["data"]["expires_at"].as_i64().expect("the pass has an end");
        let expected = add_months(before, 1);
        assert!((first_end - expected).abs() <= 5, "one calendar month from now: {first_end} vs {expected}");
        {
            let ledger = sim.state().ledger();
            let journals: Vec<&JournalEntry> = ledger.journal_entries().iter().filter(|entry| entry.kind == "pass_purchase").collect();
            assert_eq!(journals.len(), 1, "one journal entry per pass purchase");
            let debit: i64 = journals[0].lines.iter().map(|line| line.debit_micro).sum();
            let credit: i64 = journals[0].lines.iter().map(|line| line.credit_micro).sum();
            assert_eq!(debit, credit);
            assert_eq!(debit, 5_000_000);
            assert!(journals[0].lines.iter().any(|line| line.account == "deferred_pass_revenue" && line.credit_micro == 5_000_000));
        }
        let (_, activity) = get_json(&sim, Some(TOKEN), "models/v1/activity").await;
        let rows = activity["data"].as_array().expect("activity rows");
        assert!(
            rows.iter().any(|row| row["kind"] == "pass_purchase" && row["amount_micro_usd"] == -5_000_000 && row["route"] == "time_pass"),
            "the pass purchase is an activity row"
        );

        let second = create_pass(&sim, "cloud_pass_3m", "key-pass-2").await;
        sim.control().pay(&session_id(&second)).await.expect("the second pass payment");
        let (_, pass) = get_json(&sim, Some(TOKEN), "models/v1/access/time-pass").await;
        let second_end = pass["data"]["expires_at"].as_i64().expect("the pass has an end");
        assert_eq!(second_end, add_months(first_end, 3), "the second pass extends from the first's end");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_refund_debits_what_the_payment_bought() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-refund").await;
        let id = session_id(&session);
        sim.control().pay(&id).await.expect("the payment");
        assert_eq!(balance(&sim), 10_000_000);
        sim.control().refund(&id, 400).await.expect("the first partial refund");
        assert_eq!(balance(&sim), 6_000_000, "the refunded share is debited");
        assert_eq!(purchase_state(&sim, &id), PurchaseState::PartiallyRefunded);
        sim.control().refund(&id, 600).await.expect("the rest is refunded");
        assert_eq!(balance(&sim), 0);
        assert_eq!(purchase_state(&sim, &id), PurchaseState::Refunded);
        assert!(sim.control().refund(&id, 1).await.is_err(), "a refund above the charge is refused");
        {
            let ledger = sim.state().ledger();
            let refunds: Vec<&WalletTransaction> = ledger.entries().filter(|entry| entry.kind == EntryKind::Refund).collect();
            assert_eq!(refunds.len(), 2, "each partial refund is its own entry");
            let journals: Vec<&JournalEntry> = ledger.journal_entries().iter().filter(|entry| entry.kind == "refund").collect();
            assert_eq!(journals.len(), 2);
            for entry in journals {
                let debit: i64 = entry.lines.iter().map(|line| line.debit_micro).sum();
                let credit: i64 = entry.lines.iter().map(|line| line.credit_micro).sum();
                assert_eq!(debit, credit, "a refund entry balances");
            }
        }

        // A pass refund shortens the pass by the refunded share.
        let pass = create_pass(&sim, "cloud_pass_1m", "key-refund-pass").await;
        let pass_id = session_id(&pass);
        sim.control().pay(&pass_id).await.expect("the pass payment");
        let (_, view) = get_json(&sim, Some(TOKEN), "models/v1/access/time-pass").await;
        let full_end = view["data"]["expires_at"].as_i64().expect("the pass end");
        let now = sim.state().now_unix();
        sim.control().refund(&pass_id, 250).await.expect("half the pass price");
        let (_, view) = get_json(&sim, Some(TOKEN), "models/v1/access/time-pass").await;
        let shortened = view["data"]["expires_at"].as_i64().expect("the pass end");
        let expected = full_end - (full_end - now) / 2;
        assert!((shortened - expected).abs() <= 2, "half the purchased time was removed: {shortened} vs {expected}");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_dispute_withdrawal_reverses_and_a_win_reinstates() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-dispute").await;
        let id = session_id(&session);
        sim.control().pay(&id).await.expect("the payment");
        assert_eq!(balance(&sim), 10_000_000);
        sim.control().dispute(&id).await.expect("the dispute opens");
        assert_eq!(balance(&sim), 10_000_000, "opening a dispute changes nothing");
        assert_eq!(sim.state().payments().disputes()[0].state, DisputeState::Opened);
        sim.control().dispute_lost(&id).await.expect("the dispute is lost");
        assert_eq!(balance(&sim), 0, "the withdrawn funds leave the wallet");
        assert_eq!(purchase_state(&sim, &id), PurchaseState::Disputed);
        sim.control().dispute_won(&id).await.expect("the dispute is won");
        assert_eq!(balance(&sim), 10_000_000, "a win reinstates what the withdrawal reversed");
        assert_eq!(purchase_state(&sim, &id), PurchaseState::Fulfilled);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_dropped_or_late_webhook_is_repaired_by_reconciliation() {
        let sim = start(&["secret-a"]).await;
        sim.control().set_fault(Fault::DropWebhooks).await.expect("drop the webhooks");
        let dropped = create_top_up(&sim, 1000, "key-dropped").await;
        let dropped_id = session_id(&dropped);
        sim.control().pay(&dropped_id).await.expect("the payment");
        assert_eq!(balance(&sim), 0, "a dropped webhook delivered nothing");
        assert_eq!(purchase_state(&sim, &dropped_id), PurchaseState::Pending);
        sim.control().reconcile().await.expect("the reconciliation run repairs the payment");
        assert_eq!(balance(&sim), 10_000_000);
        assert_eq!(purchase_state(&sim, &dropped_id), PurchaseState::Fulfilled);
        sim.control().clear_faults().await.expect("clear the faults");

        sim.control().set_fault(Fault::DelayWebhooks(Duration::from_millis(150))).await.expect("delay the webhooks");
        let delayed = create_top_up(&sim, 500, "key-delayed").await;
        let delayed_id = session_id(&delayed);
        let control = sim.control();
        let action_id = delayed_id.clone();
        let action = tokio::spawn(async move { control.pay(&action_id).await });
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(balance(&sim), 10_000_000, "the delayed webhook has not arrived yet");
        action.await.expect("the action task").expect("the payment action succeeds");
        assert_eq!(balance(&sim), 15_000_000, "the delayed webhook arrives after the delay");
        sim.control().clear_faults().await.expect("clear the faults");

        sim.control().set_fault(Fault::LoseNextResponse { path: "pay/webhooks".to_owned() }).await.expect("lose the webhook answer");
        let lost = create_top_up(&sim, 500, "key-lost").await;
        sim.control().pay(&session_id(&lost)).await.expect("the payment whose answer is lost");
        assert_eq!(balance(&sim), 15_000_000);
        sim.control().reconcile().await.expect("the reconciliation run");
        assert_eq!(balance(&sim), 20_000_000, "the lost delivery is repaired");
        sim.control().clear_faults().await.expect("clear the faults");

        // A late payment after an expiry, whose completion the webhook endpoint refused, is
        // repaired by reconciliation: an expired purchase never hides a paid session.
        let late = create_top_up(&sim, 1000, "key-expired-late").await;
        let late_id = session_id(&late);
        sim.control().expire(&late_id).await.expect("the checkout lapses");
        assert_eq!(purchase_state(&sim, &late_id), PurchaseState::Expired);
        sim.control()
            .set_fault(Fault::Status { path: "pay/webhooks".to_owned(), code: 500, retry_after: None })
            .await
            .expect("fail the webhook endpoint");
        sim.control().pay(&late_id).await.expect("the payment arrives late; its delivery is refused");
        assert_eq!(balance(&sim), 20_000_000, "the refused delivery fulfilled nothing");
        sim.control().clear_faults().await.expect("clear the faults");
        sim.control().reconcile().await.expect("the reconciliation run repairs the late payment");
        assert_eq!(balance(&sim), 30_000_000);
        assert_eq!(purchase_state(&sim, &late_id), PurchaseState::Fulfilled);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_declined_card_changes_nothing_and_a_later_payment_fulfils_once() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-decline").await;
        let id = session_id(&session);
        sim.control().decline(&id).await.expect("the first card is declined");
        assert_eq!(balance(&sim), 0, "a decline moves no money");
        assert_eq!(top_up_count(&sim), 0);
        let (status, read) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}?expand%5B%5D=payment_intent")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(read["status"], "open", "the checkout stays open for another card");
        assert_eq!(read["payment_status"], "unpaid");
        assert_eq!(read["payment_intent"]["status"], "requires_payment_method", "the page reports the failed attempt");

        sim.control().pay(&id).await.expect("the person pays on the same page");
        assert_eq!(balance(&sim), 10_000_000, "the later payment fulfils once (SC-03)");
        assert_eq!(top_up_count(&sim), 1);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn the_sales_switches_deactivate_their_own_prices() {
        let sim = start(&["secret-a"]).await;
        sim.control()
            .set_fault(Fault::RouteSwitch { route: "time_pass".to_owned(), sales: false, service: true })
            .await
            .expect("switch the pass sales off");
        let (_, prices) = get_json(&sim, Some(TOKEN), "pay/v1/prices?lookup_keys%5B%5D=cloud_pass_1m&lookup_keys%5B%5D=credit_top_up").await;
        let listed = prices["data"].as_array().expect("a price list");
        assert!(listed.iter().any(|price| price["lookup_key"] == "cloud_pass_1m" && price["active"] == false), "the pass price is inactive");
        assert!(listed.iter().any(|price| price["lookup_key"] == "credit_top_up" && price["active"] == true), "the other route is untouched");
        let fields = pass_fields(ACCOUNT, "cloud_pass_1m", "attempt-off");
        let refused = create(&sim, Some(TOKEN), Some("key-off"), &fields).await;
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST, "a checkout that bypasses the catalogue is refused");
        sim.control().clear_faults().await.expect("clear the faults");

        sim.control()
            .set_fault(Fault::RouteSwitch { route: "metered".to_owned(), sales: false, service: true })
            .await
            .expect("switch the credit sales off");
        let (_, prices) = get_json(&sim, Some(TOKEN), "pay/v1/prices?lookup_keys%5B%5D=credit_top_up").await;
        let listed = prices["data"].as_array().expect("a price list");
        assert!(listed.iter().any(|price| price["lookup_key"] == "credit_top_up" && price["active"] == false));
        let fields = top_up_fields(ACCOUNT, 1000, "attempt-off");
        let refused = create(&sim, Some(TOKEN), Some("key-off-credit"), &fields).await;
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
        assert!(sim.state().payments().purchases().is_empty(), "a refused checkout creates no purchase");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_failed_delayed_payment_records_the_failure_without_access() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-async-fail").await;
        let id = session_id(&session);
        sim.control().pay_async(&id).await.expect("the delayed checkout completes");
        assert_eq!(balance(&sim), 0, "a completing checkout has not settled");
        sim.control().async_fail(&id).await.expect("the delayed payment fails");
        assert_eq!(balance(&sim), 0, "a failed delayed payment credits nothing");
        assert_eq!(purchase_state(&sim, &id), PurchaseState::Failed);
        let (status, read) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{id}?expand%5B%5D=payment_intent")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(read["status"], "complete");
        assert_eq!(read["payment_status"], "unpaid", "complete and unpaid is the delayed-payment shape");
        assert_eq!(read["payment_intent"]["status"], "requires_payment_method", "the app reads the failure from the payment (SC-06)");

        // A late asynchronous failure cannot undo a settled payment: paid stays final and
        // the intent stays succeeded.
        let settled = create_top_up(&sim, 500, "key-paid-fail").await;
        let settled_id = session_id(&settled);
        sim.control().pay(&settled_id).await.expect("the payment settles");
        sim.control().async_fail(&settled_id).await.expect("a late failure is accepted but changes nothing");
        assert_eq!(balance(&sim), 5_000_000, "the late failure moved no money");
        let (_, read) = get_json(&sim, Some(TOKEN), &format!("pay/v1/checkout/sessions/{settled_id}?expand%5B%5D=payment_intent")).await;
        assert_eq!(read["payment_status"], "paid");
        assert_eq!(read["payment_intent"]["status"], "succeeded");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_reordered_dispute_pair_still_reinstates_the_funds() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-reorder-dispute").await;
        let id = session_id(&session);
        sim.control().pay(&id).await.expect("the payment");
        sim.control().dispute(&id).await.expect("the dispute opens in order");
        assert_eq!(balance(&sim), 10_000_000);

        // A win from `opened` emits the withdrawal and the reinstatement together; the
        // reorder fault delivers the reinstatement first.
        sim.control().set_fault(Fault::ReorderWebhooks).await.expect("reorder the webhooks");
        sim.control().dispute_won(&id).await.expect("the dispute is won");
        assert_eq!(balance(&sim), 10_000_000, "the withdrawal and the reinstatement net to zero");
        {
            let payments = sim.state().payments();
            let dispute = &payments.disputes()[0];
            assert!(dispute.withdrawn, "the withdrawal applied");
            assert!(dispute.reinstated, "the held reinstatement applied with it");
            assert_eq!(dispute.state, DisputeState::Won);
            assert!(!dispute.pending_reinstatement);
            assert_eq!(payments.purchase_for_session(&id).expect("the purchase").state, PurchaseState::Fulfilled);
        }
        sim.control().clear_faults().await.expect("clear the faults");
        sim.control().reconcile().await.expect("flush any held delivery");
        assert_eq!(balance(&sim), 10_000_000);
        assert!(sim.check_invariants().is_empty());

        // The same fault on a creation + loss pair delivers the withdrawal before the
        // creation; the dispute is recorded from the withdrawal and still reverses.
        let lost = create_top_up(&sim, 500, "key-reorder-loss").await;
        let lost_id = session_id(&lost);
        sim.control().pay(&lost_id).await.expect("the second payment");
        sim.control().set_fault(Fault::ReorderWebhooks).await.expect("reorder the webhooks");
        sim.control().dispute(&lost_id).await.expect("the dispute opens");
        sim.control().dispute_lost(&lost_id).await.expect("the dispute is lost");
        assert_eq!(balance(&sim), 10_000_000, "the reordered withdrawal debited the charge");
        assert_eq!(sim.state().payments().disputes().len(), 2, "the withdrawal named the dispute before its creation");
        sim.control().clear_faults().await.expect("clear the faults");
        sim.control().reconcile().await.expect("flush any held delivery");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_refund_and_a_dispute_never_reverse_more_than_the_charge() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-cap").await;
        let id = session_id(&session);
        sim.control().pay(&id).await.expect("the payment");
        sim.control().refund(&id, 400).await.expect("the partial refund");
        assert_eq!(balance(&sim), 6_000_000);
        sim.control().dispute(&id).await.expect("the dispute opens on the rest");
        assert!(sim.control().refund(&id, 100).await.is_err(), "a refund while the dispute owns the funds is refused");
        sim.control().dispute_lost(&id).await.expect("the dispute is lost");
        assert_eq!(balance(&sim), 0, "the refund and the withdrawal together take exactly the charge");
        assert!(sim.control().refund(&id, 1).await.is_err(), "a lost dispute's funds are not refundable");
        {
            let payments = sim.state().payments();
            let purchase = payments.purchase_for_session(&id).expect("the purchase");
            assert_eq!(purchase.amount_reversed_cents, 1000);
            assert_eq!(purchase.state, PurchaseState::Disputed);
        }
        assert!(sim.check_invariants().is_empty(), "the reversal totals stay within the charge");

        // The other order: a refund while a dispute is open is refused before any money
        // moves. After a win, a refund may take its share and the reinstatement is not
        // misreported as an over-reversal.
        let second = create_top_up(&sim, 1000, "key-cap-2").await;
        let second_id = session_id(&second);
        sim.control().pay(&second_id).await.expect("the second payment");
        sim.control().dispute(&second_id).await.expect("the dispute opens");
        assert!(sim.control().refund(&second_id, 400).await.is_err(), "a refund while a dispute is open is refused");
        assert_eq!(balance(&sim), 10_000_000, "the refusal moved no money");
        sim.control().dispute_won(&second_id).await.expect("the dispute is won");
        sim.control().refund(&second_id, 400).await.expect("a refund after the win is allowed");
        assert_eq!(balance(&sim), 6_000_000);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn an_extreme_clock_offset_never_panics_the_timestamp_check() {
        let sim = start(&["secret-a"]).await;
        let session = create_top_up(&sim, 1000, "key-clock").await;
        sim.control().set_fault(Fault::ClockOffset(i64::MIN / 2)).await.expect("wind the clock back");
        let body = completed_event("evt-clock", &session, i64::MAX);
        let header = sign_payload("secret-a", i64::MAX, body.as_bytes());
        let response = post_webhook(&sim, &body, &header).await;
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST, "the extreme skew is refused, not a panic");
        assert_eq!(balance(&sim), 0);
        assert!(sim.check_invariants().is_empty());
    }
}
