//! Local capability policy for executable skill runs.
//!
//! The signed manifest declares what a skill may ask for; the local policy decides whether this
//! person allows it. A declared permission whose policy is [`PermissionDecision::Deny`] refuses the
//! whole run before compilation or instantiation (`permission_denied`). `Ask` is linked and the
//! host implementation performs the per-call approval; the app only passes a policy after its own
//! decision, and a later phase may update the policy between calls.

use std::collections::BTreeMap;

/// The permission vocabulary shared with declarative version 1 and version 2 manifests.
pub mod permission {
    pub const APPS_OPEN: &str = "apps.open";
    pub const NOTIFY: &str = "notify";
    pub const ACCESSIBILITY_ACTIVATE: &str = "accessibility.activate";
    pub const ACCESSIBILITY_TYPE: &str = "accessibility.type";
    pub const WORKFLOWS_RUN: &str = "workflows.run";
    pub const FILES_READ: &str = "files.read";
    pub const FILES_WRITE: &str = "files.write";

    pub const ALL: [&str; 7] = [APPS_OPEN, NOTIFY, ACCESSIBILITY_ACTIVATE, ACCESSIBILITY_TYPE, WORKFLOWS_RUN, FILES_READ, FILES_WRITE];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    /// Linked; the host call performs the per-call approval and may decline or time out.
    Ask,
    #[default]
    Deny,
}

impl PermissionDecision {
    pub fn allows(self) -> bool {
        !matches!(self, PermissionDecision::Deny)
    }
}

/// A deny-by-default policy over the fixed permission vocabulary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapabilityPolicy {
    decisions: BTreeMap<String, PermissionDecision>,
}

impl CapabilityPolicy {
    /// Every permission defaults to Deny.
    pub fn deny_all() -> Self {
        Self::default()
    }

    /// Allows every known permission. Callers should normally build a narrow policy instead.
    pub fn allow_all() -> Self {
        let mut policy = Self::default();
        for permission in permission::ALL {
            policy.decisions.insert(permission.to_owned(), PermissionDecision::Allow);
        }
        policy
    }

    pub fn with(mut self, permission: impl Into<String>, decision: PermissionDecision) -> Self {
        self.decisions.insert(permission.into(), decision);
        self
    }

    pub fn allow(self, permission: impl Into<String>) -> Self {
        self.with(permission, PermissionDecision::Allow)
    }

    pub fn ask(self, permission: impl Into<String>) -> Self {
        self.with(permission, PermissionDecision::Ask)
    }

    pub fn deny(self, permission: impl Into<String>) -> Self {
        self.with(permission, PermissionDecision::Deny)
    }

    pub fn decision(&self, permission: &str) -> PermissionDecision {
        self.decisions.get(permission).copied().unwrap_or_default()
    }

    pub fn allows(&self, permission: &str) -> bool {
        self.decision(permission).allows()
    }
}

/// Which permissions a capability interface can call. `types` is type-only and has none.
pub(crate) mod interface {
    pub const TYPES: &str = "buddy:skill/types@1.0.0";
    pub const NOTIFY: &str = "buddy:skill/notify@1.0.0";
    pub const APPS: &str = "buddy:skill/apps@1.0.0";
    pub const ACCESSIBILITY: &str = "buddy:skill/accessibility@1.0.0";
    pub const WORKFLOWS: &str = "buddy:skill/workflows@1.0.0";
    pub const FILES: &str = "buddy:skill/files@1.0.0";

    pub const NOTIFY_PERMISSIONS: &[&str] = &[super::permission::NOTIFY];
    pub const APPS_PERMISSIONS: &[&str] = &[super::permission::APPS_OPEN];
    pub const ACCESSIBILITY_PERMISSIONS: &[&str] = &[super::permission::ACCESSIBILITY_ACTIVATE, super::permission::ACCESSIBILITY_TYPE];
    pub const WORKFLOWS_PERMISSIONS: &[&str] = &[super::permission::WORKFLOWS_RUN];
    pub const FILES_PERMISSIONS: &[&str] = &[super::permission::FILES_READ, super::permission::FILES_WRITE];
}
