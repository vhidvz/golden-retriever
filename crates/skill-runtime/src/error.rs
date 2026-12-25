//! Stable runtime failure codes.

use std::fmt;

/// Stable codes the runtime returns. Host-supplied fatal codes are passed through unchanged.
pub mod codes {
    pub const RUNTIME_IMPORT_REFUSED: &str = "runtime_import_refused";
    pub const PERMISSION_DENIED: &str = "permission_denied";
    pub const SKILL_TIMEOUT: &str = "skill_timeout";
    pub const FUEL_EXHAUSTED: &str = "fuel_exhausted";
    pub const MEMORY_LIMIT: &str = "memory_limit";
    pub const SKILL_CRASHED: &str = "skill_crashed";
    pub const SKILL_INVALID: &str = "skill_invalid";
    pub const OUTPUT_TOO_LARGE: &str = "output_too_large";
    pub const CALL_LIMIT: &str = "call_limit";
    pub const STOPPED_BY_PERSON: &str = "stopped_by_person";
    pub const INPUT_TOO_LARGE: &str = "input_too_large";
    pub const RUNTIME_UNAVAILABLE: &str = "runtime_unavailable";
}

/// A runtime failure carrying only a stable code, never guest text, paths or bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeError {
    code: String,
}

impl RuntimeError {
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }

    pub fn code(&self) -> &str {
        &self.code
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for RuntimeError {}
