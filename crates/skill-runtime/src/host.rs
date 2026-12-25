//! Host-facing types and the capability trait implemented by the app.
//!
//! The guest never sees these Rust types directly: the WIT bindings convert between the component
//! model values and the simple owned types here. Every method returns a stable [`HostError`];
//! `fatal` stops the whole run and returns the code to the app.

/// An accessibility target identified by an approved control locator.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlTarget {
    pub app: String,
    pub frame: String,
    pub role: String,
    pub name: String,
}

/// The bounded UTF-8 text read from an approved folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadFileResult {
    pub path: String,
    pub contents: String,
}

/// A stable capability failure code.
///
/// Non-fatal errors are returned to the guest as a WIT `capability-error` so it can recover.
/// A fatal error aborts the guest immediately and the runtime returns [`HostError::code`] as the
/// run outcome (`blocked_target`, `approval_declined`, `approval_timeout`, `stopped_by_person`,
/// `permission_denied`, and so on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostError {
    pub code: String,
    pub fatal: bool,
}

impl HostError {
    pub fn new(code: impl Into<String>, fatal: bool) -> Self {
        Self { code: code.into(), fatal }
    }

    /// An error the guest may handle and continue from.
    pub fn recoverable(code: impl Into<String>) -> Self {
        Self::new(code, false)
    }

    /// An error that stops the entire run and returns `code` to the app.
    pub fn fatal(code: impl Into<String>) -> Self {
        Self::new(code, true)
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.code)
    }
}

impl std::error::Error for HostError {}

/// Host capabilities exposed to an executable skill.
///
/// Methods are called synchronously by the runtime while the guest is paused. They must not block:
/// an approval wait belongs to the app's async layer before it answers, or a later phase's async
/// host bridge. The runtime passes only plain text to [`SkillHost::notify`].
pub trait SkillHost {
    fn notify(&mut self, message: &str) -> Result<(), HostError>;
    fn open_app(&mut self, app: &str) -> Result<(), HostError>;
    fn activate_control(&mut self, target: &ControlTarget) -> Result<(), HostError>;
    fn type_text(&mut self, target: &ControlTarget, field_id: &str) -> Result<(), HostError>;
    fn run_workflow(&mut self, name: &str) -> Result<(), HostError>;
    fn read_file(&mut self, path: &str) -> Result<ReadFileResult, HostError>;
    fn write_file(&mut self, path: &str, contents: &str) -> Result<(), HostError>;
}
