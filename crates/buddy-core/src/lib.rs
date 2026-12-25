//! Buddy's brain: who he is, how time passes for him, and what gets remembered.
//!
//! Nothing here knows about windows, GPUs, operating systems or language models. The
//! application host drives `Sim` with wall-clock time and persists it through `Store`; a
//! renderer only ever sees the `StateMsg` snapshots. Where files live is the host's
//! decision, so this crate takes paths and never derives them.
//!
//! Ported unchanged in behaviour from the previous, Linux-only Golden Retriever project at its
//! commit d71679f; that history is not part of this repository.

pub mod behavior;
pub mod language;
pub mod learning;
pub mod model;
pub mod mood;
pub mod needs;
pub mod notices;
pub mod patterns;
pub mod perception;
pub mod personality;
pub mod proto;
pub mod reflection;
pub mod rng;
pub mod signals;
pub mod sim;
pub mod simulate;
pub mod store;
pub mod training;
pub mod workflow;

pub use behavior::Record;
pub use language::Heard;
pub use model::{Activity, Body, Identity, Life, Settings, Stage};
pub use perception::{Senses, Stimulus};
pub use proto::{ClientMsg, ServerMsg, StateMsg};
pub use signals::{ActionSafety, CoarseStep, FileOpKind, LearnedShape, SignalPatterns};
pub use sim::{Answer, Command, JournalEntry, Mind, Output, Sim};
pub use store::Store;
