//! The sim's in-memory wallet ledger, following the server design's data model.
//!
//! The ledger is append-only: a transaction is never edited or removed, and a correction is a
//! new transaction whose cause is the entry it corrects (SRV-2). Money is integer micro-units.
//! A cached balance exists only as a derived value and is checked against the entries, which
//! are the authority (SRV-1).

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The kind of a wallet transaction. The names follow the server design's activity kinds
/// where the two overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    TopUp,
    Usage,
    Refund,
    DisputeWithdrawn,
    DisputeReinstated,
    Adjustment,
    Expiry,
}

impl EntryKind {
    /// Kinds that may occur at most once per cause: a generation is charged once (SRV-3) and
    /// a purchase is fulfilled once (SRV-4).
    fn is_one_per_cause(self) -> bool {
        matches!(self, EntryKind::Usage | EntryKind::TopUp)
    }
}

/// What a wallet transaction is caused by. Every entry names one; an operator cause also
/// carries a reason (SRV-10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CauseType {
    Purchase,
    Generation,
    Event,
    Operator,
    Correction,
}

/// The wallet's state. The sim never closes a wallet yet; the field is in the data model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalletStatus {
    #[default]
    Active,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wallet {
    pub id: String,
    pub account_id: String,
    pub currency: String,
    pub status: WalletStatus,
}

/// One append-only movement of a wallet, with the columns of `wallet_transaction`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletTransaction {
    pub id: String,
    pub wallet_id: String,
    pub at: i64,
    /// Signed: a top-up is positive, a charge is negative.
    pub amount_micro: i64,
    pub kind: EntryKind,
    pub cause_type: CauseType,
    pub cause_id: String,
    pub idempotency_key: Option<String>,
    pub journal_entry_id: Option<String>,
    pub note: Option<String>,
}

/// One line of a double-entry journal entry, following the design's `journal_line` row: exactly
/// one side is non-zero, and the entry's debits equal its credits (SRV-11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalLine {
    pub id: String,
    pub entry_id: String,
    /// The journal account's code, such as `wallet_liability`, `revenue` or `ai_cost`.
    pub account: String,
    pub debit_micro: i64,
    pub credit_micro: i64,
    pub memo: String,
}

/// One append-only double-entry journal entry, following the design's `journal_entry` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalEntry {
    pub id: String,
    pub at: i64,
    pub kind: String,
    pub source_type: String,
    pub source_id: String,
    pub currency: String,
    pub description: String,
    pub correlation_id: String,
    pub reversed_by_id: Option<String>,
    pub lines: Vec<JournalLine>,
}

/// A transaction to append. The ledger assigns the id and the timestamp is the server's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posting {
    pub wallet_id: String,
    pub at: i64,
    pub amount_micro: i64,
    pub kind: EntryKind,
    pub cause_type: CauseType,
    pub cause_id: String,
    pub idempotency_key: Option<String>,
    pub journal_entry_id: Option<String>,
    pub note: Option<String>,
}

impl Posting {
    pub fn new(
        wallet_id: impl Into<String>,
        at: i64,
        amount_micro: i64,
        kind: EntryKind,
        cause_type: CauseType,
        cause_id: impl Into<String>,
    ) -> Posting {
        Posting {
            wallet_id: wallet_id.into(),
            at,
            amount_micro,
            kind,
            cause_type,
            cause_id: cause_id.into(),
            idempotency_key: None,
            journal_entry_id: None,
            note: None,
        }
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Posting {
        self.idempotency_key = Some(key.into());
        self
    }

    pub fn with_journal_entry(mut self, id: impl Into<String>) -> Posting {
        self.journal_entry_id = Some(id.into());
        self
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Posting {
        self.note = Some(note.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    #[error("wallet {0} does not exist in the sim ledger")]
    UnknownWallet(String),
    #[error("wallet transaction {0} does not exist in the sim ledger")]
    UnknownEntry(String),
    #[error("idempotency key {key} was reused with a different transaction")]
    IdempotencyConflict { key: String },
    #[error("cause {cause_id} was already recorded once for this kind")]
    DuplicateCause { cause_id: String },
    #[error("journal entry {entry_id} does not balance or has a malformed line")]
    UnbalancedJournal { entry_id: String },
}

/// One broken invariant, named by its SRV id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub invariant: &'static str,
    pub detail: String,
}

impl Violation {
    pub fn new(invariant: &'static str, detail: impl Into<String>) -> Violation {
        Violation { invariant, detail: detail.into() }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.invariant, self.detail)
    }
}

/// The in-memory wallet book.
#[derive(Debug, Default)]
pub struct Ledger {
    wallets: HashMap<String, Wallet>,
    entries: Vec<WalletTransaction>,
    /// A derived cache; the sum of the entries is the authority (SRV-1).
    balances: HashMap<String, i64>,
    /// The double-entry book: append-only entries, each balanced (SRV-11).
    journal: Vec<JournalEntry>,
}

impl Ledger {
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// Opens the account's wallet in a currency, or returns the one that already exists.
    pub fn open_wallet(&mut self, account_id: &str, currency: &str) -> Wallet {
        if let Some(wallet) = self.wallets.values().find(|w| w.account_id == account_id && w.currency == currency) {
            return wallet.clone();
        }
        let wallet =
            Wallet { id: Uuid::new_v4().to_string(), account_id: account_id.to_owned(), currency: currency.to_owned(), status: WalletStatus::Active };
        self.wallets.insert(wallet.id.clone(), wallet.clone());
        self.balances.insert(wallet.id.clone(), 0);
        wallet
    }

    pub fn wallet(&self, wallet_id: &str) -> Option<&Wallet> {
        self.wallets.get(wallet_id)
    }

    pub fn wallet_for(&self, account_id: &str) -> Option<&Wallet> {
        self.wallets.values().find(|w| w.account_id == account_id)
    }

    /// Appends a transaction. A repeated idempotency key or a repeated one-per-cause cause
    /// returns the stored entry; the same key with a different body is a conflict.
    pub fn post(&mut self, posting: Posting) -> Result<WalletTransaction, LedgerError> {
        if !self.wallets.contains_key(&posting.wallet_id) {
            return Err(LedgerError::UnknownWallet(posting.wallet_id.clone()));
        }
        if let Some(key) = &posting.idempotency_key
            && let Some(existing) =
                self.entries.iter().find(|e| e.wallet_id == posting.wallet_id && e.idempotency_key.as_deref() == Some(key.as_str()))
        {
            if same_request(existing, &posting) {
                return Ok(existing.clone());
            }
            return Err(LedgerError::IdempotencyConflict { key: key.clone() });
        }
        if posting.kind.is_one_per_cause()
            && let Some(existing) =
                self.entries.iter().find(|e| e.wallet_id == posting.wallet_id && e.kind == posting.kind && e.cause_id == posting.cause_id)
        {
            if same_request(existing, &posting) {
                return Ok(existing.clone());
            }
            return Err(LedgerError::DuplicateCause { cause_id: posting.cause_id.clone() });
        }
        Ok(self.append(posting))
    }

    /// Corrects an entry by appending a new one that names the original as its cause. The
    /// original is never edited (SRV-2).
    pub fn correct(&mut self, entry_id: &str, at: i64, amount_micro: i64, note: &str) -> Result<WalletTransaction, LedgerError> {
        let original = self.entries.iter().find(|e| e.id == entry_id).cloned().ok_or_else(|| LedgerError::UnknownEntry(entry_id.to_owned()))?;
        let posting = Posting {
            wallet_id: original.wallet_id,
            at,
            amount_micro,
            kind: EntryKind::Adjustment,
            cause_type: CauseType::Correction,
            cause_id: original.id,
            idempotency_key: None,
            journal_entry_id: None,
            note: Some(note.to_owned()),
        };
        Ok(self.append(posting))
    }

    pub fn entries(&self) -> impl Iterator<Item = &WalletTransaction> {
        self.entries.iter()
    }

    pub fn entries_for(&self, wallet_id: &str) -> impl Iterator<Item = &WalletTransaction> {
        self.entries.iter().filter(move |e| e.wallet_id == wallet_id)
    }

    pub fn entry(&self, id: &str) -> Option<&WalletTransaction> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Appends a journal entry. A repeated `(source_type, source_id, kind)` returns the stored
    /// entry, so a retried settlement never posts the same financial event twice (SRV-19). An
    /// entry whose debits and credits differ, or whose line carries both sides, is refused.
    pub fn post_journal(&mut self, entry: JournalEntry) -> Result<JournalEntry, LedgerError> {
        if let Some(existing) =
            self.journal.iter().find(|held| held.source_type == entry.source_type && held.source_id == entry.source_id && held.kind == entry.kind)
        {
            return Ok(existing.clone());
        }
        if !journal_balances(&entry) {
            return Err(LedgerError::UnbalancedJournal { entry_id: entry.id });
        }
        self.journal.push(entry.clone());
        Ok(entry)
    }

    pub fn journal_entries(&self) -> &[JournalEntry] {
        &self.journal
    }

    pub fn journal_entry(&self, id: &str) -> Option<&JournalEntry> {
        self.journal.iter().find(|entry| entry.id == id)
    }

    /// The wallet's balance: the sum of its transactions, never the cache (SRV-1).
    pub fn balance(&self, wallet_id: &str) -> i64 {
        self.entries.iter().filter(|e| e.wallet_id == wallet_id).map(|e| e.amount_micro).sum()
    }

    pub fn cached_balance(&self, wallet_id: &str) -> Option<i64> {
        self.balances.get(wallet_id).copied()
    }

    /// Checks the invariants this ledger can see: SRV-1, SRV-2, SRV-3, the wallet side of
    /// SRV-4, SRV-10 and SRV-11. Later tasks add the checks that need their own entities.
    pub fn check_invariants(&self) -> Vec<Violation> {
        let mut violations = Vec::new();

        // SRV-1: the derived balance equals the sum of the entries.
        for (wallet_id, cached) in &self.balances {
            let sum = self.balance(wallet_id);
            if sum != *cached {
                violations.push(Violation::new("SRV-1", format!("wallet {wallet_id}: cached balance {cached} is not the sum {sum}")));
            }
        }

        // SRV-2: every entry is identifiable once, and a correction names an existing entry.
        let mut ids = HashSet::new();
        for entry in &self.entries {
            if !ids.insert(entry.id.as_str()) {
                violations.push(Violation::new("SRV-2", format!("wallet transaction id {} appears twice", entry.id)));
            }
        }
        for entry in &self.entries {
            if entry.cause_type == CauseType::Correction && !ids.contains(entry.cause_id.as_str()) {
                violations.push(Violation::new("SRV-2", format!("correction {} names missing cause {}", entry.id, entry.cause_id)));
            }
        }

        // SRV-3: one usage wallet transaction per generation.
        let mut generations = HashSet::new();
        for entry in self.entries.iter().filter(|e| e.kind == EntryKind::Usage && e.cause_type == CauseType::Generation) {
            if !generations.insert(entry.cause_id.as_str()) {
                violations.push(Violation::new("SRV-3", format!("generation {} is charged more than once", entry.cause_id)));
            }
        }

        // SRV-4, wallet side: one top-up per purchase.
        let mut purchases = HashSet::new();
        for entry in self.entries.iter().filter(|e| e.kind == EntryKind::TopUp && e.cause_type == CauseType::Purchase) {
            if !purchases.insert(entry.cause_id.as_str()) {
                violations.push(Violation::new("SRV-4", format!("purchase {} is credited more than once", entry.cause_id)));
            }
        }

        // SRV-10: every entry traces to a cause, and an operator's action carries a reason.
        for entry in &self.entries {
            if entry.cause_id.trim().is_empty() {
                violations.push(Violation::new("SRV-10", format!("wallet transaction {} names no cause", entry.id)));
            }
            if entry.cause_type == CauseType::Operator && entry.note.as_deref().is_none_or(|note| note.trim().is_empty()) {
                violations.push(Violation::new("SRV-10", format!("operator transaction {} carries no reason", entry.id)));
            }
        }

        // SRV-11: every journal entry balances, and every line carries exactly one side.
        let mut journal_ids = HashSet::new();
        let mut line_ids = HashSet::new();
        for entry in &self.journal {
            if !journal_ids.insert(entry.id.as_str()) {
                violations.push(Violation::new("SRV-2", format!("journal entry id {} appears twice", entry.id)));
            }
            if entry.source_id.trim().is_empty() {
                violations.push(Violation::new("SRV-10", format!("journal entry {} names no source", entry.id)));
            }
            let mut debits = 0i64;
            let mut credits = 0i64;
            for line in &entry.lines {
                if !line_ids.insert(line.id.as_str()) {
                    violations.push(Violation::new("SRV-2", format!("journal line id {} appears twice", line.id)));
                }
                if line.debit_micro < 0 || line.credit_micro < 0 || (line.debit_micro == 0) == (line.credit_micro == 0) {
                    violations.push(Violation::new("SRV-11", format!("journal line {} carries two sides or none", line.id)));
                }
                debits = debits.saturating_add(line.debit_micro);
                credits = credits.saturating_add(line.credit_micro);
            }
            if debits != credits {
                violations.push(Violation::new("SRV-11", format!("journal entry {} debits {debits} but credits {credits}", entry.id)));
            }
        }

        violations
    }

    fn append(&mut self, posting: Posting) -> WalletTransaction {
        let entry = WalletTransaction {
            id: Uuid::new_v4().to_string(),
            wallet_id: posting.wallet_id,
            at: posting.at,
            amount_micro: posting.amount_micro,
            kind: posting.kind,
            cause_type: posting.cause_type,
            cause_id: posting.cause_id,
            idempotency_key: posting.idempotency_key,
            journal_entry_id: posting.journal_entry_id,
            note: posting.note,
        };
        *self.balances.get_mut(&entry.wallet_id).expect("the wallet was checked before appending") += entry.amount_micro;
        self.entries.push(entry.clone());
        entry
    }

    /// Appends without the uniqueness checks, so a test can prove the invariant checker
    /// catches a duplicate charge that bypassed them.
    #[cfg(test)]
    fn push_bypassing_dedupe(&mut self, posting: Posting) -> WalletTransaction {
        self.append(posting)
    }

    /// Appends a journal entry without the balance check, so a test can prove SRV-11 reports
    /// an entry that bypassed it.
    #[cfg(test)]
    fn push_journal_bypassing_validation(&mut self, entry: JournalEntry) {
        self.journal.push(entry);
    }
}

/// Whether an entry is a well-formed double-entry record: every line carries exactly one
/// side, and the debits equal the credits.
fn journal_balances(entry: &JournalEntry) -> bool {
    let mut debits = 0i64;
    let mut credits = 0i64;
    for line in &entry.lines {
        let one_side = line.debit_micro >= 0 && line.credit_micro >= 0 && ((line.debit_micro == 0) != (line.credit_micro == 0));
        if !one_side {
            return false;
        }
        debits = debits.saturating_add(line.debit_micro);
        credits = credits.saturating_add(line.credit_micro);
    }
    debits == credits
}

fn same_request(existing: &WalletTransaction, posting: &Posting) -> bool {
    existing.amount_micro == posting.amount_micro
        && existing.kind == posting.kind
        && existing.cause_type == posting.cause_type
        && existing.cause_id == posting.cause_id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posting(wallet: &Wallet, at: i64, amount_micro: i64, kind: EntryKind, cause_type: CauseType, cause_id: &str) -> Posting {
        Posting::new(&wallet.id, at, amount_micro, kind, cause_type, cause_id)
    }

    #[test]
    fn the_ledger_balance_is_the_sum_of_entries() {
        let mut ledger = Ledger::new();
        let wallet = ledger.open_wallet("account-1", "usd");
        ledger.post(posting(&wallet, 1_700_000_000, 5_000_000, EntryKind::TopUp, CauseType::Purchase, "purchase-1")).expect("top-up");
        ledger.post(posting(&wallet, 1_700_000_100, -1_250_000, EntryKind::Usage, CauseType::Generation, "gen-1")).expect("usage");
        ledger.post(posting(&wallet, 1_700_000_200, -250_000, EntryKind::Usage, CauseType::Generation, "gen-2")).expect("usage");

        let sum: i64 = ledger.entries_for(&wallet.id).map(|entry| entry.amount_micro).sum();
        assert_eq!(sum, 3_500_000);
        assert_eq!(ledger.balance(&wallet.id), sum, "the balance is the sum of the entries");
        assert!(ledger.check_invariants().is_empty(), "a consistent ledger reports no violations");
    }

    #[test]
    fn a_correction_is_a_new_entry() {
        let mut ledger = Ledger::new();
        let wallet = ledger.open_wallet("account-1", "usd");
        let original = ledger.post(posting(&wallet, 1_700_000_000, 5_000_000, EntryKind::TopUp, CauseType::Purchase, "purchase-1")).expect("top-up");
        let untouched = original.clone();

        let correction = ledger.correct(&original.id, 1_700_000_500, -1_000_000, "refund by support").expect("correction");

        assert_ne!(correction.id, original.id, "the correction has its own identity");
        assert_eq!(ledger.entry(&original.id), Some(&untouched), "the original entry is never edited");
        assert_eq!(correction.cause_type, CauseType::Correction);
        assert_eq!(correction.cause_id, original.id, "the correction names the entry it corrects");
        assert_eq!(ledger.entries_for(&wallet.id).count(), 2, "the correction is a new entry");
        assert_eq!(ledger.balance(&wallet.id), 4_000_000);
        assert!(ledger.check_invariants().is_empty());
    }

    #[test]
    fn invariant_checks_catch_a_double_charge() {
        let mut ledger = Ledger::new();
        let wallet = ledger.open_wallet("account-1", "usd");
        let charge = posting(&wallet, 1_700_000_000, -1_000_000, EntryKind::Usage, CauseType::Generation, "gen-1");
        ledger.post(charge.clone()).expect("first charge");
        ledger.push_bypassing_dedupe(charge);

        let violations = ledger.check_invariants();
        assert!(violations.iter().any(|violation| violation.invariant == "SRV-3"), "the duplicate generation charge is reported: {violations:?}");
    }

    fn journal_entry(id: &str, source_id: &str, lines: Vec<(&str, i64, i64)>) -> JournalEntry {
        JournalEntry {
            id: id.to_owned(),
            at: 1,
            kind: "usage_settlement".to_owned(),
            source_type: "usage_event".to_owned(),
            source_id: source_id.to_owned(),
            currency: "usd".to_owned(),
            description: "a test settlement".to_owned(),
            correlation_id: "gen-1".to_owned(),
            reversed_by_id: None,
            lines: lines
                .into_iter()
                .enumerate()
                .map(|(index, (account, debit_micro, credit_micro))| JournalLine {
                    id: format!("{id}-line-{index}"),
                    entry_id: id.to_owned(),
                    account: account.to_owned(),
                    debit_micro,
                    credit_micro,
                    memo: "test".to_owned(),
                })
                .collect(),
        }
    }

    #[test]
    fn a_balanced_journal_entry_is_posted_once() {
        let mut ledger = Ledger::new();
        let entry =
            journal_entry("journal-1", "usage-1", vec![("wallet_liability", 6, 0), ("revenue", 0, 6), ("ai_cost", 4, 0), ("supplier_credit", 0, 4)]);
        let posted = ledger.post_journal(entry.clone()).expect("a balanced entry");
        assert_eq!(posted.id, "journal-1");
        assert_eq!(ledger.journal_entries().len(), 1);

        let mut replay = entry.clone();
        replay.id = "journal-2".to_owned();
        let replayed = ledger.post_journal(replay).expect("a replay by source is idempotent");
        assert_eq!(replayed.id, "journal-1", "the first entry is returned, never a second");
        assert_eq!(ledger.journal_entries().len(), 1);
        assert!(ledger.check_invariants().is_empty());
    }

    #[test]
    fn an_unbalanced_journal_entry_is_refused() {
        let mut ledger = Ledger::new();
        let entry = journal_entry("journal-1", "usage-1", vec![("ai_cost", 4, 0), ("revenue", 0, 3)]);
        assert!(matches!(ledger.post_journal(entry), Err(LedgerError::UnbalancedJournal { .. })));
        assert!(ledger.journal_entries().is_empty());
    }

    #[test]
    fn invariant_checks_catch_an_unbalanced_journal_entry() {
        let mut ledger = Ledger::new();
        let entry = journal_entry("journal-1", "usage-1", vec![("ai_cost", 4, 0), ("revenue", 0, 3)]);
        ledger.push_journal_bypassing_validation(entry);

        let violations = ledger.check_invariants();
        assert!(violations.iter().any(|violation| violation.invariant == "SRV-11"), "the unbalanced entry is reported: {violations:?}");
    }
}
