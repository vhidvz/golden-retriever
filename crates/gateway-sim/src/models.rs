//! The model gateway's routes, its metering book and the invariant checks they enable.
//!
//! The routes implement server-design.md -> *One AI request*, steps 1 to 12, over the wire
//! contract in `docs/golden-retriever/contracts/model-gateway.md`: authenticate, resolve the
//! catalogue model, check the region, the limits and the output cap, estimate the maximum
//! upstream cost, price it, reserve, forward to the simulated upstream, and settle from the
//! generation record. A client disconnect, a cut stream and a mid-stream error leave the
//! usage open, marked, and settled by the reconciliation worker.
//!
//! All money is integer micro-dollars. The base protocol's decimal USD values are computed
//! only when a wire field needs one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::ledger::{CauseType, EntryKind, JournalEntry, JournalLine, Ledger, LedgerError, Posting, Violation, WalletTransaction};
use crate::payments::PaymentsBook;
use crate::state::{Fault, Route, ServerSettings, SimAccount, SimModel, SimState};
use crate::upstream::{self, ChatFaults, GenerationRecord, UpstreamRequest};

pub(crate) const MODELS_PATH: &str = "/models/v1/models";
pub(crate) const CHAT_PATH: &str = "/models/v1/chat/completions";
pub(crate) const CREDITS_PATH: &str = "/models/v1/credits";
pub(crate) const TIME_PASS_PATH: &str = "/models/v1/access/time-pass";
pub(crate) const GENERATION_PATH: &str = "/models/v1/generation";
pub(crate) const ACTIVITY_PATH: &str = "/models/v1/activity";

/// The route's sub-router, nested at `/models/v1`.
pub(crate) fn router() -> Router<Arc<SimState>> {
    Router::new()
        .route("/models", get(list_models))
        .route("/chat/completions", post(chat_completions))
        .route("/credits", get(credits))
        .route("/access/time-pass", get(time_pass))
        .route("/generation", get(generation))
        .route("/activity", get(activity))
}

/// Where a usage event is in its life. `Open` covers a live stream, a disconnect, a cut
/// stream and a mid-stream error until the worker settles it from the generation record.
/// `Unavailable` and `Failed` are the design's other states; a later task uses them.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageState {
    Open,
    Settled,
    Unavailable,
    Failed,
}

/// Where the settled cost came from. A completed stream reports it; anything ending without
/// its final usage frame is settled by reading the generation record.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CostSource {
    Reported,
    Reconciled,
}

/// A reservation ends exactly once (SRV-5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReservationState {
    Held,
    Settled,
    Released,
    Expired,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettlementState {
    Pending,
    Settled,
    Adjusted,
}

/// A hold on the wallet (metered) or on the pass allowance (time pass), following the
/// design's `reservation` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reservation {
    pub id: String,
    pub wallet_id: Option<String>,
    pub pass_period_id: Option<String>,
    pub allowance_window_id: Option<String>,
    pub account_id: String,
    pub buddy_id: String,
    pub route: Route,
    /// The priced maximum for a metered request; the upstream-cost maximum for a pass one.
    pub amount_micro: i64,
    pub state: ReservationState,
    pub expires_at: i64,
    pub usage_event_id: Option<String>,
    pub ended_at: Option<i64>,
    /// The sim's own correlation between a request and the rows it created (SRV-8).
    pub request_id: String,
}

/// One metered or pass answer, following the design's `usage_event` table plus the sim's
/// correlation and failure markers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageEvent {
    pub id: String,
    pub generation_id: String,
    pub account_id: String,
    pub buddy_id: String,
    pub route: Route,
    pub requested_model: String,
    pub served_model: Option<String>,
    pub operation: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub upstream_cost_micro: i64,
    pub charged_micro: i64,
    pub state: UsageState,
    pub reservation_id: String,
    pub pass_period_id: Option<String>,
    pub allowance_window_id: Option<String>,
    pub client_disconnected: bool,
    /// The stream was cut or carried an error frame; its cost waited for the record.
    pub interrupted: bool,
    pub created_at: i64,
    pub settled_at: Option<i64>,
    pub cost_source: Option<CostSource>,
    pub request_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Settlement {
    pub id: String,
    pub usage_event_id: String,
    pub reservation_id: String,
    pub state: SettlementState,
    pub charged_micro: i64,
    pub released_micro: i64,
    pub settled_at: Option<i64>,
    /// The double-entry journal entry posted with this settlement (step 11).
    pub journal_entry_id: Option<String>,
}

/// One cost component of an answer, following the design's `usage_cost_component` row. The
/// provider reports input and output; a component it does not report is absent, never zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageCostComponent {
    pub id: String,
    pub usage_event_id: String,
    pub component: String,
    pub units: u64,
    /// Integer micro-dollars per million units (the model's per-million-token rate).
    pub unit_price_micro: i64,
    pub amount_micro: i64,
    pub currency: String,
}

/// A pass period, following the design's `pass_period` row: a continuous covering of time.
/// `purchase_id` names the purchase that created it, and a reversal records what it removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PassPeriod {
    pub id: String,
    pub account_id: String,
    pub purchase_id: Option<String>,
    pub starts_at: i64,
    pub ends_at: i64,
    /// Seconds a refund or a dispute withdrawal removed from the period's end.
    pub reversed_seconds: i64,
}

/// One allowance window of a continuous pass chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllowanceWindow {
    pub id: String,
    pub account_id: String,
    /// The first start of the continuous chain this window belongs to.
    pub chain_start: i64,
    /// The window's offset from the chain's start.
    pub index: i64,
    pub starts_at: i64,
    pub resets_at: i64,
    pub used_micro: i64,
}

/// What a chat request did. The invariant checker uses the correlation to prove a refusal
/// created no reservation and no usage (SRV-8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RequestOutcome {
    Refused { status: u16 },
    Lost,
    Forwarded { usage_event_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelRequest {
    pub id: String,
    pub account_id: Option<String>,
    pub model: String,
    pub at: i64,
    pub outcome: RequestOutcome,
}

/// The pass and allowance view `GET access/time-pass` answers with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PassView {
    pub active: bool,
    pub expires_at: Option<i64>,
    pub period_id: Option<String>,
    pub allowance: Option<AllowanceView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AllowanceView {
    pub limit_micro: i64,
    pub used_micro: i64,
    pub resets_at: i64,
}

#[derive(Debug, Default)]
struct PassState {
    chain_start: i64,
    /// Read when the next pass period is added; only the fulfilment route (T3.4) adds one.
    #[allow(dead_code)]
    chain_end: i64,
    periods: Vec<PassPeriod>,
    windows: Vec<AllowanceWindow>,
}

/// Everything the model gateway meters: reservations, usages, settlements, cost components,
/// generations, pass chains and the request log.
#[derive(Debug, Default)]
pub(crate) struct ModelBook {
    passes: HashMap<String, PassState>,
    reservations: Vec<Reservation>,
    usages: Vec<UsageEvent>,
    settlements: Vec<Settlement>,
    cost_components: Vec<UsageCostComponent>,
    generations: HashMap<String, GenerationRecord>,
    requests: Vec<ModelRequest>,
    recent_chats: HashMap<String, Vec<i64>>,
    concurrent_accounts: HashMap<String, u32>,
    concurrent_buddies: HashMap<String, u32>,
}

/// Why a settlement could not complete. The usage stays open so reconciliation can retry; a
/// failed money write must never be reported as a settled charge.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SettleError {
    #[error("usage {0} is not open")]
    NotOpen(String),
    #[error("usage {0} has no generation record")]
    MissingGeneration(String),
    #[error("usage {0} has no wallet to charge")]
    MissingWallet(String),
    #[error("the money write failed: {0}")]
    Ledger(#[from] LedgerError),
}

impl ModelBook {
    #[cfg(test)]
    pub(crate) fn reservations(&self) -> &[Reservation] {
        &self.reservations
    }

    #[cfg(test)]
    pub(crate) fn usages(&self) -> &[UsageEvent] {
        &self.usages
    }

    #[cfg(test)]
    pub(crate) fn settlements(&self) -> &[Settlement] {
        &self.settlements
    }

    #[cfg(test)]
    pub(crate) fn requests(&self) -> &[ModelRequest] {
        &self.requests
    }

    #[cfg(test)]
    pub(crate) fn cost_components(&self) -> &[UsageCostComponent] {
        &self.cost_components
    }

    /// Every allowance window ever created, oldest first.
    #[cfg(test)]
    pub(crate) fn windows(&self) -> Vec<&AllowanceWindow> {
        let mut windows: Vec<&AllowanceWindow> = self.passes.values().flat_map(|state| state.windows.iter()).collect();
        windows.sort_by_key(|window| (window.chain_start, window.index));
        windows
    }

    /// Adds a pass period. A period that starts no later than the chain's end extends the
    /// chain; one that starts after a gap starts a new chain, and the allowance window
    /// starts over with it. The tests add periods without a purchase.
    #[allow(dead_code)]
    pub(crate) fn add_pass_period(&mut self, account_id: &str, starts_at: i64, ends_at: i64) {
        self.add_period(account_id, starts_at, ends_at, None);
    }

    /// Adds the pass period a purchase bought (the payment fulfilment). The period names its
    /// purchase so one purchase can be shown to have exactly one period (SRV-4).
    pub(crate) fn add_pass_purchase(&mut self, account_id: &str, starts_at: i64, ends_at: i64, purchase_id: &str) {
        self.add_period(account_id, starts_at, ends_at, Some(purchase_id));
    }

    fn add_period(&mut self, account_id: &str, starts_at: i64, ends_at: i64, purchase_id: Option<&str>) {
        let state = self.passes.entry(account_id.to_owned()).or_insert_with(|| PassState {
            chain_start: starts_at,
            chain_end: ends_at,
            periods: Vec::new(),
            windows: Vec::new(),
        });
        if state.periods.is_empty() {
            state.chain_start = starts_at;
            state.chain_end = ends_at;
        } else if starts_at <= state.chain_end {
            state.chain_end = state.chain_end.max(ends_at);
        } else {
            state.chain_start = starts_at;
            state.chain_end = ends_at;
        }
        state.periods.push(PassPeriod {
            id: Uuid::new_v4().to_string(),
            account_id: account_id.to_owned(),
            purchase_id: purchase_id.map(str::to_owned),
            starts_at,
            ends_at,
            reversed_seconds: 0,
        });
    }

    /// The account's current pass chain end, if it ever had a pass.
    pub(crate) fn chain_end(&self, account_id: &str) -> Option<i64> {
        self.passes.get(account_id).map(|state| state.chain_end)
    }

    /// The pass period one purchase bought, if any.
    pub(crate) fn pass_period_for_purchase<'a>(&'a self, purchase_id: &'a str) -> Option<&'a PassPeriod> {
        self.passes.values().flat_map(|state| state.periods.iter()).find(|period| period.purchase_id.as_deref() == Some(purchase_id))
    }

    /// Shortens the pass a reversal took back. `reversed_cents` of the purchase's
    /// `total_cents` removes the equivalent share of the purchased seconds; a full reversal
    /// ends the pass now (the design's rule). Returns whether the period was found.
    pub(crate) fn reverse_pass(&mut self, purchase_id: &str, reversed_cents: i64, total_cents: i64, full: bool, now: i64) -> bool {
        for state in self.passes.values_mut() {
            if let Some(period) = state.periods.iter_mut().find(|period| period.purchase_id.as_deref() == Some(purchase_id)) {
                let remaining = period.ends_at.saturating_sub(period.starts_at);
                let purchased = remaining.saturating_add(period.reversed_seconds);
                let mut remove = if full {
                    remaining
                } else if total_cents > 0 {
                    i64::try_from(i128::from(purchased) * i128::from(reversed_cents) / i128::from(total_cents)).unwrap_or(0)
                } else {
                    0
                };
                remove = remove.clamp(0, remaining);
                let mut end = period.ends_at.saturating_sub(remove);
                if full {
                    end = end.min(now);
                }
                let end = end.max(period.starts_at);
                let removed = period.ends_at.saturating_sub(end);
                period.ends_at = end;
                period.reversed_seconds = period.reversed_seconds.saturating_add(removed);
                state.chain_end = state.periods.iter().map(|held| held.ends_at).max().unwrap_or(state.chain_end);
                return true;
            }
        }
        false
    }

    /// Restores what a won dispute reinstated, by a new movement, never by editing history.
    pub(crate) fn restore_pass(&mut self, purchase_id: &str, restored_cents: i64, total_cents: i64) -> bool {
        for state in self.passes.values_mut() {
            if let Some(period) = state.periods.iter_mut().find(|period| period.purchase_id.as_deref() == Some(purchase_id)) {
                let purchased = period.ends_at.saturating_sub(period.starts_at).saturating_add(period.reversed_seconds);
                let restore = if total_cents > 0 {
                    i64::try_from(i128::from(purchased) * i128::from(restored_cents) / i128::from(total_cents)).unwrap_or(0)
                } else {
                    0
                };
                let restore = restore.clamp(0, period.reversed_seconds);
                let maximum = period.starts_at.saturating_add(purchased);
                period.ends_at = period.ends_at.saturating_add(restore).min(maximum);
                period.reversed_seconds = period.reversed_seconds.saturating_sub(restore);
                state.chain_end = state.chain_end.max(period.ends_at);
                return true;
            }
        }
        false
    }

    /// Settles one usage event from its generation record. Called by a completed stream (the
    /// reported cost) and by the reconciliation worker (the record's cost). The journal entry
    /// and the wallet charge are written before the usage is marked settled, so a failed money
    /// write leaves the usage open for the next run (step 10 and step 11, SRV-11).
    pub(crate) fn settle_usage(
        &mut self,
        ledger: &mut Ledger,
        usage_id: &str,
        now: i64,
        source: CostSource,
        margin_bp: u16,
        currency: &str,
    ) -> Result<(), SettleError> {
        let Some(index) = self.usages.iter().position(|usage| usage.id == usage_id) else {
            return Err(SettleError::NotOpen(usage_id.to_owned()));
        };
        if self.usages[index].state != UsageState::Open {
            return Err(SettleError::NotOpen(usage_id.to_owned()));
        }
        let usage = self.usages[index].clone();
        let Some(generation) = self.generations.get(&usage.generation_id).cloned() else {
            return Err(SettleError::MissingGeneration(usage.generation_id.clone()));
        };
        let charged_micro = match usage.route {
            Route::Metered => price_micro(generation.upstream_cost_micro, margin_bp),
            Route::TimePass => 0,
        };

        // Resolve and verify the wallet before any write, so a missing wallet cannot leave a
        // journal entry behind for a charge that cannot be posted.
        let wallet_id = if usage.route == Route::Metered && charged_micro > 0 {
            let wallet_id = self
                .reservations
                .iter()
                .find(|reservation| reservation.id == usage.reservation_id)
                .and_then(|reservation| reservation.wallet_id.clone())
                .ok_or_else(|| SettleError::MissingWallet(usage_id.to_owned()))?;
            if ledger.wallet(&wallet_id).is_none() {
                return Err(SettleError::MissingWallet(usage_id.to_owned()));
            }
            Some(wallet_id)
        } else {
            None
        };

        // Step 11: one journal entry per settlement. It balances by construction: the wallet
        // liability against revenue, and the AI cost against the supplier credit. A pass
        // answer has no per-answer revenue, so its upstream cost is charged against supplier
        // credit (the design's pass-cost posting); deferred pass revenue stays at the purchase.
        let journal = self.build_journal(&usage, &generation, charged_micro, currency, now).map(|entry| ledger.post_journal(entry)).transpose()?;

        if let Some(wallet_id) = wallet_id {
            // One usage wallet transaction per generation (SRV-3): the idempotency key and
            // the cause both name the generation, so a replay returns the first entry.
            let mut posting = Posting::new(wallet_id, now, -charged_micro, EntryKind::Usage, CauseType::Generation, generation.id.clone())
                .with_idempotency_key(format!("usage:{}", generation.id))
                .with_note(format!("metered answer {}", generation.id));
            if let Some(journal) = &journal {
                posting = posting.with_journal_entry(&journal.id);
            }
            ledger.post(posting)?;
        }

        if usage.route == Route::TimePass
            && let Some(window_id) = &usage.allowance_window_id
        {
            for pass in self.passes.values_mut() {
                if let Some(window) = pass.windows.iter_mut().find(|window| &window.id == window_id) {
                    window.used_micro = window.used_micro.saturating_add(generation.upstream_cost_micro);
                }
            }
        }

        let usage = &mut self.usages[index];
        usage.prompt_tokens = generation.prompt_tokens;
        usage.completion_tokens = generation.completion_tokens;
        usage.upstream_cost_micro = generation.upstream_cost_micro;
        usage.served_model = Some(generation.served_model.clone());
        usage.charged_micro = charged_micro;
        usage.state = UsageState::Settled;
        usage.settled_at = Some(now);
        usage.cost_source = Some(source);
        let reservation_id = usage.reservation_id.clone();

        let released_micro = self
            .reservations
            .iter()
            .find(|reservation| reservation.id == reservation_id)
            .map(|reservation| reservation.amount_micro.saturating_sub(charged_micro).max(0))
            .unwrap_or(0);
        if let Some(settlement) = self.settlements.iter_mut().find(|settlement| settlement.usage_event_id == usage_id) {
            settlement.state = SettlementState::Settled;
            settlement.charged_micro = charged_micro;
            settlement.released_micro = released_micro;
            settlement.settled_at = Some(now);
            settlement.journal_entry_id = journal.as_ref().map(|entry| entry.id.clone());
        }
        if let Some(reservation) = self.reservations.iter_mut().find(|reservation| reservation.id == reservation_id)
            && reservation.state == ReservationState::Held
        {
            reservation.state = ReservationState::Settled;
            reservation.ended_at = Some(now);
        }
        Ok(())
    }

    /// The journal entry for one settlement. Debit and credit totals are equal by
    /// construction; the ledger refuses an entry that is not (SRV-11).
    fn build_journal(&self, usage: &UsageEvent, generation: &GenerationRecord, charged_micro: i64, currency: &str, now: i64) -> Option<JournalEntry> {
        let entry_id = Uuid::new_v4().to_string();
        let mut lines = Vec::new();
        let mut push = |account: &str, debit_micro: i64, credit_micro: i64, memo: String| {
            if debit_micro > 0 || credit_micro > 0 {
                lines.push(JournalLine {
                    id: Uuid::new_v4().to_string(),
                    entry_id: entry_id.clone(),
                    account: account.to_owned(),
                    debit_micro,
                    credit_micro,
                    memo,
                });
            }
        };
        match usage.route {
            Route::Metered => {
                push("wallet_liability", charged_micro, 0, format!("charge for {}", generation.id));
                push("revenue", 0, charged_micro, format!("revenue for {}", generation.id));
                push("ai_cost", generation.upstream_cost_micro, 0, format!("upstream cost for {}", generation.id));
                push("supplier_credit", 0, generation.upstream_cost_micro, format!("supplier credit consumed for {}", generation.id));
            }
            Route::TimePass => {
                push("ai_cost", generation.upstream_cost_micro, 0, format!("upstream cost for {}", generation.id));
                // A pass answer spends supplier credit, not deferred revenue: the design's
                // pass-cost posting is AI inference cost against supplier credit (T3.3 fix).
                push("supplier_credit", 0, generation.upstream_cost_micro, format!("pass allowance used for {}", generation.id));
            }
        }
        if lines.is_empty() {
            return None;
        }
        Some(JournalEntry {
            id: entry_id,
            at: now,
            kind: "usage_settlement".to_owned(),
            source_type: "usage_event".to_owned(),
            source_id: usage.id.clone(),
            currency: currency.to_owned(),
            description: format!("settlement of {}", usage.id),
            correlation_id: generation.id.clone(),
            reversed_by_id: None,
            lines,
        })
    }

    /// Settles every open usage from its generation record, like the server's worker. A
    /// blocked generation lookup or a failed money write leaves its usage open for the next
    /// run.
    pub(crate) fn reconcile_open_usage(&mut self, ledger: &mut Ledger, now: i64, blocked: bool, margin_bp: u16, currency: &str) {
        if blocked {
            return;
        }
        let open: Vec<String> = self.usages.iter().filter(|usage| usage.state == UsageState::Open).map(|usage| usage.id.clone()).collect();
        for usage_id in open {
            if self.settle_usage(ledger, &usage_id, now, CostSource::Reconciled, margin_bp, currency).is_err() {
                // The money write did not complete; the usage stays open and the next run
                // retries it. It is never reported as settled without its charge.
                continue;
            }
        }
    }

    pub(crate) fn check_invariants(&self, ledger: &Ledger, settings: &ServerSettings, now: i64) -> Vec<Violation> {
        let mut violations = Vec::new();

        // SRV-3: one usage event per generation, and the settlement rows it needs.
        let mut generation_ids: HashSet<&str> = HashSet::new();
        let mut usage_ids: HashSet<&str> = HashSet::new();
        for usage in &self.usages {
            usage_ids.insert(usage.id.as_str());
            if !usage.generation_id.is_empty() && !generation_ids.insert(usage.generation_id.as_str()) {
                violations.push(Violation::new("SRV-3", format!("generation {} has more than one usage event", usage.generation_id)));
            }
        }

        let reservation_ids: HashSet<&str> = self.reservations.iter().map(|reservation| reservation.id.as_str()).collect();
        let mut settlement_usages: HashSet<&str> = HashSet::new();
        for settlement in &self.settlements {
            if !settlement_usages.insert(settlement.usage_event_id.as_str()) {
                violations.push(Violation::new("SRV-3", format!("usage {} has more than one settlement", settlement.usage_event_id)));
            }
            if !usage_ids.contains(settlement.usage_event_id.as_str()) {
                violations.push(Violation::new("SRV-3", format!("settlement {} names missing usage {}", settlement.id, settlement.usage_event_id)));
            }
        }

        for usage in &self.usages {
            if !reservation_ids.contains(usage.reservation_id.as_str()) {
                violations.push(Violation::new("SRV-3", format!("usage {} names missing reservation {}", usage.id, usage.reservation_id)));
            }
            let charges: Vec<&WalletTransaction> = ledger
                .entries()
                .filter(|entry| entry.kind == EntryKind::Usage && entry.cause_type == CauseType::Generation && entry.cause_id == usage.generation_id)
                .collect();

            match usage.route {
                Route::TimePass => {
                    // SRV-6: a pass answer draws only on the allowance, never on the wallet.
                    if usage.pass_period_id.is_none() || usage.allowance_window_id.is_none() {
                        violations.push(Violation::new("SRV-6", format!("pass usage {} does not name its period and window", usage.id)));
                    }
                    if usage.charged_micro != 0 {
                        violations
                            .push(Violation::new("SRV-6", format!("pass usage {} was charged {} micro-dollars", usage.id, usage.charged_micro)));
                    }
                    if usage.state == UsageState::Settled && !charges.is_empty() {
                        violations.push(Violation::new("SRV-6", format!("pass usage {} left a wallet transaction", usage.id)));
                    }
                }
                Route::Metered => {
                    if usage.pass_period_id.is_some() || usage.allowance_window_id.is_some() {
                        violations.push(Violation::new("SRV-6", format!("metered usage {} names a pass or an allowance", usage.id)));
                    }
                    if usage.state == UsageState::Settled {
                        let expected = usize::from(usage.charged_micro > 0);
                        if charges.len() != expected {
                            violations.push(Violation::new(
                                "SRV-3",
                                format!("generation {} has {} wallet transactions, expected {expected}", usage.generation_id, charges.len()),
                            ));
                        }
                        if charges.iter().any(|entry| entry.amount_micro != -usage.charged_micro) {
                            violations.push(Violation::new(
                                "SRV-3",
                                format!("generation {} is charged a different amount than its usage event", usage.generation_id),
                            ));
                        }
                    }
                }
            }

            if usage.state == UsageState::Settled {
                let settlements: Vec<&Settlement> = self.settlements.iter().filter(|settlement| settlement.usage_event_id == usage.id).collect();
                match settlements.as_slice() {
                    [settlement] => {
                        if settlement.state != SettlementState::Settled {
                            violations.push(Violation::new("SRV-5", format!("usage {} has a {:?} settlement", usage.id, settlement.state)));
                        }
                        if settlement.charged_micro != usage.charged_micro {
                            violations.push(Violation::new("SRV-3", format!("usage {} and its settlement disagree on the charge", usage.id)));
                        }
                        // Step 11: a settlement with a financial amount names a journal entry
                        // that balances and traces back to this usage (SRV-11).
                        let needs_journal = usage.charged_micro > 0 || usage.upstream_cost_micro > 0;
                        match (&settlement.journal_entry_id, needs_journal) {
                            (Some(entry_id), true) => {
                                if ledger.journal_entry(entry_id).is_none_or(|entry| entry.source_id != usage.id) {
                                    violations.push(Violation::new(
                                        "SRV-11",
                                        format!("usage {} names a missing or foreign journal entry {entry_id}", usage.id),
                                    ));
                                }
                            }
                            (Some(entry_id), false) => violations.push(Violation::new(
                                "SRV-11",
                                format!("usage {} settled without a financial amount but names journal entry {entry_id}", usage.id),
                            )),
                            (None, true) => {
                                violations.push(Violation::new("SRV-11", format!("usage {} settled without a journal entry", usage.id)));
                            }
                            (None, false) => {}
                        }
                    }
                    _ => violations.push(Violation::new("SRV-5", format!("usage {} has {} settlements, expected one", usage.id, settlements.len()))),
                }
            }

            // Step 10: the cost components the provider reported sum to the upstream cost.
            let component_total: i64 =
                self.cost_components.iter().filter(|component| component.usage_event_id == usage.id).map(|component| component.amount_micro).sum();
            if component_total != usage.upstream_cost_micro {
                violations.push(Violation::new(
                    "SRV-3",
                    format!("usage {} reports {component_total} micro in components but {} upstream", usage.id, usage.upstream_cost_micro),
                ));
            }
        }

        // SRV-5: a reservation ends exactly once, and its kind matches its route (SRV-6).
        for reservation in &self.reservations {
            match reservation.state {
                ReservationState::Held => {
                    if reservation.ended_at.is_some() {
                        violations.push(Violation::new("SRV-5", format!("held reservation {} already ended", reservation.id)));
                    }
                    if reservation.expires_at <= now {
                        violations.push(Violation::new("SRV-5", format!("reservation {} is still held past its expiry", reservation.id)));
                    }
                }
                _ => {
                    if reservation.ended_at.is_none() {
                        violations.push(Violation::new("SRV-5", format!("reservation {} ended without a timestamp", reservation.id)));
                    }
                }
            }
            match reservation.route {
                Route::Metered => {
                    if reservation.wallet_id.is_none() || reservation.pass_period_id.is_some() || reservation.allowance_window_id.is_some() {
                        violations.push(Violation::new("SRV-6", format!("metered reservation {} does not hold the wallet alone", reservation.id)));
                    }
                }
                Route::TimePass => {
                    if reservation.wallet_id.is_some() || reservation.allowance_window_id.is_none() || reservation.pass_period_id.is_none() {
                        violations.push(Violation::new("SRV-6", format!("pass reservation {} does not hold the allowance alone", reservation.id)));
                    }
                }
            }
            if reservation.state == ReservationState::Released
                && self.usages.iter().any(|usage| usage.reservation_id == reservation.id && usage.state == UsageState::Settled)
            {
                violations.push(Violation::new("SRV-5", format!("released reservation {} settled a usage", reservation.id)));
            }
        }

        // SRV-6/SRV-25: the allowance is the sum of its pass answers' upstream costs, and
        // stays within its ceiling.
        for window in self.passes.values().flat_map(|state| state.windows.iter()) {
            let pass_cost: i64 = self
                .usages
                .iter()
                .filter(|usage| {
                    usage.route == Route::TimePass
                        && usage.state == UsageState::Settled
                        && usage.allowance_window_id.as_deref() == Some(window.id.as_str())
                })
                .map(|usage| usage.upstream_cost_micro)
                .sum();
            if pass_cost != window.used_micro {
                violations.push(Violation::new(
                    "SRV-6",
                    format!("allowance window {} used {} micro, its pass usages cost {pass_cost}", window.id, window.used_micro),
                ));
            }
            if window.used_micro > settings.allowance_limit_micro {
                violations.push(Violation::new(
                    "SRV-25",
                    format!("allowance window {} used {} micro, above the limit {}", window.id, window.used_micro, settings.allowance_limit_micro),
                ));
            }
        }

        // SRV-8: a refused request creates no reservation and no usage.
        for request in &self.requests {
            match &request.outcome {
                RequestOutcome::Refused { .. } | RequestOutcome::Lost => {
                    if self.reservations.iter().any(|reservation| reservation.request_id == request.id) {
                        violations.push(Violation::new("SRV-8", format!("refused request {} created a reservation", request.id)));
                    }
                    if self.usages.iter().any(|usage| usage.request_id == request.id) {
                        violations.push(Violation::new("SRV-8", format!("refused request {} created a usage", request.id)));
                    }
                }
                RequestOutcome::Forwarded { usage_event_id } => {
                    if !self.reservations.iter().any(|reservation| reservation.request_id == request.id) {
                        violations.push(Violation::new("SRV-8", format!("forwarded request {} has no reservation", request.id)));
                    }
                    if !usage_ids.contains(usage_event_id.as_str()) {
                        violations.push(Violation::new("SRV-8", format!("forwarded request {} names missing usage {}", request.id, usage_event_id)));
                    }
                }
            }
        }

        violations
    }

    // The mutation entry points the chat route and the stream task use.

    fn push_reservation(&mut self, reservation: Reservation) {
        self.reservations.push(reservation);
    }

    fn push_usage(&mut self, usage: UsageEvent) {
        self.usages.push(usage);
    }

    fn push_settlement(&mut self, settlement: Settlement) {
        self.settlements.push(settlement);
    }

    fn record_request(&mut self, request: ModelRequest) {
        self.requests.push(request);
    }

    fn attach_generation(&mut self, usage_id: &str, generation: GenerationRecord, currency: &str) {
        let already_attached = self.usages.iter().find(|usage| usage.id == usage_id).is_some_and(|usage| !usage.generation_id.is_empty());
        if already_attached {
            return;
        }
        if let Some(usage) = self.usages.iter_mut().find(|usage| usage.id == usage_id) {
            usage.generation_id = generation.id.clone();
            usage.served_model = Some(generation.served_model.clone());
            usage.prompt_tokens = generation.prompt_tokens;
            usage.completion_tokens = generation.completion_tokens;
            usage.upstream_cost_micro = generation.upstream_cost_micro;
        }
        for component in &generation.components {
            self.cost_components.push(UsageCostComponent {
                id: Uuid::new_v4().to_string(),
                usage_event_id: usage_id.to_owned(),
                component: component.component.to_owned(),
                units: component.units,
                unit_price_micro: component.unit_price_micro,
                amount_micro: component.amount_micro,
                currency: currency.to_owned(),
            });
        }
        self.generations.insert(generation.id.clone(), generation);
    }

    /// Releases a reservation whose upstream failed before the first frame, and marks the
    /// usage failed. Nothing was served, so nothing is charged: no settlement, no journal and
    /// no wallet entry are created.
    pub(crate) fn release_usage(&mut self, usage_id: &str, now: i64) {
        let Some(usage) = self.usages.iter_mut().find(|usage| usage.id == usage_id) else { return };
        if usage.state != UsageState::Open {
            return;
        }
        usage.state = UsageState::Failed;
        let account_id = usage.account_id.clone();
        let buddy_id = usage.buddy_id.clone();
        let reservation_id = usage.reservation_id.clone();
        if let Some(reservation) = self.reservations.iter_mut().find(|reservation| reservation.id == reservation_id)
            && reservation.state == ReservationState::Held
        {
            reservation.state = ReservationState::Released;
            reservation.ended_at = Some(now);
        }
        self.leave_stream(&account_id, &buddy_id);
    }

    fn usage_by_generation(&self, generation_id: &str, account_id: &str) -> Option<&UsageEvent> {
        self.usages.iter().find(|usage| usage.generation_id == generation_id && usage.account_id == account_id)
    }

    fn generation_record(&self, generation_id: &str) -> Option<&GenerationRecord> {
        self.generations.get(generation_id)
    }

    fn record_disconnect(&mut self, usage_id: &str) {
        if let Some(usage) = self.usages.iter_mut().find(|usage| usage.id == usage_id) {
            usage.client_disconnected = true;
            if let Some(generation) = self.generations.get_mut(&usage.generation_id) {
                generation.cancelled = true;
            }
        }
    }

    fn record_interrupted(&mut self, usage_id: &str) {
        if let Some(usage) = self.usages.iter_mut().find(|usage| usage.id == usage_id) {
            usage.interrupted = true;
        }
    }

    /// The holds on the wallet: the balance minus every held metered reservation.
    fn available_micro(&self, ledger: &Ledger, account_id: &str) -> i64 {
        let balance = ledger.wallet_for(account_id).map(|wallet| ledger.balance(&wallet.id)).unwrap_or(0);
        let held: i64 = self
            .reservations
            .iter()
            .filter(|reservation| {
                reservation.state == ReservationState::Held && reservation.route == Route::Metered && reservation.account_id == account_id
            })
            .map(|reservation| reservation.amount_micro)
            .sum();
        balance.saturating_sub(held)
    }

    fn held_pass_micro(&self, account_id: &str, window_id: &str) -> i64 {
        self.reservations
            .iter()
            .filter(|reservation| {
                reservation.state == ReservationState::Held
                    && reservation.route == Route::TimePass
                    && reservation.account_id == account_id
                    && reservation.allowance_window_id.as_deref() == Some(window_id)
            })
            .map(|reservation| reservation.amount_micro)
            .sum()
    }

    fn enter_stream(&mut self, account: &SimAccount) {
        *self.concurrent_accounts.entry(account.account_id.clone()).or_insert(0) += 1;
        *self.concurrent_buddies.entry(account.buddy_id.clone()).or_insert(0) += 1;
    }

    fn leave_stream(&mut self, account_id: &str, buddy_id: &str) {
        if let Some(count) = self.concurrent_accounts.get_mut(account_id) {
            *count = count.saturating_sub(1);
        }
        if let Some(count) = self.concurrent_buddies.get_mut(buddy_id) {
            *count = count.saturating_sub(1);
        }
    }

    fn expire_stale_reservations(&mut self, now: i64) {
        for reservation in &mut self.reservations {
            if reservation.state == ReservationState::Held && reservation.expires_at <= now {
                reservation.state = ReservationState::Expired;
                reservation.ended_at = Some(now);
            }
        }
    }

    fn pass_view(&self, account_id: &str, now: i64, settings: &ServerSettings) -> PassView {
        let Some(state) = self.passes.get(account_id) else {
            return PassView { active: false, expires_at: None, period_id: None, allowance: None };
        };
        let active_period = state.periods.iter().find(|period| period.starts_at <= now && now < period.ends_at);
        let expires_at = state.periods.iter().map(|period| period.ends_at).max();
        let index = window_index(state.chain_start, now, settings.allowance_window_secs);
        let used_micro = state
            .windows
            .iter()
            .find(|window| window.chain_start == state.chain_start && window.index == index)
            .map(|window| window.used_micro)
            .unwrap_or(0);
        let allowance = AllowanceView {
            limit_micro: settings.allowance_limit_micro,
            used_micro,
            resets_at: state.chain_start.saturating_add(index.saturating_add(1).saturating_mul(settings.allowance_window_secs)),
        };
        PassView { active: active_period.is_some(), expires_at, period_id: active_period.map(|period| period.id.clone()), allowance: Some(allowance) }
    }

    fn ensure_window(&mut self, account_id: &str, now: i64, settings: &ServerSettings) -> Option<AllowanceWindow> {
        let state = self.passes.get_mut(account_id)?;
        let index = window_index(state.chain_start, now, settings.allowance_window_secs);
        if let Some(window) = state.windows.iter().find(|window| window.chain_start == state.chain_start && window.index == index) {
            return Some(window.clone());
        }
        let starts_at = state.chain_start.saturating_add(index.saturating_mul(settings.allowance_window_secs));
        let window = AllowanceWindow {
            id: Uuid::new_v4().to_string(),
            account_id: account_id.to_owned(),
            chain_start: state.chain_start,
            index,
            starts_at,
            resets_at: starts_at.saturating_add(settings.allowance_window_secs),
            used_micro: 0,
        };
        state.windows.push(window.clone());
        Some(window)
    }

    /// The design's step 4: requests per minute, concurrency and the spend caps. The chat
    /// timestamps move only when a request is admitted.
    fn check_limits(&mut self, account: &SimAccount, settings: &ServerSettings, now: i64) -> Option<u64> {
        let window_start = now.saturating_sub(60);
        if let Some(recent) = self.recent_chats.get_mut(&account.account_id) {
            recent.retain(|at| *at > window_start);
        }
        if settings.requests_per_minute > 0
            && let Some(recent) = self.recent_chats.get(&account.account_id)
            && recent.len() >= settings.requests_per_minute as usize
        {
            let oldest = recent.first().copied().unwrap_or(now);
            return Some(u64::try_from(oldest.saturating_add(60).saturating_sub(now).max(1)).unwrap_or(1));
        }
        if self.concurrent_accounts.get(&account.account_id).copied().unwrap_or(0) >= settings.max_concurrent_per_account {
            return Some(1);
        }
        if self.concurrent_buddies.get(&account.buddy_id).copied().unwrap_or(0) >= settings.max_concurrent_per_buddy {
            return Some(1);
        }
        if let Some(cap) = settings.daily_spend_cap_micro {
            let day_start = now.div_euclid(86_400) * 86_400;
            if self.spend_since(&account.account_id, day_start) >= cap {
                return Some(u64::try_from(day_start.saturating_add(86_400).saturating_sub(now).max(1)).unwrap_or(1));
            }
        }
        if let Some(cap) = settings.monthly_spend_cap_micro {
            let month_start = now.saturating_sub(30 * 86_400);
            if self.spend_since(&account.account_id, month_start) >= cap {
                return Some(3_600);
            }
        }
        self.recent_chats.entry(account.account_id.clone()).or_default().push(now);
        None
    }

    /// The metered charges settled since a moment, for the spend caps.
    fn spend_since(&self, account_id: &str, since: i64) -> i64 {
        self.usages
            .iter()
            .filter(|usage| {
                usage.account_id == account_id && usage.route == Route::Metered && usage.state == UsageState::Settled && usage.created_at >= since
            })
            .map(|usage| usage.charged_micro)
            .sum()
    }
}

fn window_index(chain_start: i64, now: i64, window_secs: i64) -> i64 {
    if window_secs <= 0 {
        return 0;
    }
    (now.saturating_sub(chain_start)).max(0) / window_secs
}

/// The design's step 7: the section 6.3 per-request price with the sim's policy. Supplier and
/// payment pools are zero, so `R_req = C_ai / (1 - m)`, rounded up.
fn price_micro(cost_micro: i64, margin_bp: u16) -> i64 {
    if cost_micro <= 0 {
        return 0;
    }
    let denominator = 10_000i128 - i128::from(margin_bp.min(9_999));
    let priced = (i128::from(cost_micro) * 10_000 + denominator - 1) / denominator;
    i64::try_from(priced).unwrap_or(i64::MAX)
}

// --- The route handlers -------------------------------------------------------------------

pub(crate) fn path_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim_start_matches('/');
    if pattern.is_empty() {
        return false;
    }
    let path = path.trim_start_matches('/');
    path == pattern || path.ends_with(&format!("/{pattern}"))
}

pub(crate) fn status_fault(state: &SimState, path: &str) -> Option<(u16, Option<u64>)> {
    state.fault_since().iter().rev().find_map(|(fault, _)| match fault {
        Fault::Status { path: fault_path, code, retry_after } if path_matches(fault_path, path) => Some((*code, *retry_after)),
        _ => None,
    })
}

pub(crate) fn consume_lost_response(state: &SimState, path: &str) -> bool {
    !state.take_faults_where(|fault| matches!(fault, Fault::LoseNextResponse { path: fault_path } if path_matches(fault_path, path))).is_empty()
}

pub(crate) fn status_response(code: u16, retry_after: Option<u64>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = status.into_response();
    if let Some(seconds) = retry_after
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// A response lost in transit: the headers arrive and the body aborts. A local test server
/// cannot close the connection before its headers from a handler, and the contract's failure
/// is the same for the client either way: the answer never completes and nothing was metered.
pub(crate) fn lost_body() -> Response {
    let stream = futures_util::stream::once(async {
        Err::<Bytes, std::io::Error>(std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "the sim lost this response"))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONNECTION, "close")
        .body(Body::from_stream(stream))
        .expect("a body built from a stream is valid")
}

fn error_response(status: StatusCode, code: &str, message: &str, metadata: Option<Value>) -> Response {
    let mut error = json!({"code": code, "message": message});
    if let Some(metadata) = metadata {
        error["metadata"] = metadata;
    }
    (status, Json(json!({"error": error}))).into_response()
}

fn unauthorized() -> Response {
    error_response(StatusCode::UNAUTHORIZED, "unauthorized", "the sign-in was not accepted", None)
}

fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "not_found", "the model is not offered", None)
}

fn bad_request(message: &str) -> Response {
    error_response(StatusCode::BAD_REQUEST, "bad_request", message, None)
}

fn too_many(retry_after: u64) -> Response {
    let mut response = error_response(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "too many requests", None);
    if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

pub(crate) fn authenticate(state: &SimState, headers: &HeaderMap) -> Option<SimAccount> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        return None;
    }
    state.account_for(token)
}

fn record_refusal(state: &SimState, request_id: &str, account_id: Option<&str>, model: &str, at: i64, status: u16) {
    state.models().record_request(ModelRequest {
        id: request_id.to_owned(),
        account_id: account_id.map(str::to_owned),
        model: model.to_owned(),
        at,
        outcome: RequestOutcome::Refused { status },
    });
}

fn route_service_on(state: &SimState, route: Route) -> bool {
    !state
        .fault_since()
        .iter()
        .any(|(fault, _)| matches!(fault, Fault::RouteSwitch { route: name, service: false, .. } if name.as_str() == route.as_str()))
}

async fn list_models(State(state): State<Arc<SimState>>) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, MODELS_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, MODELS_PATH) {
        return lost_body();
    }
    let settings = &state.config().settings;
    let data: Vec<Value> = state
        .config()
        .catalog
        .iter()
        .filter(|model| model.offered && route_service_on(&state, model.effective_route(settings)))
        .map(|model| model_record(model, settings))
        .collect();
    Json(json!({"data": data})).into_response()
}

fn model_record(model: &SimModel, settings: &ServerSettings) -> Value {
    json!({
        "id": model.public_id,
        "name": model.display_name,
        "context_length": model.context_length,
        "pricing": {
            "prompt": per_token_price(model.prompt_rate_micro_per_mtok, settings.price_margin_bp),
            "completion": per_token_price(model.completion_rate_micro_per_mtok, settings.price_margin_bp),
        },
        "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
        "supported_parameters": model.supported_parameters,
        "access": model.effective_route(settings).as_str(),
    })
}

/// A per-million-token rate as the base protocol's decimal USD per token string.
fn per_token_price(rate_micro_per_mtok: i64, margin_bp: u16) -> String {
    if rate_micro_per_mtok <= 0 {
        return "0".to_owned();
    }
    decimal_usd_per_token(priced_rate(rate_micro_per_mtok, margin_bp))
}

fn priced_rate(rate_micro_per_mtok: i64, margin_bp: u16) -> i128 {
    let denominator = 10_000i128 - i128::from(margin_bp.min(9_999));
    (i128::from(rate_micro_per_mtok) * 10_000 + denominator - 1) / denominator
}

fn decimal_usd_per_token(micro_per_mtok: i128) -> String {
    // One token is one millionth of a million tokens: dollars per token = rate / 10^12.
    let whole = micro_per_mtok / 1_000_000_000_000;
    let fraction = micro_per_mtok % 1_000_000_000_000;
    let mut text = format!("{whole}.{fraction:012}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.push('0');
    }
    text
}

#[derive(Deserialize)]
struct ChatMessage {
    role: String,
}

#[derive(Deserialize)]
struct ChatRequest {
    model: String,
    #[serde(default)]
    messages: Vec<ChatMessage>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    tools: Vec<Value>,
    #[serde(default)]
    tool_choice: Option<Value>,
}

fn offered_tool_names(request: &ChatRequest) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for tool in &request.tools {
        if let Some(name) = tool.get("function").and_then(|function| function.get("name")).and_then(Value::as_str)
            && !names.iter().any(|held| held == name)
        {
            names.push(name.to_owned());
        }
    }
    names.truncate(4);
    names
}

/// Whether the request may be answered with a tool call: tools are offered and the choice is
/// not `"none"`. A named function is used as given; `"auto"` and an absent choice allow any.
fn tools_allowed(request: &ChatRequest) -> bool {
    match &request.tool_choice {
        Some(Value::String(choice)) if choice == "none" => false,
        Some(Value::Object(choice)) => choice.get("function").and_then(|function| function.get("name")).is_some(),
        _ => true,
    }
}

fn selected_tool_names(request: &ChatRequest) -> Vec<String> {
    if let Some(Value::Object(choice)) = &request.tool_choice
        && let Some(name) = choice.get("function").and_then(|function| function.get("name")).and_then(Value::as_str)
    {
        return vec![name.to_owned()];
    }
    offered_tool_names(request)
}

fn take_chat_faults(state: &SimState) -> ChatFaults {
    let mut faults = ChatFaults::default();
    state.take_faults_where(|fault| match fault {
        Fault::CutStreamAfter(count) if faults.cut_after.is_none() => {
            faults.cut_after = Some(*count);
            true
        }
        Fault::ErrorFrameAfter(count) if faults.error_after.is_none() => {
            faults.error_after = Some(*count);
            true
        }
        Fault::Silence(duration) if faults.silence.is_none() => {
            faults.silence = Some(*duration);
            true
        }
        Fault::OmitGenerationHeader if !faults.omit_generation_header => {
            faults.omit_generation_header = true;
            true
        }
        Fault::ServeModel(model) if faults.serve_model.is_none() => {
            faults.serve_model = Some(model.clone());
            true
        }
        Fault::FragmentToolCalls(count) if faults.fragment_tool_calls.is_none() => {
            faults.fragment_tool_calls = Some(*count);
            true
        }
        _ => false,
    });
    faults
}

/// The stream relay's inputs, grouped so the spawned task takes one value.
struct StreamJob {
    usage_id: String,
    generation_id: String,
    served_model: String,
    usage_frame: String,
    frames: Vec<String>,
    silence: Option<Duration>,
    cut_after: Option<u32>,
    error_after: Option<u32>,
    account_id: String,
    buddy_id: String,
}

type ChunkSender = mpsc::Sender<Result<Bytes, std::io::Error>>;

async fn chat_completions(State(state): State<Arc<SimState>>, headers: HeaderMap, body: Bytes) -> Response {
    let request_id = Uuid::new_v4().to_string();
    let at = state.now_unix();

    if let Some((code, retry_after)) = status_fault(&state, CHAT_PATH) {
        record_refusal(&state, &request_id, None, "", at, code);
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, CHAT_PATH) {
        state.models().record_request(ModelRequest { id: request_id, account_id: None, model: String::new(), at, outcome: RequestOutcome::Lost });
        return lost_body();
    }

    // Step 1: authenticate the token; resolve the account and the Buddy.
    let Some(account) = authenticate(&state, &headers) else {
        record_refusal(&state, &request_id, None, "", at, 401);
        return unauthorized();
    };

    let request: ChatRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            record_refusal(&state, &request_id, Some(&account.account_id), "", at, 400);
            return bad_request("the request body is not a chat request");
        }
    };
    if request.model.trim().is_empty() || request.messages.is_empty() {
        record_refusal(&state, &request_id, Some(&account.account_id), &request.model, at, 400);
        return bad_request("the request has no model or no messages");
    }

    // Step 2: resolve the catalogue model and the operation; the route's service switch and
    // the model's offered flag both refuse 404.
    let Some(model) = state.config().catalog.iter().find(|model| model.public_id == request.model && model.offered) else {
        record_refusal(&state, &request_id, Some(&account.account_id), &request.model, at, 404);
        return not_found();
    };
    let settings = &state.config().settings;
    // A model above the pass ceiling is served as metered, whatever its catalogue route says
    // (the design's *Scope of the policy*; SC-34).
    let route = model.effective_route(settings);
    if !model.allowed_operations.iter().any(|operation| operation == "chat") || !route_service_on(&state, route) {
        record_refusal(&state, &request_id, Some(&account.account_id), &request.model, at, 404);
        return not_found();
    }

    // Step 3: the region check.
    if let Some(region) = &account.region
        && model.restricted_regions.iter().any(|restricted| restricted == region)
    {
        record_refusal(&state, &request_id, Some(&account.account_id), &request.model, at, 403);
        return error_response(StatusCode::FORBIDDEN, "region_not_served", "this model is not served in this region", None);
    }

    // Step 5: the output cap.
    let completion_cap = request.max_tokens.unwrap_or(model.max_output_tokens).min(model.max_output_tokens);

    // Steps 6 and 7: the maximum upstream cost and its price.
    let estimate_micro = upstream::estimate_upstream_cost(body.len() as u64, completion_cap, model);
    let amount_micro = match route {
        Route::Metered => price_micro(estimate_micro, settings.price_margin_bp),
        Route::TimePass => estimate_micro,
    };

    // Step 8: reserve atomically. The ledger lock is taken before the model book so a
    // balance check and the hold it authorises see the same state; see SimState. The limits,
    // the reservation and the concurrency slot are one critical section: a check followed by
    // an increment under separate locks can admit one request too many.
    let reservation_id = Uuid::new_v4().to_string();
    let usage_id = Uuid::new_v4().to_string();
    {
        let mut ledger = state.ledger();
        let mut models = state.models();
        models.expire_stale_reservations(at);

        // Step 4: the limits.
        if let Some(retry_after) = models.check_limits(&account, settings, at) {
            models.record_request(ModelRequest {
                id: request_id,
                account_id: Some(account.account_id),
                model: request.model,
                at,
                outcome: RequestOutcome::Refused { status: 429 },
            });
            return too_many(retry_after);
        }

        let mut pass_period_id: Option<String> = None;
        let mut allowance_window_id: Option<String> = None;

        match route {
            Route::Metered => {
                let available = models.available_micro(&ledger, &account.account_id);
                if available < amount_micro {
                    models.record_request(ModelRequest {
                        id: request_id,
                        account_id: Some(account.account_id),
                        model: request.model,
                        at,
                        outcome: RequestOutcome::Refused { status: 402 },
                    });
                    return error_response(
                        StatusCode::PAYMENT_REQUIRED,
                        "insufficient_credits",
                        "the balance does not cover the maximum cost of this answer",
                        Some(json!({"reason": "insufficient_credits", "required_micro_usd": amount_micro})),
                    );
                }
                let wallet_id = match ledger.wallet_for(&account.account_id) {
                    Some(wallet) => wallet.id.clone(),
                    None => ledger.open_wallet(&account.account_id, &settings.currency).id,
                };
                models.push_reservation(Reservation {
                    id: reservation_id.clone(),
                    wallet_id: Some(wallet_id),
                    pass_period_id: None,
                    allowance_window_id: None,
                    account_id: account.account_id.clone(),
                    buddy_id: account.buddy_id.clone(),
                    route: Route::Metered,
                    amount_micro,
                    state: ReservationState::Held,
                    expires_at: at.saturating_add(settings.reservation_ttl_secs),
                    usage_event_id: Some(usage_id.clone()),
                    ended_at: None,
                    request_id: request_id.clone(),
                });
            }
            Route::TimePass => {
                let view = models.pass_view(&account.account_id, at, settings);
                let Some(period_id) = view.period_id else {
                    models.record_request(ModelRequest {
                        id: request_id,
                        account_id: Some(account.account_id),
                        model: request.model,
                        at,
                        outcome: RequestOutcome::Refused { status: 402 },
                    });
                    return error_response(
                        StatusCode::PAYMENT_REQUIRED,
                        "time_pass_inactive",
                        "the cloud pass is not active",
                        Some(json!({"reason": "time_pass_inactive"})),
                    );
                };
                let Some(window) = models.ensure_window(&account.account_id, at, settings) else {
                    models.record_request(ModelRequest {
                        id: request_id,
                        account_id: Some(account.account_id),
                        model: request.model,
                        at,
                        outcome: RequestOutcome::Refused { status: 402 },
                    });
                    return error_response(
                        StatusCode::PAYMENT_REQUIRED,
                        "time_pass_inactive",
                        "the cloud pass is not active",
                        Some(json!({"reason": "time_pass_inactive"})),
                    );
                };
                pass_period_id = Some(period_id.clone());
                allowance_window_id = Some(window.id.clone());
                let held = models.held_pass_micro(&account.account_id, &window.id);
                if window.used_micro.saturating_add(held).saturating_add(amount_micro) > settings.allowance_limit_micro {
                    models.record_request(ModelRequest {
                        id: request_id,
                        account_id: Some(account.account_id),
                        model: request.model,
                        at,
                        outcome: RequestOutcome::Refused { status: 402 },
                    });
                    return error_response(
                        StatusCode::PAYMENT_REQUIRED,
                        "time_pass_allowance_exhausted",
                        "the pass allowance is used up until it resets",
                        Some(json!({"reason": "time_pass_allowance_exhausted"})),
                    );
                }
                models.push_reservation(Reservation {
                    id: reservation_id.clone(),
                    wallet_id: None,
                    pass_period_id: Some(period_id),
                    allowance_window_id: Some(window.id),
                    account_id: account.account_id.clone(),
                    buddy_id: account.buddy_id.clone(),
                    route: Route::TimePass,
                    amount_micro,
                    state: ReservationState::Held,
                    expires_at: at.saturating_add(settings.reservation_ttl_secs),
                    usage_event_id: Some(usage_id.clone()),
                    ended_at: None,
                    request_id: request_id.clone(),
                });
            }
        }

        models.push_usage(UsageEvent {
            id: usage_id.clone(),
            generation_id: String::new(),
            account_id: account.account_id.clone(),
            buddy_id: account.buddy_id.clone(),
            route,
            requested_model: model.public_id.clone(),
            served_model: None,
            operation: "chat".to_owned(),
            prompt_tokens: 0,
            completion_tokens: 0,
            upstream_cost_micro: 0,
            charged_micro: 0,
            state: UsageState::Open,
            reservation_id: reservation_id.clone(),
            pass_period_id: pass_period_id.clone(),
            allowance_window_id: allowance_window_id.clone(),
            client_disconnected: false,
            interrupted: false,
            created_at: at,
            settled_at: None,
            cost_source: None,
            request_id: request_id.clone(),
        });
        models.enter_stream(&account);
        models.record_request(ModelRequest {
            id: request_id,
            account_id: Some(account.account_id.clone()),
            model: request.model.clone(),
            at,
            outcome: RequestOutcome::Forwarded { usage_event_id: usage_id.clone() },
        });
    }

    // Step 12, the pre-stream failure: the upstream failed after the hold and before the
    // first frame. Release the hold and charge nothing; no usage frame, settlement or
    // journal entry is created.
    if state.take_fail_next_answer() {
        state.release_usage(&usage_id, at);
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "the upstream is unavailable", None);
    }

    // Step 9: forward to the upstream and relay its stream. A model made to call tools every
    // round ignores the tool result; a request that forbids tools still gets a text answer.
    let wants_tool_call =
        tools_allowed(&request) && (state.always_call_tools() || !request.messages.last().is_some_and(|message| message.role == "tool"));
    let answer = {
        let faults = take_chat_faults(&state);
        let tool_names = selected_tool_names(&request);
        let answer =
            upstream::answer(UpstreamRequest { model, request_bytes: body.len() as u64, completion_cap, tool_names, wants_tool_call }, &faults, at);
        let charged_micro = match route {
            Route::Metered => price_micro(answer.generation.upstream_cost_micro, settings.price_margin_bp),
            Route::TimePass => 0,
        };
        let usage_frame = upstream::usage_frame(
            &answer.generation.id,
            &answer.generation.served_model,
            &answer.generation.finish_reason,
            answer.generation.prompt_tokens,
            answer.generation.completion_tokens,
            charged_micro,
        );
        let mut generation = answer.generation.clone();
        // SC-28: a scenario may make the generation record's charge differ from the figure
        // the stream reported. The real charge is what the settlement posts below.
        if let Some(reported) = state.take_next_reported_generation_cost() {
            generation.reported_cost_micro = Some(reported);
        }
        let frames = answer.frames.clone();
        let silence = answer.silence;
        let cut_after = answer.cut_after;
        let error_after = answer.error_after;
        let omit_header = faults.omit_generation_header;
        {
            let mut models = state.models();
            models.attach_generation(&usage_id, generation.clone(), &settings.currency);
            models.push_settlement(Settlement {
                id: Uuid::new_v4().to_string(),
                usage_event_id: usage_id.clone(),
                reservation_id: reservation_id.clone(),
                state: SettlementState::Pending,
                charged_micro: 0,
                released_micro: 0,
                settled_at: None,
                journal_entry_id: None,
            });
        }
        (generation, frames, silence, cut_after, error_after, omit_header, usage_frame)
    };
    let (generation, frames, silence, cut_after, error_after, omit_header, usage_frame) = answer;

    let job = StreamJob {
        usage_id,
        generation_id: generation.id.clone(),
        served_model: generation.served_model.clone(),
        usage_frame,
        frames,
        silence,
        cut_after,
        error_after,
        account_id: account.account_id,
        buddy_id: account.buddy_id,
    };
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(stream_answer(Arc::clone(&state), job, tx));

    let body_stream = futures_util::stream::unfold(rx, |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) });
    let mut builder =
        Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "text/event-stream").header(header::CACHE_CONTROL, "no-cache");
    if !omit_header {
        builder = builder.header("x-generation-id", generation.id);
    }
    builder.body(Body::from_stream(body_stream)).expect("a streamed response is valid")
}

async fn send_chunk(tx: &ChunkSender, text: String) -> bool {
    tx.send(Ok(Bytes::from(text))).await.is_ok()
}

/// The stream relay. A failed send is the client's disconnect: the usage is marked and left
/// open for reconciliation, and the hold is kept until then. A cut stream or an error frame
/// likewise leaves the usage open, marked, for the record to settle (step 12).
async fn stream_answer(state: Arc<SimState>, job: StreamJob, tx: ChunkSender) {
    let leave = |state: &SimState| state.models().leave_stream(&job.account_id, &job.buddy_id);

    if !send_chunk(&tx, ": processing\n\n".to_owned()).await {
        state.models().record_disconnect(&job.usage_id);
        leave(&state);
        return;
    }
    if let Some(silence) = job.silence {
        // The mock being killed closes the body here, as a process death would (SC-72).
        if state.is_stopped() {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep(silence) => {}
            () = state.shutdown_notified() => return,
        }
    }
    if state.is_stopped() {
        return;
    }

    let mut sent = 0u32;
    if job.error_after == Some(0) {
        send_error_frame(&state, &job, &tx).await;
        leave(&state);
        return;
    }
    if job.cut_after == Some(0) {
        state.models().record_interrupted(&job.usage_id);
        leave(&state);
        return;
    }
    for frame in &job.frames {
        if state.is_stopped() {
            return;
        }
        if !send_chunk(&tx, format!("data: {frame}\n\n")).await {
            state.models().record_disconnect(&job.usage_id);
            leave(&state);
            return;
        }
        sent += 1;
        if job.error_after == Some(sent) {
            send_error_frame(&state, &job, &tx).await;
            leave(&state);
            return;
        }
        if job.cut_after == Some(sent) {
            state.models().record_interrupted(&job.usage_id);
            leave(&state);
            return;
        }
    }

    if state.is_stopped() {
        return;
    }
    if !send_chunk(&tx, format!("data: {}\n\n", job.usage_frame)).await || !send_chunk(&tx, "data: [DONE]\n\n".to_owned()).await {
        state.models().record_disconnect(&job.usage_id);
        leave(&state);
        return;
    }

    if state.settle_usage(&job.usage_id, state.now_unix(), CostSource::Reported).is_err() {
        // The money write did not complete; the usage stays open and reconciliation retries
        // it. A failed charge is never reported as settled.
    }
    leave(&state);
}

/// Writes the mid-stream error frame where the contract puts one, then leaves the usage open
/// and marked for reconciliation. A failed write is the client's disconnect instead.
async fn send_error_frame(state: &SimState, job: &StreamJob, tx: &ChunkSender) {
    let frame = upstream::error_frame(&job.generation_id, &job.served_model);
    if send_chunk(tx, format!("data: {frame}\n\n")).await {
        state.models().record_interrupted(&job.usage_id);
    } else {
        state.models().record_disconnect(&job.usage_id);
    }
}

async fn credits(State(state): State<Arc<SimState>>, headers: HeaderMap) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, CREDITS_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, CREDITS_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    let (credits, usage) = {
        let ledger = state.ledger();
        match ledger.wallet_for(&account.account_id) {
            Some(wallet) => ledger.entries_for(&wallet.id).fold((0i64, 0i64), |(credits, usage), entry| {
                if entry.amount_micro > 0 {
                    (credits.saturating_add(entry.amount_micro), usage)
                } else {
                    (credits, usage.saturating_sub(entry.amount_micro))
                }
            }),
            None => (0, 0),
        }
    };
    Json(json!({"data": {"total_credits": upstream::micro_to_usd(credits), "total_usage": upstream::micro_to_usd(usage)}})).into_response()
}

async fn time_pass(State(state): State<Arc<SimState>>, headers: HeaderMap) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, TIME_PASS_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, TIME_PASS_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    let now = state.now_unix();
    let view = state.models().pass_view(&account.account_id, now, &state.config().settings);
    let mut data = json!({"active": view.active, "server_time": now});
    if let Some(expires_at) = view.expires_at {
        data["expires_at"] = json!(expires_at);
    }
    if let Some(allowance) = view.allowance {
        data["allowance"] = json!({
            "limit_micro_usd": allowance.limit_micro,
            "used_micro_usd": allowance.used_micro,
            "resets_at": allowance.resets_at,
        });
    }
    Json(json!({"data": data})).into_response()
}

#[derive(Deserialize)]
struct GenerationQuery {
    id: Option<String>,
}

async fn generation(State(state): State<Arc<SimState>>, headers: HeaderMap, Query(query): Query<GenerationQuery>) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, GENERATION_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, GENERATION_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    let Some(id) = query.id.filter(|id| !id.trim().is_empty()) else {
        return bad_request("the generation id is missing");
    };
    if state.generation_lookup_blocked() {
        return error_response(StatusCode::NOT_FOUND, "not_found", "the generation record is not available", None);
    }
    let models = state.models();
    let Some(usage) = models.usage_by_generation(&id, &account.account_id) else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "the generation record is not available", None);
    };
    let Some(record) = models.generation_record(&usage.generation_id) else {
        return error_response(StatusCode::NOT_FOUND, "not_found", "the generation record is not available", None);
    };
    // The gateway's figure is what it charged the person, margin included, never the
    // upstream's cost (SRV-9). A pass answer cost them nothing per answer. A scenario may
    // have made the record's own figure differ from the stream's (SC-28).
    let charged_micro = record.reported_cost_micro.unwrap_or_else(|| match usage.route {
        Route::Metered => price_micro(record.upstream_cost_micro, state.config().settings.price_margin_bp),
        Route::TimePass => 0,
    });
    Json(json!({
        "data": {
            "id": record.id,
            "model": record.served_model,
            "total_cost": upstream::micro_to_usd(charged_micro),
            "tokens_prompt": record.prompt_tokens,
            "tokens_completion": record.completion_tokens,
            "cancelled": record.cancelled,
            "finish_reason": record.finish_reason,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ActivityQuery {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

async fn activity(State(state): State<Arc<SimState>>, headers: HeaderMap, Query(query): Query<ActivityQuery>) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, ACTIVITY_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, ACTIVITY_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        return unauthorized();
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let ledger = state.ledger();
    let models = state.models();
    let payments = state.payments();
    Json(activity_page(&ledger, &models, &payments, &account.account_id, limit, query.cursor.as_deref())).into_response()
}

struct ActivityRow {
    id: String,
    at: i64,
    kind: &'static str,
    amount_micro: i64,
    route: Option<String>,
    cause: Option<String>,
}

/// The person's ledger as the contract's activity list: newest first, one `usage_day` total
/// per route per UTC day, cursor-paged on `(at, id)`. A pass purchase has no wallet entry (the
/// pass is not credit), so its row comes from the payment book and reads as the charge it was.
fn activity_page(ledger: &Ledger, models: &ModelBook, payments: &PaymentsBook, account_id: &str, limit: usize, cursor: Option<&str>) -> Value {
    let mut usage_days: BTreeMap<(String, i64), (i64, i64, String)> = BTreeMap::new();
    let mut rows = Vec::new();
    if let Some(wallet) = ledger.wallet_for(account_id) {
        for entry in ledger.entries_for(&wallet.id) {
            match entry.kind {
                EntryKind::Usage => {
                    let route =
                        models.usage_by_generation(&entry.cause_id, account_id).map(|usage| usage.route.as_str().to_owned()).unwrap_or_default();
                    let day = entry.at.div_euclid(86_400) * 86_400;
                    let id = if route.is_empty() { format!("usage-day-{day}") } else { format!("usage-day-{route}-{day}") };
                    let slot = usage_days.entry((route, day)).or_insert((0, entry.at, id));
                    slot.0 = slot.0.saturating_add(entry.amount_micro);
                    // The day stands at its first usage: its last would move between two pages.
                    slot.1 = slot.1.min(entry.at);
                }
                EntryKind::TopUp => rows.push(ActivityRow {
                    id: entry.id.clone(),
                    at: entry.at,
                    kind: "top_up",
                    amount_micro: entry.amount_micro,
                    route: None,
                    cause: Some(entry.cause_id.clone()),
                }),
                EntryKind::Refund => rows.push(ActivityRow {
                    id: entry.id.clone(),
                    at: entry.at,
                    kind: "refund",
                    amount_micro: entry.amount_micro,
                    route: None,
                    cause: Some(entry.cause_id.clone()),
                }),
                EntryKind::DisputeWithdrawn => rows.push(ActivityRow {
                    id: entry.id.clone(),
                    at: entry.at,
                    kind: "dispute_withdrawn",
                    amount_micro: entry.amount_micro,
                    route: None,
                    cause: Some(entry.cause_id.clone()),
                }),
                EntryKind::DisputeReinstated => rows.push(ActivityRow {
                    id: entry.id.clone(),
                    at: entry.at,
                    kind: "dispute_reinstated",
                    amount_micro: entry.amount_micro,
                    route: None,
                    cause: Some(entry.cause_id.clone()),
                }),
                EntryKind::Adjustment | EntryKind::Expiry => rows.push(ActivityRow {
                    id: entry.id.clone(),
                    at: entry.at,
                    kind: "adjustment",
                    amount_micro: entry.amount_micro,
                    route: None,
                    cause: Some(entry.cause_id.clone()),
                }),
            }
        }
    }
    // A pass purchase is a charge on the pass, not a movement of the credit, so it has no
    // wallet entry; its row comes from the fulfilled purchase.
    for purchase in payments.pass_purchases(account_id) {
        rows.push(ActivityRow {
            id: format!("pass-{}", purchase.id),
            at: purchase.fulfilled_at.unwrap_or(purchase.created_at),
            kind: "pass_purchase",
            amount_micro: purchase.amount_cents.saturating_mul(-10_000),
            route: Some(Route::TimePass.as_str().to_owned()),
            cause: Some(purchase.id.clone()),
        });
    }
    for ((route, _), (amount, at, id)) in usage_days {
        rows.push(ActivityRow {
            id,
            at,
            kind: "usage_day",
            amount_micro: amount,
            route: if route.is_empty() { None } else { Some(route) },
            cause: None,
        });
    }
    rows.sort_by(|left, right| right.at.cmp(&left.at).then_with(|| right.id.cmp(&left.id)));

    let filtered: Vec<&ActivityRow> = match cursor.and_then(parse_cursor) {
        Some((at, id)) => rows.iter().filter(|row| row.at < at || (row.at == at && row.id.as_str() < id)).collect(),
        None => rows.iter().collect(),
    };
    let page: Vec<&ActivityRow> = filtered.iter().take(limit).copied().collect();
    let next_cursor = if filtered.len() > page.len() { page.last().map(|row| format!("{}:{}", row.at, row.id)) } else { None };
    let data: Vec<Value> = page
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "at": row.at,
                "kind": row.kind,
                "amount_micro_usd": row.amount_micro,
                "route": row.route,
                "cause": row.cause,
            })
        })
        .collect();
    match next_cursor {
        Some(cursor) => json!({"data": data, "next_cursor": cursor}),
        None => json!({"data": data}),
    }
}

fn parse_cursor(cursor: &str) -> Option<(i64, &str)> {
    let (at, id) = cursor.split_once(':')?;
    Some((at.parse().ok()?, id))
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use serde_json::{Value, json};

    use super::*;
    use crate::Sim;
    use crate::ledger::{CauseType, EntryKind, Posting};
    use crate::state::{Fault, SimConfig, SimModel};

    const TOKEN: &str = "token-account-1";
    const ACCOUNT: &str = "account-1";
    const BUDDY: &str = "buddy-1";
    const METERED_MODEL: &str = "companion-metered";
    const PASS_MODEL: &str = "companion-pass";

    fn catalog_model(public_id: &str, route: Route) -> SimModel {
        SimModel {
            public_id: public_id.to_owned(),
            display_name: "Companion".to_owned(),
            route,
            offered: true,
            allowed_operations: vec!["chat".to_owned()],
            max_output_tokens: 100,
            context_length: 8_192,
            prompt_rate_micro_per_mtok: 0,
            completion_rate_micro_per_mtok: 1_000_000,
            supported_parameters: vec!["tools".to_owned()],
            restricted_regions: Vec::new(),
        }
    }

    fn config() -> SimConfig {
        SimConfig {
            plans: Vec::new(),
            catalog: vec![catalog_model(METERED_MODEL, Route::Metered), catalog_model(PASS_MODEL, Route::TimePass)],
            settings: ServerSettings::default(),
        }
    }

    async fn start() -> Sim {
        let sim = Sim::start(config()).await;
        sim.state().register_token(TOKEN, SimAccount::new(ACCOUNT, BUDDY));
        sim
    }

    fn top_up(sim: &Sim, micro: i64) -> String {
        let wallet = sim.state().ledger().open_wallet(ACCOUNT, "usd");
        sim.state()
            .ledger()
            .post(Posting::new(&wallet.id, sim.state().now_unix(), micro, EntryKind::TopUp, CauseType::Purchase, "purchase-1"))
            .expect("top up the test wallet");
        wallet.id
    }

    fn chat_body(model: &str, max_tokens: u64) -> Value {
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": max_tokens,
            "stream": true
        })
    }

    async fn post_chat(sim: &Sim, token: Option<&str>, body: &Value) -> reqwest::Response {
        let mut request =
            crate::control::loopback_client().post(sim.base_url().join("models/v1/chat/completions").expect("a valid chat path")).json(body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await.expect("reach the sim")
    }

    async fn get_json(sim: &Sim, token: Option<&str>, path: &str) -> (reqwest::StatusCode, Value) {
        let mut request = crate::control::loopback_client().get(sim.base_url().join(path).expect("a valid sim path"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.expect("reach the sim");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    fn usage_cost(body: &str) -> Option<f64> {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .filter_map(|chunk| chunk.get("usage").and_then(|usage| usage.get("cost")).and_then(Value::as_f64))
            .next_back()
    }

    /// The generation id the stream's first chunk names, when there was no header.
    fn first_generation_id(body: &str) -> String {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .find_map(|chunk| chunk.get("id").and_then(Value::as_str).map(str::to_owned))
            .expect("the first chunk names the generation")
    }

    async fn wait_for(mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !condition() {
            assert!(tokio::time::Instant::now() < deadline, "the sim did not reach the expected state in time");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_reservation_that_does_not_fit_is_402_with_the_required_amount() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 100);

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::PAYMENT_REQUIRED);
        let body: Value = response.json().await.expect("the refusal is JSON");
        assert_eq!(body["error"]["code"], "insufficient_credits");
        assert_eq!(body["error"]["metadata"]["required_micro_usd"], 143, "the required amount is the priced maximum");

        assert_eq!(sim.state().ledger().balance(&wallet_id), 100, "a refusal moves no money");
        let models = sim.state().models();
        assert!(models.reservations().is_empty(), "a refused reservation creates no hold");
        assert!(models.usages().is_empty(), "a refused request creates no usage");
        drop(models);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_disconnect_marks_the_usage_and_reconciliation_settles_it() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        sim.control().set_fault(Fault::Silence(Duration::from_millis(300))).await.expect("set the silence fault");

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let mut chunks = response.bytes_stream();
        let first = chunks.next().await.expect("a first chunk arrives").expect("the first chunk is readable");
        assert!(first.starts_with(b":"), "the gateway's keep-alive comment arrives first");
        drop(chunks);

        wait_for(|| sim.state().models().usages().first().is_some_and(|usage| usage.client_disconnected)).await;
        let (usage_id, generation_id) = {
            let models = sim.state().models();
            let usage = models.usages().first().expect("the usage exists before the stream ends");
            assert_eq!(usage.state, UsageState::Open, "a disconnected answer is settled by the worker, not by the stream");
            assert_eq!(usage.charged_micro, 0, "nothing is charged before settlement");
            assert_eq!(models.settlements().first().expect("a settlement row exists").state, SettlementState::Pending);
            (usage.id.clone(), usage.generation_id.clone())
        };
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000, "a disconnect alone moves no money");

        sim.state().reconcile_open_usage();

        {
            let models = sim.state().models();
            let usage = models.usages().iter().find(|usage| usage.id == usage_id).expect("the usage survives");
            assert_eq!(usage.state, UsageState::Settled);
            assert!(usage.client_disconnected);
            assert_eq!(usage.charged_micro, 6, "the generation record's cost is priced and charged");
            assert_eq!(usage.cost_source, Some(CostSource::Reconciled));
            let settlement = models.settlements().first().expect("the settlement row");
            assert_eq!(settlement.state, SettlementState::Settled);
            assert_eq!(settlement.charged_micro, 6);
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6);

        let (status, record) = get_json(&sim, Some(TOKEN), &format!("models/v1/generation?id={generation_id}")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(record["data"]["cancelled"], true, "the generation record marks the client's cancellation");
        assert!((record["data"]["total_cost"].as_f64().expect("a cost") - 0.000_006).abs() < 1e-12);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_refused_request_creates_no_usage() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 100);

        let response = post_chat(&sim, None, &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

        let response = post_chat(&sim, Some(TOKEN), &chat_body("not-a-model", 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);

        sim.control()
            .set_fault(Fault::RouteSwitch { route: "metered".to_owned(), sales: true, service: false })
            .await
            .expect("switch the route's service off");
        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND, "a route with its service off is not served");
        let (status, list) = get_json(&sim, None, "models/v1/models").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert!(list["data"].as_array().expect("a list").iter().all(|model| model["id"] != METERED_MODEL), "a switched-off route is not listed");
        sim.control().clear_faults().await.expect("clear the faults");

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::PAYMENT_REQUIRED);

        let models = sim.state().models();
        assert!(models.usages().is_empty(), "no refusal created a usage");
        assert!(models.reservations().is_empty(), "no refusal created a reservation");
        assert!(models.settlements().is_empty(), "no refusal created a settlement");
        let refused = models.requests().iter().filter(|request| !matches!(request.outcome, RequestOutcome::Forwarded { .. })).count();
        assert_eq!(refused, 4, "every refusal is recorded for the invariant check");
        drop(models);
        assert_eq!(sim.state().ledger().balance(&wallet_id), 100, "the ledger has only the top-up");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_pass_answer_draws_on_the_allowance_not_the_credit() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        let now = sim.state().now_unix();
        sim.state().models().add_pass_period(ACCOUNT, now - 10, now + 3_600);

        let response = post_chat(&sim, Some(TOKEN), &chat_body(PASS_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.expect("read the stream");
        assert!(body.trim_end().ends_with("data: [DONE]"), "the stream ends with its final frame");
        assert_eq!(usage_cost(&body), Some(0.0), "a pass answer costs the wallet nothing");

        {
            let models = sim.state().models();
            let usage = models.usages().last().expect("the pass usage");
            assert_eq!(usage.route, Route::TimePass);
            assert_eq!(usage.charged_micro, 0);
            assert_eq!(usage.upstream_cost_micro, 4, "four completion tokens at one micro each");
            assert_eq!(usage.state, UsageState::Settled);
            let window = models.windows().into_iter().find(|window| window.account_id == ACCOUNT).expect("the allowance window");
            assert_eq!(window.used_micro, 4, "the allowance drew the upstream cost");
        }
        {
            let ledger = sim.state().ledger();
            let entries = ledger.journal_entries();
            assert_eq!(entries.len(), 1, "a pass answer posts one journal entry");
            let debit: i64 = entries[0].lines.iter().map(|line| line.debit_micro).sum();
            let credit: i64 = entries[0].lines.iter().map(|line| line.credit_micro).sum();
            assert_eq!(debit, credit, "SRV-11: the pass entry balances");
            assert_eq!(debit, 4, "the journal records the upstream cost");
            assert!(
                entries[0].lines.iter().any(|line| line.account == "supplier_credit" && line.credit_micro == 4),
                "the pass cost is charged against supplier credit"
            );
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000, "the credit was not touched");

        let (status, pass) = get_json(&sim, Some(TOKEN), "models/v1/access/time-pass").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(pass["data"]["active"], true);
        assert_eq!(pass["data"]["allowance"]["limit_micro_usd"], 10_000_000);
        assert_eq!(pass["data"]["allowance"]["used_micro_usd"], 4);

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.expect("read the stream");
        assert!(body.trim_end().ends_with("data: [DONE]"));
        {
            let models = sim.state().models();
            let usage = models.usages().last().expect("the metered usage");
            assert_eq!(usage.route, Route::Metered);
            assert_eq!(usage.charged_micro, 6);
            let window = models.windows().into_iter().find(|window| window.account_id == ACCOUNT).expect("the allowance window");
            assert_eq!(window.used_micro, 4, "a metered answer never draws on the allowance");
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6, "the metered answer drew on the credit");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_model_above_the_pass_ceiling_is_listed_and_served_as_metered() {
        let mut config = config();
        let mut above = catalog_model("companion-above-ceiling", Route::TimePass);
        above.completion_rate_micro_per_mtok = 20_000_000;
        config.catalog.push(above);
        config.settings.pass_model_ceiling_micro_usd_per_mtok = 10_000_000;
        let sim = Sim::start(config).await;
        sim.state().register_token(TOKEN, SimAccount::new(ACCOUNT, BUDDY));
        let wallet_id = top_up(&sim, 1_000_000);
        // The account holds an active pass; the above-ceiling model must still not use it.
        let now = sim.state().now_unix();
        sim.state().models().add_pass_period(ACCOUNT, now - 10, now + 3_600);

        let (status, list) = get_json(&sim, None, "models/v1/models").await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let listed = list["data"].as_array().expect("a list");
        let access =
            |id: &str| listed.iter().find(|model| model["id"] == id).and_then(|model| model["access"].as_str()).unwrap_or_default().to_owned();
        assert_eq!(access("companion-above-ceiling"), "metered", "above the ceiling, a model is sold as metered");
        assert_eq!(access(PASS_MODEL), "time_pass", "a model under the ceiling stays on the pass");

        let response = post_chat(&sim, Some(TOKEN), &chat_body("companion-above-ceiling", 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.expect("read the stream");
        assert!(body.trim_end().ends_with("data: [DONE]"));
        {
            let models = sim.state().models();
            let usage = models.usages().last().expect("the metered usage");
            assert_eq!(usage.route, Route::Metered, "the request was reserved against the wallet");
            assert!(usage.charged_micro > 0);
            assert!(usage.allowance_window_id.is_none());
            assert!(models.windows().is_empty(), "an above-ceiling model draws no allowance");
        }
        assert!(sim.state().ledger().balance(&wallet_id) < 1_000_000, "the wallet paid for the answer");
        assert!(sim.check_invariants().is_empty());
    }

    /// A chat body offering one tool, with the tool result as the last message when asked.
    fn tools_body(choice: &str, last_is_tool: bool) -> Value {
        let tools = json!([{
            "type": "function",
            "function": {"name": "buddy_state", "description": "state", "parameters": {"type": "object", "properties": {}}}
        }]);
        let mut messages = vec![json!({"role": "user", "content": "hi"})];
        if last_is_tool {
            messages.push(json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "buddy_state", "arguments": "{}"}}]
            }));
            messages.push(json!({"role": "tool", "content": "{}", "tool_call_id": "call_1"}));
        }
        json!({"model": METERED_MODEL, "messages": messages, "max_tokens": 100, "tools": tools, "tool_choice": choice, "stream": true})
    }

    fn stream_asks_for_a_tool(body: &str) -> bool {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .any(|chunk| chunk["choices"].as_array().is_some_and(|choices| choices.iter().any(|choice| choice["delta"].get("tool_calls").is_some())))
    }

    #[tokio::test]
    async fn a_model_can_be_made_to_call_tools_every_round() {
        let sim = start().await;
        let _wallet = top_up(&sim, 1_000_000);
        sim.control().always_call_tools(true).await.expect("always call tools");

        // A tool result would normally be answered with text; the setting keeps calling.
        let response = post_chat(&sim, Some(TOKEN), &tools_body("auto", true)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert!(stream_asks_for_a_tool(&response.text().await.expect("read the stream")), "the tool result does not stop the calls");

        // A request that forbids tools is still answered with text.
        let response = post_chat(&sim, Some(TOKEN), &tools_body("none", true)).await;
        let body = response.text().await.expect("read the stream");
        assert!(body.trim_end().ends_with("data: [DONE]"));
        assert!(!stream_asks_for_a_tool(&body), "a forbidden tool choice answers with text");

        // Turning it off restores the normal answer after a tool result.
        sim.control().always_call_tools(false).await.expect("stop always calling");
        let response = post_chat(&sim, Some(TOKEN), &tools_body("auto", true)).await;
        assert!(!stream_asks_for_a_tool(&response.text().await.expect("read the stream")));
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn dropping_the_sim_ends_an_open_stream() {
        let sim = start().await;
        let _wallet = top_up(&sim, 1_000_000);
        let state = Arc::clone(sim.state());
        sim.control().set_fault(Fault::Silence(Duration::from_secs(30))).await.expect("hold the stream");

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let mut chunks = response.bytes_stream();
        let first = chunks.next().await.expect("the keep-alive arrives").expect("the first chunk is readable");
        assert!(first.starts_with(b":"), "the gateway's keep-alive comment arrives first");

        drop(sim);
        assert!(state.is_stopped(), "the sim marked itself dead");
        let mut tail = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), chunks.next()).await {
                Ok(Some(Ok(bytes))) => tail.extend_from_slice(&bytes),
                Ok(Some(Err(_)) | None) => break,
                Err(_) => panic!("the killed sim's body did not close"),
            }
        }
        let text = String::from_utf8_lossy(&tail);
        assert!(!text.contains("[DONE]"), "a killed mock never finishes a stream: {text}");
    }

    #[tokio::test]
    async fn a_generation_record_can_report_a_cost_the_stream_did_not() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        sim.control().report_next_generation_cost(900).await.expect("arm the record's figure");

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let body = response.text().await.expect("read the stream");
        let streamed = usage_cost(&body).expect("the stream reports a cost");
        assert!((streamed - 0.000_006).abs() < 1e-12, "the stream reports the real charge: {streamed}");
        let generation_id = first_generation_id(&body);
        let (status, record) = get_json(&sim, Some(TOKEN), &format!("models/v1/generation?id={generation_id}")).await;
        assert_eq!(status, reqwest::StatusCode::OK);
        let reported = record["data"]["total_cost"].as_f64().expect("a cost");
        assert!((reported - 0.000_9).abs() < 1e-12, "the record reports the armed figure, not the stream's: {reported}");
        {
            let models = sim.state().models();
            let usage = models.usages().last().expect("the usage");
            assert_eq!(usage.charged_micro, 6, "the settlement keeps the real charge");
            assert_eq!(models.settlements().last().expect("the settlement").charged_micro, 6);
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6, "the wallet keeps the real charge");
        assert!(sim.check_invariants().is_empty());

        // One-shot: the next answer's record agrees with its stream again.
        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        let body = response.text().await.expect("read the second stream");
        let generation_id = first_generation_id(&body);
        let (_, record) = get_json(&sim, Some(TOKEN), &format!("models/v1/generation?id={generation_id}")).await;
        let reported = record["data"]["total_cost"].as_f64().expect("a cost");
        assert!((reported - 0.000_006).abs() < 1e-12, "the injection is one-shot: {reported}");
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_settlement_posts_a_balanced_journal_entry() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let _ = response.text().await.expect("read the stream");

        let journal_id = {
            let ledger = sim.state().ledger();
            let entries = ledger.journal_entries();
            assert_eq!(entries.len(), 1, "a metered answer posts one journal entry");
            let entry = &entries[0];
            let debit: i64 = entry.lines.iter().map(|line| line.debit_micro).sum();
            let credit: i64 = entry.lines.iter().map(|line| line.credit_micro).sum();
            assert_eq!(debit, credit, "SRV-11: the entry balances");
            assert_eq!(debit, 10, "wallet liability 6 and AI cost 4");
            assert_eq!(entry.source_type, "usage_event");
            assert_eq!(entry.kind, "usage_settlement");
            let wallet_transaction = ledger.entries().find(|transaction| transaction.kind == EntryKind::Usage).expect("the usage charge");
            assert_eq!(wallet_transaction.amount_micro, -6);
            assert_eq!(wallet_transaction.journal_entry_id.as_deref(), Some(entry.id.as_str()), "the wallet entry names its journal entry");
            entry.id.clone()
        };

        {
            let models = sim.state().models();
            let settlement = models.settlements().first().expect("the settlement");
            assert_eq!(settlement.journal_entry_id.as_deref(), Some(journal_id.as_str()), "the settlement names its journal entry");
            let components = models.cost_components();
            assert_eq!(components.len(), 2, "the provider reports input and output");
            let component_total: i64 = components.iter().map(|component| component.amount_micro).sum();
            assert_eq!(component_total, 4, "the components sum to the upstream cost");
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn an_upstream_failure_before_the_stream_releases_the_reservation() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        sim.control().fail_next_answer().await.expect("arm the pre-stream failure");

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        {
            let models = sim.state().models();
            let reservation = models.reservations().first().expect("the reservation was made");
            assert_eq!(reservation.state, ReservationState::Released, "the hold is released");
            assert!(reservation.ended_at.is_some());
            let usage = models.usages().first().expect("the usage was recorded");
            assert_eq!(usage.state, UsageState::Failed);
            assert!(models.settlements().is_empty(), "a released request has no settlement");
        }
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000, "nothing was charged");
        assert!(sim.state().ledger().journal_entries().is_empty(), "a released request posts no journal entry");
        assert!(sim.check_invariants().is_empty());

        let response = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK, "the failure is one-shot");
        let _ = response.text().await.expect("read the stream");
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn a_fragmented_tool_call_stays_within_the_priced_cap() {
        let sim = start().await;
        let wallet_id = top_up(&sim, 1_000_000);
        sim.control().set_fault(Fault::FragmentToolCalls(5)).await.expect("fragment the tool call");
        let body = json!({
            "model": METERED_MODEL,
            "messages": [{"role": "user", "content": "hello"}],
            "max_tokens": 2,
            "stream": true,
            "tools": [{"type": "function", "function": {"name": "buddy_state", "parameters": {"type": "object"}}}]
        });
        let response = post_chat(&sim, Some(TOKEN), &body).await;
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let text = response.text().await.expect("read the stream");
        let tool_frames = text.lines().filter(|line| line.starts_with("data: ") && line.contains("\"tool_calls\":[")).count();
        assert_eq!(tool_frames, 2, "the completion cap bounds the fragmented frames");

        let models = sim.state().models();
        let usage = models.usages().last().expect("the usage");
        assert_eq!(usage.completion_tokens, 2, "the provider bills no more tokens than max_tokens");
        let reservation = models.reservations().last().expect("the reservation");
        assert!(usage.charged_micro <= reservation.amount_micro, "the priced maximum covers the actual charge");
        assert_eq!(usage.charged_micro, 3);
        drop(models);
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 3);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn the_concurrency_limit_is_enforced_at_reservation() {
        let mut config = config();
        config.settings.max_concurrent_per_account = 1;
        let sim = Sim::start(config).await;
        sim.state().register_token(TOKEN, SimAccount::new(ACCOUNT, BUDDY));
        let wallet_id = top_up(&sim, 1_000_000);
        sim.control().set_fault(Fault::Silence(Duration::from_millis(300))).await.expect("hold the first answer");

        let first = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(first.status(), reqwest::StatusCode::OK);
        let second = post_chat(&sim, Some(TOKEN), &chat_body(METERED_MODEL, 100)).await;
        assert_eq!(second.status(), reqwest::StatusCode::TOO_MANY_REQUESTS, "the second concurrent answer is refused");
        assert!(second.headers().get("retry-after").is_some(), "the refusal carries Retry-After");

        drop(first);
        wait_for(|| sim.state().models().usages().first().is_some_and(|usage| usage.client_disconnected)).await;
        sim.state().reconcile_open_usage();
        assert_eq!(sim.state().ledger().balance(&wallet_id), 1_000_000 - 6, "one answer was served and charged");
        assert!(sim.check_invariants().is_empty());
    }

    #[test]
    fn a_failed_settlement_leaves_the_usage_open() {
        let mut book = ModelBook::default();
        let generation = GenerationRecord {
            id: "gen-test".to_owned(),
            requested_model: METERED_MODEL.to_owned(),
            served_model: METERED_MODEL.to_owned(),
            prompt_tokens: 0,
            completion_tokens: 4,
            upstream_cost_micro: 4,
            components: Vec::new(),
            finish_reason: "stop".to_owned(),
            cancelled: false,
            at: 1,
            reported_cost_micro: None,
        };
        book.generations.insert(generation.id.clone(), generation);
        book.usages.push(UsageEvent {
            id: "usage-1".to_owned(),
            generation_id: "gen-test".to_owned(),
            account_id: ACCOUNT.to_owned(),
            buddy_id: BUDDY.to_owned(),
            route: Route::Metered,
            requested_model: METERED_MODEL.to_owned(),
            served_model: None,
            operation: "chat".to_owned(),
            prompt_tokens: 0,
            completion_tokens: 0,
            upstream_cost_micro: 0,
            charged_micro: 0,
            state: UsageState::Open,
            reservation_id: "reservation-1".to_owned(),
            pass_period_id: None,
            allowance_window_id: None,
            client_disconnected: false,
            interrupted: false,
            created_at: 1,
            settled_at: None,
            cost_source: None,
            request_id: "request-1".to_owned(),
        });
        book.reservations.push(Reservation {
            id: "reservation-1".to_owned(),
            wallet_id: Some("missing-wallet".to_owned()),
            pass_period_id: None,
            allowance_window_id: None,
            account_id: ACCOUNT.to_owned(),
            buddy_id: BUDDY.to_owned(),
            route: Route::Metered,
            amount_micro: 143,
            state: ReservationState::Held,
            expires_at: 1_000,
            usage_event_id: Some("usage-1".to_owned()),
            ended_at: None,
            request_id: "request-1".to_owned(),
        });
        book.settlements.push(Settlement {
            id: "settlement-1".to_owned(),
            usage_event_id: "usage-1".to_owned(),
            reservation_id: "reservation-1".to_owned(),
            state: SettlementState::Pending,
            charged_micro: 0,
            released_micro: 0,
            settled_at: None,
            journal_entry_id: None,
        });

        let mut ledger = Ledger::new();
        let result = book.settle_usage(&mut ledger, "usage-1", 2, CostSource::Reconciled, 3_000, "usd");
        assert!(result.is_err(), "the failed money write is reported");
        assert_eq!(book.usages[0].state, UsageState::Open, "a failed settlement never pretends to have charged");
        assert_eq!(book.settlements[0].state, SettlementState::Pending);
        assert_eq!(book.reservations[0].state, ReservationState::Held);
        assert!(ledger.journal_entries().is_empty(), "no journal entry precedes a charge that cannot be posted");
    }
}
