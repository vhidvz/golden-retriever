//! The local record of remote model usage.
//!
//! One row per request round, written before the request is sent, so an answer that is
//! stopped, cut or lost to a crash still leaves a record (D-017, FR-PAY-5; the documents
//! live in the superrepo). Two facts are kept apart:
//!
//! - the **request state**: what happened to the answer ([`RequestState`]);
//! - the **settlement**: what is known about its cost ([`Settlement`]).
//!
//! The store never computes a balance and never grants access: the server is the authority
//! for both. It also holds no prompt and no answer — the schema has no column for words
//! (NFR-PRIV-1) — only identifiers, models, counts, integer micro-dollars and short states.
//!
//! This crate depends on no gateway and no model crate, so a route change cannot leak into
//! the record (D-017).

pub mod record;
pub mod store;

pub use record::{CheckResult, NewRecord, Observed, RequestState, Settlement, SpendWindow, UsageRecord, UsageRoute};
pub use store::{CHECK_DEADLINE_SECS, UsageError, UsageStore};
