//! Read-only tools about his own state (D-018, OQ-14), and the registry a turn is given.
//!
//! The scope is deliberately narrow: a tool may read what he is doing and how he is; it can
//! never make him do anything, and nothing about the person's work reaches a model.

pub mod buddy_state;

pub use buddy_state::BuddyState;

use crate::AppState;
use buddy_ai::ToolRegistry;
use std::sync::Arc;

/// The tools this version offers a model that supports them. An empty registry means the
/// model is asked without tools; the turn loop never invents one (D-018).
pub fn registry(state: &AppState) -> ToolRegistry {
    ToolRegistry::new(vec![Arc::new(BuddyState::new(Arc::clone(&state.life)))])
}
