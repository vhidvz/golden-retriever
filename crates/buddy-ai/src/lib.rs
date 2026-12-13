//! How Buddy reaches a language model, whichever way it runs.
//!
//! Three routes, one vocabulary:
//!
//! | Route | Where the model runs | Who pays | Gate |
//! |---|---|---|---|
//! | [`Route::Local`] | the local runtime on this computer | nobody | the runtime is running |
//! | [`Route::TimePass`] | cloud models, through the model gateway | a time pass | an active pass |
//! | [`Route::Metered`] | other providers, through the model gateway | credits | a positive balance |
//!
//! The local route is free forever and is never gated by anything account-related: no
//! sign-in, pass or balance can make it unavailable ([`access`] tests this). Buddy's own life
//! never depends on any route; a model is a helper that can be absent.

pub mod access;
pub mod events;
pub mod local;
pub mod ndjson;
pub mod tools;
pub mod turn;

pub use access::{AccessInputs, Availability, Blocker, GatewayState, LocalState, Route, SignInState, availability};
pub use events::{FailureCode, ModelEvent};
pub use local::{LocalDriver, LocalError, LocalModel, LocalRuntime, to_local_messages};
pub use tools::{ToolError, ToolHandler, ToolRegistry, ToolSpec};
pub use turn::{GatewayDriver, Limits, RoundDriver, RoundError, RoundOutcome, RoundRequest, TurnOutcome, run_turn};
