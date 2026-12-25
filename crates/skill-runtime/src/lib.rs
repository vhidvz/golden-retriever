//! Executable marketplace skill runtime (phase 3).
//!
//! Runs a signed version-2 WebAssembly component against the `buddy:skill/run@1.0.0` world in
//! process with strict capability isolation. The guest has no filesystem, network, environment,
//! process, WASI, clock or random access: only the capability interfaces declared in its signed
//! manifest, allowed by the local policy and actually imported by the component are linked, and
//! every host call re-checks its permission and bound.
//!
//! The crate performs no file I/O and writes no cache, compiled artifact, plaintext container,
//! JIT image or core dump. See `README.md` for the public API, limits, feature set and fixtures.

#[allow(unused_variables)]
mod bindings {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "run",
    });
}

pub mod error;
pub mod host;
pub mod policy;
pub mod result;
pub mod runtime;

pub use error::RuntimeError;
pub use host::{ControlTarget, HostError, ReadFileResult, SkillHost};
pub use policy::{CapabilityPolicy, PermissionDecision};
pub use result::{LocalizedText, RunAudit, RunOutcome, SkillResult, sanitize_text};
pub use runtime::{
    Config, MAX_HOST_CALLS, MAX_INPUT_JSON_BYTES, MAX_NOTIFY_CHARS, MAX_NOTIFY_PER_RUN, MAX_READ_FILE_BYTES, MAX_READ_TOTAL_BYTES,
    MAX_WRITE_FILE_BYTES, RunRequest, SkillRuntime, StopToken,
};
