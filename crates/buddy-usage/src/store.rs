//! The usage store: one versioned SQLite file, in WAL mode, with one row per request round.
//!
//! The record is written before the request is sent and closed when the answer ends, so a
//! stopped, cut or crashed answer still has a row to settle later. `GET generation?id=` is
//! checked on an absolute schedule from `ended_at` (the contract's 1, 5, 30 minutes, then
//! hourly up to 24 hours); the schedule survives a restart because it lives in the row.
//!
//! The file is replaceable without losing the rest of the app's data: it sits apart from his
//! life's database, and a damaged file is kept aside rather than deleted.

use crate::record::{CheckResult, NewRecord, Observed, RequestState, Settlement, SpendWindow, UsageRecord, UsageRoute};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// The schema version this build writes and reads; kept in `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 1;

/// The first settlement check is this long after the answer ended.
const FIRST_CHECK_AFTER: i64 = 60;
/// After the first and the second `NotYet`.
const SECOND_CHECK_AFTER: i64 = 300;
const THIRD_CHECK_AFTER: i64 = 1_800;
/// Every later check is this far from the previous one on the absolute schedule.
const HOURLY: i64 = 3_600;
/// The last possible check, in seconds after the answer ended. A `NotYet` at or after it
/// settles `Unavailable`. Shared with the app's reconciler so the two deadlines cannot drift.
pub const CHECK_DEADLINE_SECS: i64 = 86_400;
/// Settled records older than this are pruned at startup (400 days).
const KEEP_FOR: i64 = 400 * 86_400;

/// Schema v1: exactly the brief's columns, and no column that can hold words (NFR-PRIV-1).
const SCHEMA: &str = "
CREATE TABLE usage_record (
    id                  TEXT PRIMARY KEY,
    request_id          TEXT NOT NULL,
    round               INTEGER NOT NULL,
    route               TEXT NOT NULL,
    requested_model     TEXT NOT NULL,
    served_model        TEXT,
    generation_id       TEXT,
    accepted            INTEGER,
    started_at          INTEGER NOT NULL,
    ended_at            INTEGER,
    request_state       TEXT NOT NULL,
    finish_reason       TEXT,
    prompt_tokens       INTEGER,
    completion_tokens   INTEGER,
    reasoning_tokens    INTEGER,
    cached_tokens       INTEGER,
    reported_cost_micro INTEGER,
    server_cost_micro   INTEGER,
    settlement          TEXT NOT NULL,
    next_check_at       INTEGER,
    checks              INTEGER NOT NULL DEFAULT 0,
    UNIQUE (request_id, round)
);
CREATE INDEX usage_record_due ON usage_record (settlement, next_check_at);
CREATE INDEX usage_record_started ON usage_record (started_at);
";

/// Every column in schema order. One list keeps reads and the schema test honest.
const COLUMNS: &str = "
    id, request_id, round, route, requested_model, served_model, generation_id,
    accepted, started_at, ended_at, request_state, finish_reason,
    prompt_tokens, completion_tokens, reasoning_tokens, cached_tokens,
    reported_cost_micro, server_cost_micro, settlement, next_check_at, checks
";

/// Everything that can go wrong. A damaged or unreadable file is an error or a kept-aside
/// file, never a panic and never a silent overwrite.
#[derive(Debug, thiserror::Error)]
pub enum UsageError {
    #[error("usage store {path} was written by a newer build (schema {found}; this build knows {supported})")]
    NewerSchema { path: String, found: i64, supported: i64 },
    #[error("a usage record for request {request_id:?} round {round} already exists")]
    Duplicate { request_id: String, round: u32 },
    #[error("no usage record with id {0:?}")]
    NotFound(String),
    #[error("record {id:?} cannot be checked while its settlement is {settlement}")]
    NotCheckable { id: String, settlement: &'static str },
    #[error("a record cannot be closed into the open state")]
    CloseIntoOpen,
    #[error("column {column} holds {value:?}, which this build does not know")]
    UnknownValue { column: &'static str, value: String },
    #[error("a count in column {column} does not fit the store: {value}")]
    CountOutOfRange { column: &'static str, value: u64 },
    #[error("a stored count in column {column} is negative: {value}")]
    NegativeCount { column: &'static str, value: i64 },
    #[error("the usage store lock was poisoned by a panicking thread")]
    LockPoisoned,
    #[error("could not set aside the unreadable usage store {path}: {source}")]
    SetAside {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("usage store database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("usage store file error: {0}")]
    Io(#[from] std::io::Error),
}

/// The local usage store. Safe to share across threads: the connection lives behind a mutex,
/// so `&self` methods are enough for the Tauri commands of one app process.
pub struct UsageStore {
    conn: Mutex<Connection>,
}

impl fmt::Debug for UsageStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageStore").finish_non_exhaustive()
    }
}

// `AppState` shares the store across Tauri commands; compile this, not a runtime test.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<UsageStore>();
};

impl UsageStore {
    /// Opens (or creates) the store at `path`. WAL, synchronous=NORMAL, schema v1.
    ///
    /// A file this build cannot read is renamed `usage.unreadable-<unix seconds>.db` and a
    /// fresh store is created; it is never overwritten in place. If the rename itself fails,
    /// the error is returned instead of starting over on top of it.
    pub fn open(path: &Path) -> Result<UsageStore, UsageError> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        if path.exists() {
            // A locked file is not an unreadable one: only a damaged file is set aside.
            match check_health(path) {
                Health::Damaged => set_aside(path)?,
                Health::Ok | Health::Unknown => {}
            }
        }
        let conn = match Connection::open(path) {
            Ok(conn) => conn,
            Err(e) if retryable_sqlite(&e) => {
                retry_pause();
                Connection::open(path)?
            }
            Err(e) => return Err(e.into()),
        };
        Self::from_connection(conn, Some(path))
    }

    /// An in-memory store, for tests and for a run with no data directory. WAL is not
    /// available for `:memory:`; the pragma's "memory" answer is fine, not an error.
    pub fn open_in_memory() -> Result<UsageStore, UsageError> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn, None)
    }

    fn from_connection(conn: Connection, path: Option<&Path>) -> Result<UsageStore, UsageError> {
        // Read the version before touching the file: a store from a newer build is refused,
        // not modified.
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(UsageError::NewerSchema {
                path: path.map_or_else(|| "<memory>".to_owned(), |p| p.display().to_string()),
                found: version,
                supported: SCHEMA_VERSION,
            });
        }
        // WAL needs a file; `:memory:` answers "memory" and that is not an error.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        if version == 0 {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Persists a request round in `open` before it is sent, and returns the record's id.
    pub fn begin(&self, r: NewRecord) -> Result<String, UsageError> {
        let id = Uuid::new_v4().to_string();
        let settlement = match r.route {
            UsageRoute::Local => Settlement::NotApplicable,
            UsageRoute::TimePass | UsageRoute::Metered => Settlement::Pending,
        };
        let conn = self.conn()?;
        let result = conn.execute(
            "INSERT INTO usage_record (id, request_id, round, route, requested_model, started_at, request_state, settlement, checks)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, 0)",
            params![id, r.request_id, r.round, r.route.as_str(), r.requested_model, r.started_at, settlement.as_str()],
        );
        match result {
            Ok(_) => Ok(id),
            Err(error) if is_constraint_violation(&error) => Err(UsageError::Duplicate { request_id: r.request_id, round: r.round }),
            Err(error) => Err(error.into()),
        }
    }

    /// Merges what the stream made known. A `None` never clears a known value.
    pub fn observe(&self, id: &str, o: &Observed) -> Result<(), UsageError> {
        let prompt_tokens = count_to_db(o.prompt_tokens, "prompt_tokens")?;
        let completion_tokens = count_to_db(o.completion_tokens, "completion_tokens")?;
        let conn = self.conn()?;
        let changed = conn.execute(
            "UPDATE usage_record SET
                 accepted = CASE WHEN ?2 THEN 1 ELSE accepted END,
                 generation_id = COALESCE(?3, generation_id),
                 served_model = COALESCE(?4, served_model),
                 prompt_tokens = COALESCE(?5, prompt_tokens),
                 completion_tokens = COALESCE(?6, completion_tokens),
                 reported_cost_micro = COALESCE(?7, reported_cost_micro)
             WHERE id = ?1",
            params![id, o.accepted, o.generation_id, o.served_model, prompt_tokens, completion_tokens, o.reported_cost_micro],
        )?;
        if changed == 0 {
            return Err(UsageError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// Closes an open record with what happened, and settles what is known about its cost.
    /// A second close changes nothing.
    pub fn close(&self, id: &str, state: RequestState, finish_reason: Option<&str>, ended_at: i64) -> Result<(), UsageError> {
        if state == RequestState::Open {
            return Err(UsageError::CloseIntoOpen);
        }
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let existing = tx
            .query_row(
                "SELECT route, accepted, generation_id, reported_cost_micro, request_state
                 FROM usage_record WHERE id = ?1",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<bool>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((route, accepted, generation_id, reported_cost, request_state)) = existing else {
            return Err(UsageError::NotFound(id.to_owned()));
        };
        // State moves only from `open`; a second close changes nothing.
        if parse_request_state(request_state)? != RequestState::Open {
            return Ok(());
        }
        let (settlement, next_check_at) =
            settle_at_close(parse_route(route)?, accepted.unwrap_or(false), reported_cost.is_some(), generation_id.is_some(), ended_at);
        tx.execute(
            "UPDATE usage_record
             SET request_state = ?2, finish_reason = ?3, ended_at = ?4, settlement = ?5, next_check_at = ?6
             WHERE id = ?1 AND request_state = 'open'",
            params![id, state.as_str(), finish_reason, ended_at, settlement.as_str(), next_check_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Closes every record a previous run left `open` as `abandoned`, returning the count.
    pub fn abandon_open(&self, now: i64) -> Result<usize, UsageError> {
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let open = {
            let mut stmt = tx.prepare(
                "SELECT id, route, accepted, generation_id, reported_cost_micro
                 FROM usage_record WHERE request_state = 'open'",
            )?;
            let mut rows = stmt.query([])?;
            let mut open = Vec::new();
            while let Some(row) = rows.next()? {
                open.push((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<bool>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ));
            }
            open
        };
        let mut count = 0;
        for (id, route, accepted, generation_id, reported_cost) in open {
            let (settlement, next_check_at) =
                settle_at_close(parse_route(route)?, accepted.unwrap_or(false), reported_cost.is_some(), generation_id.is_some(), now);
            count += tx.execute(
                "UPDATE usage_record
                 SET request_state = 'abandoned', ended_at = ?2, settlement = ?3, next_check_at = ?4
                 WHERE id = ?1 AND request_state = 'open'",
                params![id, now, settlement.as_str(), next_check_at],
            )?;
        }
        tx.commit()?;
        Ok(count)
    }

    /// Records whose settlement needs a check now, oldest first, at most `limit`.
    pub fn due_for_check(&self, now: i64, limit: usize) -> Result<Vec<UsageRecord>, UsageError> {
        let conn = self.conn()?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM usage_record
             WHERE generation_id IS NOT NULL
               AND settlement IN ('reported', 'pending')
               AND (next_check_at <= ?1 OR ended_at > ?1)
             ORDER BY ended_at, id
             LIMIT ?2"
        ))?;
        let mut rows = stmt.query(params![now, limit])?;
        let mut due = Vec::new();
        while let Some(row) = rows.next()? {
            due.push(read_record(row)?);
        }
        Ok(due)
    }

    /// Records the answer to one settlement check. The schedule is absolute from `ended_at`.
    pub fn record_check(&self, id: &str, result: CheckResult, now: i64) -> Result<(), UsageError> {
        let conn = self.conn()?;
        let tx = conn.unchecked_transaction()?;
        let row = tx
            .query_row("SELECT ended_at, settlement, generation_id, checks FROM usage_record WHERE id = ?1", params![id], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, i64>(3)?))
            })
            .optional()?;
        let Some((ended_at, settlement, generation_id, checks)) = row else {
            return Err(UsageError::NotFound(id.to_owned()));
        };
        let settlement = parse_settlement(settlement)?;
        let Some(ended_at) = ended_at else {
            return Err(UsageError::NotCheckable { id: id.to_owned(), settlement: settlement.as_str() });
        };
        if generation_id.is_none() || !matches!(settlement, Settlement::Pending | Settlement::Reported) {
            return Err(UsageError::NotCheckable { id: id.to_owned(), settlement: settlement.as_str() });
        }

        match result {
            CheckResult::NotYet => {
                let checks = checks.saturating_add(1);
                let deadline = ended_at.saturating_add(CHECK_DEADLINE_SECS);
                if now >= deadline {
                    // The last possible check found nothing: give up on the figure (SC-29).
                    tx.execute(
                        "UPDATE usage_record SET settlement = 'unavailable', next_check_at = NULL, checks = ?2 WHERE id = ?1",
                        params![id, checks],
                    )?;
                } else {
                    let next_check_at = next_check_after(ended_at, checks);
                    tx.execute("UPDATE usage_record SET checks = ?2, next_check_at = ?3 WHERE id = ?1", params![id, checks, next_check_at])?;
                }
            }
            CheckResult::Found { server_cost_micro, served_model, prompt_tokens, completion_tokens, reasoning_tokens, cached_tokens } => {
                let prompt_tokens = count_to_db(prompt_tokens, "prompt_tokens")?;
                let completion_tokens = count_to_db(completion_tokens, "completion_tokens")?;
                let reasoning_tokens = count_to_db(reasoning_tokens, "reasoning_tokens")?;
                let cached_tokens = count_to_db(cached_tokens, "cached_tokens")?;
                // Both cost figures stay: the streamed one already in the row, the server's
                // beside it (SC-28). Missing server figures keep what is known.
                tx.execute(
                    "UPDATE usage_record SET
                         settlement = 'reconciled', next_check_at = NULL,
                         server_cost_micro = COALESCE(?2, server_cost_micro),
                         served_model = COALESCE(?3, served_model),
                         prompt_tokens = COALESCE(?4, prompt_tokens),
                         completion_tokens = COALESCE(?5, completion_tokens),
                         reasoning_tokens = COALESCE(?6, reasoning_tokens),
                         cached_tokens = COALESCE(?7, cached_tokens)
                     WHERE id = ?1",
                    params![id, server_cost_micro, served_model, prompt_tokens, completion_tokens, reasoning_tokens, cached_tokens],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The most recent records, newest first, optionally starting below a `(started_at, id)`
    /// cursor. The id breaks ties: rounds that share a second are never skipped.
    pub fn recent(&self, limit: usize, before_started_at: Option<i64>, before_id: Option<&str>) -> Result<Vec<UsageRecord>, UsageError> {
        let conn = self.conn()?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM usage_record
             WHERE (?1 IS NULL OR started_at < ?1 OR (started_at = ?1 AND id < ?2))
             ORDER BY started_at DESC, id DESC
             LIMIT ?3"
        ))?;
        let mut rows = stmt.query(params![before_started_at, before_id, limit])?;
        let mut recent = Vec::new();
        while let Some(row) = rows.next()? {
            recent.push(read_record(row)?);
        }
        Ok(recent)
    }

    /// What the metered rows started in `[from, until)` cost, in micro-dollars. The server's
    /// figure wins when known; a streamed figure is the fallback. An accepted row with neither
    /// figure yet counts in `unknown` so the interface can say the total may be a little higher,
    /// and a refused row with no figure is not charged. Local and time-pass rows are excluded.
    pub fn spent_between(&self, from: i64, until: i64) -> Result<SpendWindow, UsageError> {
        let conn = self.conn()?;
        let (spent, unknown): (i64, i64) = conn.query_row(
            "SELECT
                 COALESCE(SUM(CASE
                     WHEN COALESCE(server_cost_micro, reported_cost_micro) > 0
                     THEN COALESCE(server_cost_micro, reported_cost_micro) ELSE 0 END), 0),
                 COALESCE(SUM(CASE
                     WHEN accepted = 1 AND (COALESCE(server_cost_micro, reported_cost_micro) IS NULL
                          OR COALESCE(server_cost_micro, reported_cost_micro) < 0) THEN 1 ELSE 0 END), 0)
             FROM usage_record
             WHERE route = 'metered' AND started_at >= ?1 AND started_at < ?2",
            params![from, until],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(SpendWindow { spent_micro: spent, unknown: u32::try_from(unknown).unwrap_or(u32::MAX) })
    }

    /// Deletes settled records older than 400 days. Open and pending records are never deleted.
    pub fn prune(&self, now: i64) -> Result<usize, UsageError> {
        let conn = self.conn()?;
        let cutoff = now.saturating_sub(KEEP_FOR);
        Ok(conn.execute(
            "DELETE FROM usage_record
             WHERE started_at < ?1 AND request_state <> 'open' AND settlement <> 'pending'",
            params![cutoff],
        )?)
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, UsageError> {
        self.conn.lock().map_err(|_| UsageError::LockPoisoned)
    }
}

/// The settlement at close, exactly the brief's table. A local or never-accepted request is
/// not applicable; otherwise a reported figure settles `reported`, a generation id with no
/// figure is `pending` (checked later), and neither is `unavailable`.
fn settle_at_close(route: UsageRoute, accepted: bool, has_reported_cost: bool, has_generation: bool, ended_at: i64) -> (Settlement, Option<i64>) {
    if route == UsageRoute::Local || !accepted {
        return (Settlement::NotApplicable, None);
    }
    let settlement = if has_reported_cost {
        Settlement::Reported
    } else if has_generation {
        Settlement::Pending
    } else {
        Settlement::Unavailable
    };
    // Only a record with a generation id can be checked at `GET generation?id=`.
    let next_check_at = has_generation.then(|| ended_at.saturating_add(FIRST_CHECK_AFTER));
    (settlement, next_check_at)
}

/// The absolute schedule: 5 minutes after the first `NotYet`, 30 minutes after the second,
/// then hourly; never later than the 24-hour deadline. `checks` is the number including the
/// one just recorded.
fn next_check_after(ended_at: i64, checks: i64) -> i64 {
    let offset = match checks {
        0 | 1 => SECOND_CHECK_AFTER,
        2 => THIRD_CHECK_AFTER,
        _ => THIRD_CHECK_AFTER.saturating_add(checks.saturating_sub(2).saturating_mul(HOURLY)),
    };
    ended_at.saturating_add(offset).min(ended_at.saturating_add(CHECK_DEADLINE_SECS))
}

fn read_record(row: &Row<'_>) -> Result<UsageRecord, UsageError> {
    Ok(UsageRecord {
        id: row.get(0)?,
        request_id: row.get(1)?,
        round: row.get(2)?,
        route: parse_route(row.get(3)?)?,
        requested_model: row.get(4)?,
        served_model: row.get(5)?,
        generation_id: row.get(6)?,
        accepted: row.get::<_, Option<bool>>(7)?.unwrap_or(false),
        started_at: row.get(8)?,
        ended_at: row.get(9)?,
        request_state: parse_request_state(row.get(10)?)?,
        finish_reason: row.get(11)?,
        prompt_tokens: read_count(row, 12, "prompt_tokens")?,
        completion_tokens: read_count(row, 13, "completion_tokens")?,
        reasoning_tokens: read_count(row, 14, "reasoning_tokens")?,
        cached_tokens: read_count(row, 15, "cached_tokens")?,
        reported_cost_micro: row.get(16)?,
        server_cost_micro: row.get(17)?,
        settlement: parse_settlement(row.get(18)?)?,
        next_check_at: row.get(19)?,
        checks: row.get(20)?,
    })
}

fn read_count(row: &Row<'_>, index: usize, column: &'static str) -> Result<Option<u64>, UsageError> {
    match row.get::<_, Option<i64>>(index)? {
        Some(value) => u64::try_from(value).map(Some).map_err(|_| UsageError::NegativeCount { column, value }),
        None => Ok(None),
    }
}

fn count_to_db(value: Option<u64>, column: &'static str) -> Result<Option<i64>, UsageError> {
    value.map(|value| i64::try_from(value).map_err(|_| UsageError::CountOutOfRange { column, value })).transpose()
}

fn parse_route(value: String) -> Result<UsageRoute, UsageError> {
    match UsageRoute::from_db(&value) {
        Some(route) => Ok(route),
        None => Err(UsageError::UnknownValue { column: "route", value }),
    }
}

fn parse_request_state(value: String) -> Result<RequestState, UsageError> {
    match RequestState::from_db(&value) {
        Some(state) => Ok(state),
        None => Err(UsageError::UnknownValue { column: "request_state", value }),
    }
}

fn parse_settlement(value: String) -> Result<Settlement, UsageError> {
    match Settlement::from_db(&value) {
        Some(settlement) => Ok(settlement),
        None => Err(UsageError::UnknownValue { column: "settlement", value }),
    }
}

fn is_constraint_violation(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(details, _) if details.code == rusqlite::ErrorCode::ConstraintViolation)
}

const LOCK_RETRY_MS: u64 = 50;

fn retry_pause() {
    std::thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
}

fn transient_io(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(32) | Some(33))
}

fn retryable_sqlite(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(details, _) => matches!(
            details.code,
            rusqlite::ErrorCode::DatabaseBusy
                | rusqlite::ErrorCode::DatabaseLocked
                | rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::SystemIoFailure
        ),
        _ => false,
    }
}

fn damaged_sqlite(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(details, _)
            if matches!(details.code, rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    )
}

fn rename_with_retry(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if transient_io(&e) => {
            retry_pause();
            fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}

enum Health {
    Ok,
    Damaged,
    Unknown,
}

/// A locked file is `Unknown`, not damaged: it is never set aside on a transient error.
fn check_health(path: &Path) -> Health {
    for attempt in 0..2 {
        match Connection::open(path).and_then(|conn| conn.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))) {
            Ok(verdict) if verdict == "ok" => return Health::Ok,
            Ok(_) => return Health::Damaged,
            Err(e) if damaged_sqlite(&e) => return Health::Damaged,
            Err(e) if attempt == 0 && retryable_sqlite(&e) => retry_pause(),
            Err(_) => return Health::Unknown,
        }
    }
    Health::Unknown
}

/// Keeps the unreadable file exactly where the person can find it: beside the store, named
/// `usage.unreadable-<unix seconds>.db`. Failing to move it is an error, never an overwrite.
fn set_aside(path: &Path) -> Result<(), UsageError> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs());
    let aside = path.with_extension(format!("unreadable-{stamp}.db"));
    if aside.exists() {
        return Err(UsageError::SetAside {
            path: aside,
            source: std::io::Error::new(std::io::ErrorKind::AlreadyExists, "an unreadable store from the same second is already kept aside"),
        });
    }
    // The WAL, shared-memory and rollback-journal files all belong to the file being moved.
    // Move them before the database itself: if the move of the database is interrupted, no
    // stale journal is left where the fresh store will be created and could be replayed.
    let mut left_behind = Vec::new();
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = with_suffix(path, suffix);
        if sidecar.exists() && rename_with_retry(&sidecar, &with_suffix(&aside, suffix)).is_err() {
            left_behind.push(sidecar);
        }
    }
    rename_with_retry(path, &aside).map_err(|source| UsageError::SetAside { path: path.to_path_buf(), source })?;
    // The database is safely aside now; a sidecar that could not follow it must not stay
    // where SQLite could use it against a fresh store.
    for sidecar in left_behind {
        fs::remove_file(&sidecar).map_err(|source| UsageError::SetAside { path: sidecar, source })?;
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Observed;
    use rusqlite::Connection;
    use std::fs;

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("buddy-usage-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn db(&self) -> PathBuf {
            self.path.join("usage.db")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn begin(store: &UsageStore, request_id: &str, route: UsageRoute, started_at: i64) -> String {
        store.begin(NewRecord { request_id: request_id.to_owned(), round: 1, route, requested_model: "model-a".to_owned(), started_at }).unwrap()
    }

    fn accept_with_generation(store: &UsageStore, id: &str, generation: &str) {
        store.observe(id, &Observed { accepted: true, generation_id: Some(generation.to_owned()), ..Observed::default() }).unwrap();
    }

    /// Reads the record by id through the public surface.
    fn load(store: &UsageStore, id: &str) -> UsageRecord {
        store.recent(100, None, None).unwrap().into_iter().find(|r| r.id == id).unwrap_or_else(|| panic!("record {id} is missing"))
    }

    #[test]
    fn a_record_is_open_from_before_the_request_is_sent() {
        let store = UsageStore::open_in_memory().unwrap();
        let id = begin(&store, "req-1", UsageRoute::Metered, 1_000);

        let r = load(&store, &id);
        assert_eq!(r.request_state, RequestState::Open);
        assert_eq!(r.settlement, Settlement::Pending, "a remote record's cost is not settled yet");
        assert_eq!(r.request_id, "req-1");
        assert_eq!(r.round, 1);
        assert_eq!(r.route, UsageRoute::Metered);
        assert_eq!(r.requested_model, "model-a");
        assert_eq!(r.started_at, 1_000);
        assert!(!r.accepted);
        assert_eq!(r.generation_id, None);
        assert_eq!(r.served_model, None);
        assert_eq!(r.ended_at, None);
        assert_eq!(r.finish_reason, None);
        assert_eq!(r.prompt_tokens, None);
        assert_eq!(r.completion_tokens, None);
        assert_eq!(r.reasoning_tokens, None);
        assert_eq!(r.cached_tokens, None);
        assert_eq!(r.reported_cost_micro, None);
        assert_eq!(r.server_cost_micro, None);
        assert_eq!(r.next_check_at, None);
        assert_eq!(r.checks, 0);
        assert!(!id.is_empty(), "begin returns the record id");

        // One row per request round: the schema's unique pair is reported as a clear error.
        let duplicate = store.begin(NewRecord {
            request_id: "req-1".to_owned(),
            round: 1,
            route: UsageRoute::Metered,
            requested_model: "model-a".to_owned(),
            started_at: 1_000,
        });
        assert!(matches!(duplicate, Err(UsageError::Duplicate { .. })), "{duplicate:?}");
    }

    #[test]
    fn observations_merge_and_never_clear() {
        let store = UsageStore::open_in_memory().unwrap();
        let id = begin(&store, "req-1", UsageRoute::Metered, 10);

        store
            .observe(
                &id,
                &Observed {
                    accepted: true,
                    generation_id: Some("gen-1".to_owned()),
                    served_model: Some("served-a".to_owned()),
                    prompt_tokens: Some(11),
                    completion_tokens: Some(22),
                    reported_cost_micro: Some(300),
                },
            )
            .unwrap();

        // An observation with nothing in it changes nothing.
        store.observe(&id, &Observed::default()).unwrap();
        let r = load(&store, &id);
        assert!(r.accepted);
        assert_eq!(r.generation_id.as_deref(), Some("gen-1"));
        assert_eq!(r.served_model.as_deref(), Some("served-a"));
        assert_eq!(r.prompt_tokens, Some(11));
        assert_eq!(r.completion_tokens, Some(22));
        assert_eq!(r.reported_cost_micro, Some(300));

        // A later observation replaces what it carries and never clears the rest.
        store
            .observe(
                &id,
                &Observed {
                    accepted: false,
                    generation_id: None,
                    served_model: Some("served-b".to_owned()),
                    prompt_tokens: Some(12),
                    completion_tokens: None,
                    reported_cost_micro: Some(350),
                },
            )
            .unwrap();
        let r = load(&store, &id);
        assert!(r.accepted, "accepted is only ever set to true");
        assert_eq!(r.generation_id.as_deref(), Some("gen-1"), "a None never clears a known value");
        assert_eq!(r.served_model.as_deref(), Some("served-b"));
        assert_eq!(r.prompt_tokens, Some(12));
        assert_eq!(r.completion_tokens, Some(22), "a None never clears a known value");
        assert_eq!(r.reported_cost_micro, Some(350));
    }

    #[test]
    fn closing_twice_changes_nothing() {
        let store = UsageStore::open_in_memory().unwrap();
        let id = begin(&store, "req-1", UsageRoute::Metered, 10);
        accept_with_generation(&store, &id, "gen-1");

        store.close(&id, RequestState::Completed, Some("stop"), 100).unwrap();
        let first = load(&store, &id);
        assert_eq!(first.request_state, RequestState::Completed);
        assert_eq!(first.ended_at, Some(100));

        store.close(&id, RequestState::Stopped, None, 999).unwrap();
        let second = load(&store, &id);
        assert_eq!(first, second);
    }

    #[test]
    fn refused_and_local_records_are_not_applicable_and_never_due() {
        let store = UsageStore::open_in_memory().unwrap();

        let local = begin(&store, "local-1", UsageRoute::Local, 10);
        store.observe(&local, &Observed { accepted: true, ..Observed::default() }).unwrap();
        store.close(&local, RequestState::Completed, Some("stop"), 20).unwrap();
        let r = load(&store, &local);
        assert_eq!(r.settlement, Settlement::NotApplicable);
        assert_eq!(r.next_check_at, None);

        let refused = begin(&store, "refused-1", UsageRoute::Metered, 10);
        store.observe(&refused, &Observed { accepted: false, ..Observed::default() }).unwrap();
        store.close(&refused, RequestState::Failed, Some("refused"), 20).unwrap();
        let r = load(&store, &refused);
        assert_eq!(r.settlement, Settlement::NotApplicable, "a refusal before processing costs nothing (SRV-8)");
        assert_eq!(r.next_check_at, None);

        let no_generation = begin(&store, "no-gen-1", UsageRoute::TimePass, 10);
        store.observe(&no_generation, &Observed { accepted: true, ..Observed::default() }).unwrap();
        store.close(&no_generation, RequestState::Completed, None, 20).unwrap();
        assert_eq!(load(&store, &no_generation).settlement, Settlement::Unavailable);

        assert!(store.due_for_check(10_000_000, 10).unwrap().is_empty());

        // A local record whose clock made it end in the future is still never due.
        let future_local = begin(&store, "local-2", UsageRoute::Local, 5);
        store.close(&future_local, RequestState::Completed, None, 10_000_001).unwrap();
        assert!(store.due_for_check(10_000_000, 10).unwrap().is_empty());
    }

    #[test]
    fn open_records_become_abandoned_at_startup() {
        let store = UsageStore::open_in_memory().unwrap();
        let open_local = begin(&store, "open-local", UsageRoute::Local, 100);
        let open_remote = begin(&store, "open-remote", UsageRoute::Metered, 100);
        let open_generation = begin(&store, "open-generation", UsageRoute::Metered, 100);
        accept_with_generation(&store, &open_generation, "gen-open");
        let open_reported = begin(&store, "open-reported", UsageRoute::TimePass, 100);
        store.observe(&open_reported, &Observed { accepted: true, reported_cost_micro: Some(420), ..Observed::default() }).unwrap();
        let closed = begin(&store, "closed", UsageRoute::Metered, 100);
        accept_with_generation(&store, &closed, "gen-closed");
        store.close(&closed, RequestState::Completed, Some("stop"), 150).unwrap();

        assert_eq!(store.abandon_open(1_000).unwrap(), 4);

        let r = load(&store, &open_local);
        assert_eq!(r.request_state, RequestState::Abandoned);
        assert_eq!(r.ended_at, Some(1_000));
        assert_eq!(r.settlement, Settlement::NotApplicable);
        let r = load(&store, &open_remote);
        assert_eq!(r.request_state, RequestState::Abandoned);
        assert_eq!(r.ended_at, Some(1_000));
        assert_eq!(r.settlement, Settlement::NotApplicable, "never accepted");
        let r = load(&store, &open_generation);
        assert_eq!(r.request_state, RequestState::Abandoned);
        assert_eq!(r.ended_at, Some(1_000));
        assert_eq!(r.settlement, Settlement::Pending, "an accepted round with a generation id stays checkable");
        assert_eq!(r.next_check_at, Some(1_060), "the check schedule starts from the abandonment time");
        let r = load(&store, &open_reported);
        assert_eq!(r.request_state, RequestState::Abandoned);
        assert_eq!(r.ended_at, Some(1_000));
        assert_eq!(r.settlement, Settlement::Reported, "a reported cost survives abandonment");
        assert_eq!(r.next_check_at, None, "there is no generation id to check");
        assert_eq!(load(&store, &closed).request_state, RequestState::Completed);
        assert_eq!(store.abandon_open(2_000).unwrap(), 0);
    }

    #[test]
    fn the_check_schedule_is_1_5_30_minutes_then_hourly_until_a_day() {
        let store = UsageStore::open_in_memory().unwrap();
        let ended = 1_000_000;
        let id = begin(&store, "req-1", UsageRoute::Metered, ended - 5);
        accept_with_generation(&store, &id, "gen-1");
        store.close(&id, RequestState::Completed, Some("stop"), ended).unwrap();

        let r = load(&store, &id);
        assert_eq!(r.settlement, Settlement::Pending);
        assert_eq!(r.next_check_at, Some(ended + 60), "the first check is a minute after the end");
        assert_eq!(r.checks, 0);
        assert!(store.due_for_check(ended + 59, 10).unwrap().is_empty());
        assert_eq!(store.due_for_check(ended + 60, 0).unwrap().len(), 0, "limit 0 is honoured");
        assert_eq!(store.due_for_check(ended + 60, 10).unwrap().len(), 1);

        store.record_check(&id, CheckResult::NotYet, ended + 60).unwrap();
        let r = load(&store, &id);
        assert_eq!(r.checks, 1);
        assert_eq!(r.next_check_at, Some(ended + 300), "5 minutes after the end");
        store.record_check(&id, CheckResult::NotYet, ended + 300).unwrap();
        assert_eq!(load(&store, &id).next_check_at, Some(ended + 1_800), "30 minutes after the end");
        store.record_check(&id, CheckResult::NotYet, ended + 1_800).unwrap();
        assert_eq!(load(&store, &id).next_check_at, Some(ended + 5_400), "hourly from then on");

        // Keep checking on the absolute schedule until the cap puts the next check at the
        // 24-hour deadline.
        let mut checks = 3_u32;
        let mut at = ended + 5_400;
        loop {
            store.record_check(&id, CheckResult::NotYet, at).unwrap();
            checks += 1;
            let expected = (ended + 1_800 + i64::from(checks - 2) * 3_600).min(ended + 86_400);
            let r = load(&store, &id);
            assert_eq!(r.checks, checks);
            assert_eq!(r.next_check_at, Some(expected), "after check {checks}");
            if expected == ended + 86_400 {
                break;
            }
            at = expected;
        }

        // The check at the deadline is the last: the next `NotYet` gives up (SC-29).
        store.record_check(&id, CheckResult::NotYet, ended + 86_400).unwrap();
        let r = load(&store, &id);
        assert_eq!(r.settlement, Settlement::Unavailable);
        assert_eq!(r.next_check_at, None);
        assert!(store.due_for_check(ended + 86_401, 10).unwrap().is_empty());
    }

    #[test]
    fn a_found_generation_reconciles_and_keeps_both_figures() {
        let store = UsageStore::open_in_memory().unwrap();
        let ended = 2_000_000;
        let id = begin(&store, "req-1", UsageRoute::TimePass, ended - 5);
        store
            .observe(
                &id,
                &Observed {
                    accepted: true,
                    generation_id: Some("gen-1".to_owned()),
                    served_model: Some("streamed-model".to_owned()),
                    prompt_tokens: Some(10),
                    completion_tokens: Some(20),
                    reported_cost_micro: Some(500),
                },
            )
            .unwrap();
        store.close(&id, RequestState::Completed, Some("stop"), ended).unwrap();
        let r = load(&store, &id);
        assert_eq!(r.settlement, Settlement::Reported);
        assert_eq!(r.next_check_at, Some(ended + 60), "a reported figure is still checked");

        store
            .record_check(
                &id,
                CheckResult::Found {
                    server_cost_micro: Some(700),
                    served_model: Some("server-model".to_owned()),
                    prompt_tokens: Some(11),
                    completion_tokens: Some(22),
                    reasoning_tokens: Some(3),
                    cached_tokens: Some(4),
                },
                ended + 60,
            )
            .unwrap();

        let r = load(&store, &id);
        assert_eq!(r.settlement, Settlement::Reconciled);
        assert_eq!(r.next_check_at, None);
        assert_eq!(r.reported_cost_micro, Some(500), "the streamed figure is kept");
        assert_eq!(r.server_cost_micro, Some(700), "the server's figure is kept beside it (SC-28)");
        assert_eq!(r.served_model.as_deref(), Some("server-model"));
        assert_eq!(r.prompt_tokens, Some(11));
        assert_eq!(r.completion_tokens, Some(22));
        assert_eq!(r.reasoning_tokens, Some(3));
        assert_eq!(r.cached_tokens, Some(4));
        assert!(store.due_for_check(ended + 100_000, 10).unwrap().is_empty());
    }

    #[test]
    fn a_clock_set_back_makes_checks_due_not_lost() {
        let store = UsageStore::open_in_memory().unwrap();
        let ended = 5_000_000;
        let id = begin(&store, "req-1", UsageRoute::Metered, ended - 60);
        accept_with_generation(&store, &id, "gen-1");
        store.close(&id, RequestState::Completed, Some("stop"), ended).unwrap();

        // The clock now reads earlier than the recorded end: the record is still returned.
        let now = ended - 1_000;
        let due = store.due_for_check(now, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, id);

        // The next check comes from `ended_at`, never from `now`.
        store.record_check(&id, CheckResult::NotYet, now).unwrap();
        assert_eq!(load(&store, &id).next_check_at, Some(ended + 300));
    }

    #[test]
    fn an_unreadable_store_is_kept_aside_and_a_new_one_opens() {
        let dir = TempDir::new();
        let path = dir.db();
        fs::write(&path, b"this is not a usage store").unwrap();

        let store = UsageStore::open(&path).unwrap();
        let journal: String = store.conn().unwrap().pragma_query_value(None, "journal_mode", |row| row.get(0)).unwrap();
        assert_eq!(journal, "wal", "a file-backed store runs in WAL mode");
        let synchronous: i64 = store.conn().unwrap().pragma_query_value(None, "synchronous", |row| row.get(0)).unwrap();
        assert_eq!(synchronous, 1, "synchronous=NORMAL");
        let id = begin(&store, "req-1", UsageRoute::Local, 10);
        assert_eq!(load(&store, &id).request_state, RequestState::Open);

        let names: Vec<String> = fs::read_dir(&dir.path).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(
            names.iter().any(|name| name.starts_with("usage.unreadable-") && name.ends_with(".db")),
            "the unreadable file must be kept aside, found {names:?}"
        );
        drop(store);
    }

    #[test]
    fn a_stale_journal_is_moved_or_removed_and_a_fresh_store_opens() {
        // End to end: the readability probe may consume an invalid journal itself. Whatever
        // happens, no journal may be left beside the fresh store.
        let dir = TempDir::new();
        let path = dir.db();
        fs::write(&path, b"this is not a usage store").unwrap();
        let journal = dir.path.join("usage.db-journal");
        fs::write(&journal, b"a stale rollback journal").unwrap();
        let store = UsageStore::open(&path).unwrap();
        assert!(!journal.exists(), "a stale journal must not stay beside the fresh store");
        let id = begin(&store, "req-1", UsageRoute::Local, 10);
        assert_eq!(load(&store, &id).request_state, RequestState::Open);
        drop(store);

        // The sweep itself: a journal still present when the file is set aside is moved
        // beside the kept-aside store before the database is renamed.
        let dir = TempDir::new();
        let path = dir.db();
        fs::write(&path, b"this is not a usage store").unwrap();
        let journal = dir.path.join("usage.db-journal");
        fs::write(&journal, b"a stale rollback journal").unwrap();
        set_aside(&path).unwrap();
        assert!(!journal.exists(), "the journal is moved away from the store path");
        let names: Vec<String> = fs::read_dir(&dir.path).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(
            names.iter().any(|name| name.starts_with("usage.unreadable-") && name.ends_with(".db-journal")),
            "the journal is kept beside the unreadable store, found {names:?}"
        );
        let store = UsageStore::open(&path).unwrap();
        let id = begin(&store, "req-2", UsageRoute::Local, 10);
        assert_eq!(load(&store, &id).request_state, RequestState::Open);
        drop(store);
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let dir = TempDir::new();
        let path = dir.db();
        {
            let raw = Connection::open(&path).unwrap();
            raw.pragma_update(None, "user_version", 2).unwrap();
        }
        let err = UsageStore::open(&path).unwrap_err();
        assert!(matches!(err, UsageError::NewerSchema { found: 2, supported: 1, .. }), "{err}");
    }

    #[test]
    fn settled_records_older_than_400_days_are_pruned_open_and_pending_never() {
        let store = UsageStore::open_in_memory().unwrap();
        let now = 2_000_000_000;
        let day = 86_400;
        let old = now - 401 * day;

        let settled_old = begin(&store, "settled-old", UsageRoute::Local, old);
        store.close(&settled_old, RequestState::Completed, None, old + 10).unwrap();

        let reported_old = begin(&store, "reported-old", UsageRoute::Metered, old);
        store
            .observe(
                &reported_old,
                &Observed { accepted: true, generation_id: Some("gen-old".to_owned()), reported_cost_micro: Some(9), ..Observed::default() },
            )
            .unwrap();
        store.close(&reported_old, RequestState::Completed, None, old + 10).unwrap();

        let pending_old = begin(&store, "pending-old", UsageRoute::Metered, old);
        accept_with_generation(&store, &pending_old, "gen-pending");
        store.close(&pending_old, RequestState::Completed, None, old + 10).unwrap();

        let open_old = begin(&store, "open-old", UsageRoute::Local, old);

        let recent = begin(&store, "recent", UsageRoute::Local, now - 10);
        store.close(&recent, RequestState::Completed, None, now - 5).unwrap();

        assert_eq!(store.prune(now).unwrap(), 2);
        assert_eq!(load(&store, &open_old).request_state, RequestState::Open, "an open record survives any age");
        let left: Vec<String> = store.recent(10, None, None).unwrap().into_iter().map(|r| r.request_id).collect();
        assert_eq!(left.len(), 3);
        assert!(left.contains(&"pending-old".to_owned()));
        assert!(left.contains(&"open-old".to_owned()));
        assert!(left.contains(&"recent".to_owned()));

        let newest = store.recent(1, None, None).unwrap();
        assert_eq!(newest[0].request_id, "recent", "recent is newest first");
        let older = store.recent(10, Some(now - 10), None).unwrap();
        assert!(older.iter().all(|r| r.request_id != "recent"), "the cursor reads older records");
        assert_eq!(older.len(), 2, "the two old survivors are behind the cursor");
    }

    /// A cursor over rounds that share a second resolves the tie by id, so paging never
    /// silently skips a record (T1.8; the T1.3 ledger parked this).
    #[test]
    fn a_cursor_over_the_same_second_returns_ties_without_skipping() {
        let store = UsageStore::open_in_memory().unwrap();
        let when = 2_000_000_000_i64;
        let tied: Vec<String> = (0..3).map(|index| begin(&store, &format!("tie-{index}"), UsageRoute::Local, when)).collect();
        let older = begin(&store, "older", UsageRoute::Local, when - 1);
        let all: Vec<String> = store.recent(10, None, None).unwrap().into_iter().map(|record| record.id).collect();

        let first = store.recent(2, None, None).unwrap();
        assert_eq!(first.len(), 2, "the first page holds two of the three tied records");
        assert!(first.iter().all(|record| record.started_at == when), "both are from the tied second");
        let last = first.last().expect("a last record on the page");

        let second = store.recent(10, Some(last.started_at), Some(&last.id)).unwrap();
        assert_eq!(second.iter().filter(|record| record.started_at == when).count(), 1, "the remaining tie is on the next page");
        assert!(second.iter().any(|record| record.id == older), "and the older record follows it");

        let mut seen: Vec<String> = first.iter().map(|record| record.id.clone()).collect();
        seen.extend(second.iter().map(|record| record.id.clone()));
        seen.sort_unstable();
        let mut expected = all;
        expected.sort_unstable();
        assert_eq!(seen, expected, "every record appears once; none is skipped");
        assert_eq!(tied.len(), 3);
    }

    #[test]
    fn a_transient_lock_is_not_damage() {
        assert!(transient_io(&io::Error::from_raw_os_error(32)), "a Windows sharing violation");
        assert!(transient_io(&io::Error::from_raw_os_error(33)), "a Windows lock violation");
        assert!(!transient_io(&io::Error::from(io::ErrorKind::NotFound)), "a missing file is not a lock");
        let locked = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error { code: rusqlite::ErrorCode::CannotOpen, extended_code: 14 }, None);
        assert!(retryable_sqlite(&locked));
        assert!(!damaged_sqlite(&locked), "a locked store is not corrupt");
    }

    #[test]
    fn a_healthy_store_is_healthy() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("buddy-usage-health-{}-{stamp}.db", std::process::id()));
        {
            let _store = UsageStore::open(&path).unwrap();
        }
        assert!(matches!(check_health(&path), Health::Ok));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn the_schema_has_no_column_for_words() {
        let store = UsageStore::open_in_memory().unwrap();
        let conn = store.conn().unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(usage_record)").unwrap();
        let columns: Vec<String> = stmt.query_map([], |row| row.get(1)).unwrap().map(Result::unwrap).collect();
        assert_eq!(
            columns,
            [
                "id",
                "request_id",
                "round",
                "route",
                "requested_model",
                "served_model",
                "generation_id",
                "accepted",
                "started_at",
                "ended_at",
                "request_state",
                "finish_reason",
                "prompt_tokens",
                "completion_tokens",
                "reasoning_tokens",
                "cached_tokens",
                "reported_cost_micro",
                "server_cost_micro",
                "settlement",
                "next_check_at",
                "checks",
            ],
            "schema v1 is exactly these columns, so no column can hold a prompt or an answer (NFR-PRIV-1)"
        );
    }
    #[test]
    fn spent_between_counts_metered_rows_by_server_then_reported_and_marks_unknowns() {
        let store = UsageStore::open_in_memory().unwrap();
        let window = 10_000..20_000;
        // Outside the window, and the two free/paid routes: never part of credit spend.
        let early = begin(&store, "early", UsageRoute::Metered, window.start - 1);
        store.observe(&early, &Observed { accepted: true, reported_cost_micro: Some(9_999), ..Observed::default() }).unwrap();
        let late = begin(&store, "late", UsageRoute::Metered, window.end);
        store.observe(&late, &Observed { accepted: true, reported_cost_micro: Some(9_999), ..Observed::default() }).unwrap();
        let local = begin(&store, "local", UsageRoute::Local, window.start + 1);
        store.observe(&local, &Observed { accepted: false, reported_cost_micro: Some(5_000), ..Observed::default() }).unwrap();
        let pass = begin(&store, "pass", UsageRoute::TimePass, window.start + 1);
        store.observe(&pass, &Observed { accepted: true, reported_cost_micro: Some(5_000), ..Observed::default() }).unwrap();

        // Metered in the window: the server figure wins over the streamed one.
        let reconciled = begin(&store, "reconciled", UsageRoute::Metered, window.start);
        accept_with_generation(&store, &reconciled, "gen-r");
        store.observe(&reconciled, &Observed { reported_cost_micro: Some(100), ..Observed::default() }).unwrap();
        store.close(&reconciled, RequestState::Completed, None, window.start + 40).unwrap();
        store
            .record_check(
                &reconciled,
                CheckResult::Found {
                    server_cost_micro: Some(120),
                    served_model: None,
                    prompt_tokens: None,
                    completion_tokens: None,
                    reasoning_tokens: None,
                    cached_tokens: None,
                },
                window.start + 50,
            )
            .unwrap();
        // Reported only: counted at the reported figure.
        let reported = begin(&store, "reported", UsageRoute::Metered, window.start + 1);
        store.observe(&reported, &Observed { accepted: true, reported_cost_micro: Some(50), ..Observed::default() }).unwrap();
        // Accepted with a generation but no figure: unknown.
        let pending = begin(&store, "pending", UsageRoute::Metered, window.start + 2);
        accept_with_generation(&store, &pending, "gen-p");
        // Accepted with no figure and no generation: unknown once closed.
        let unavailable = begin(&store, "unavailable", UsageRoute::Metered, window.start + 3);
        store.observe(&unavailable, &Observed { accepted: true, ..Observed::default() }).unwrap();
        store.close(&unavailable, RequestState::Completed, None, window.start + 43).unwrap();
        // Refused before processing: no figure and not unknown.
        let refused = begin(&store, "refused", UsageRoute::Metered, window.start + 4);
        store.close(&refused, RequestState::Failed, None, window.start + 44).unwrap();
        // Reconciled with no cost figure from either side: still unknown, never $0 known.
        let reconciled_empty = begin(&store, "reconciled-empty", UsageRoute::Metered, window.start + 5);
        accept_with_generation(&store, &reconciled_empty, "gen-e");
        store.close(&reconciled_empty, RequestState::Completed, None, window.start + 45).unwrap();
        store
            .record_check(
                &reconciled_empty,
                CheckResult::Found {
                    server_cost_micro: None,
                    served_model: None,
                    prompt_tokens: Some(10),
                    completion_tokens: Some(5),
                    reasoning_tokens: None,
                    cached_tokens: None,
                },
                window.start + 46,
            )
            .unwrap();
        // A negative streamed sentinel is unknown, never a subtraction from spend.
        let negative = begin(&store, "negative", UsageRoute::Metered, window.start + 6);
        store.observe(&negative, &Observed { accepted: true, reported_cost_micro: Some(-1), ..Observed::default() }).unwrap();
        store.close(&negative, RequestState::Completed, None, window.start + 46).unwrap();

        let spend = store.spent_between(window.start, window.end).unwrap();
        assert_eq!(spend.spent_micro, 170, "120 from the server + 50 reported; unknown rows add nothing");
        assert_eq!(spend.unknown, 4, "pending, accepted-without-figure, reconciled-without-cost and negative");
        assert_eq!(store.spent_between(window.end, window.end + 1).unwrap().spent_micro, 9_999, "the other window's row is seen there");
    }
}
