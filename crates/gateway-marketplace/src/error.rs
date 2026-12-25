//! Stable marketplace error kinds. The interface words each kind itself; `detail` is for
//! diagnostics and never contains a token, an artifact plaintext or the server's raw message.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No account session token is configured; nothing was sent.
    NotSignedIn,
    /// Transport failure or timeout: the server was not reached.
    Unreachable,
    /// 401 / `unauthorized`: the session is missing, expired or refused.
    Unauthorized,
    /// 403: refused by policy. See `reason` for `entitlement_required` or
    /// `user_publishers_disabled`.
    Forbidden,
    /// 503 or another 5xx: the server or one of its dependencies is unavailable. See `reason`
    /// for `artifact_verification_failed`.
    Unavailable,
    /// 404 / `not_found`: the listing or version is not offered.
    NotFound,
    /// 400 / `invalid_request`: the request was malformed or refused as invalid.
    InvalidRequest,
    /// 409 / `idempotency_conflict`.
    IdempotencyConflict,
    /// The successful response broke the contract (bad JSON, wrong shape, unexpected status).
    Invalid,
}

impl ErrorKind {
    /// The stable code the interface and logs use.
    pub fn code(self) -> &'static str {
        match self {
            ErrorKind::NotSignedIn => "not_signed_in",
            ErrorKind::Unreachable => "unreachable",
            ErrorKind::Unauthorized => "unauthorized",
            ErrorKind::Forbidden => "forbidden",
            ErrorKind::Unavailable => "unavailable",
            ErrorKind::NotFound => "not_found",
            ErrorKind::InvalidRequest => "invalid_request",
            ErrorKind::IdempotencyConflict => "idempotency_conflict",
            ErrorKind::Invalid => "invalid",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarketplaceError {
    pub kind: ErrorKind,
    pub status: Option<u16>,
    /// `metadata.reason` from the server's error envelope, kept as a stable server code.
    pub reason: Option<String>,
    /// Diagnostics for logs; never a server message, token or plaintext.
    pub detail: String,
}

impl MarketplaceError {
    pub(crate) fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
        MarketplaceError { kind, status: None, reason: None, detail: detail.into() }
    }

    pub(crate) fn from_transport(err: &reqwest::Error) -> Self {
        MarketplaceError::new(ErrorKind::Unreachable, err.to_string())
    }

    pub(crate) fn from_status(status: u16, server_code: Option<&str>, reason: Option<&str>, detail: impl Into<String>) -> Self {
        let kind = match status {
            400 => ErrorKind::InvalidRequest,
            401 => ErrorKind::Unauthorized,
            403 => ErrorKind::Forbidden,
            404 => ErrorKind::NotFound,
            409 if server_code == Some("idempotency_conflict") => ErrorKind::IdempotencyConflict,
            409 => ErrorKind::InvalidRequest,
            500..=599 => ErrorKind::Unavailable,
            429 => ErrorKind::Unavailable,
            _ => match server_code {
                Some("unauthorized") => ErrorKind::Unauthorized,
                Some("forbidden") => ErrorKind::Forbidden,
                Some("not_found") => ErrorKind::NotFound,
                Some("invalid_request") => ErrorKind::InvalidRequest,
                Some("idempotency_conflict") => ErrorKind::IdempotencyConflict,
                Some("unavailable") => ErrorKind::Unavailable,
                _ => ErrorKind::Invalid,
            },
        };
        MarketplaceError { kind, status: Some(status), reason: reason.map(str::to_owned), detail: detail.into() }
    }

    /// The stable code, plus the server's reason when it carries one.
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn is_signed_out(&self) -> bool {
        matches!(self.kind, ErrorKind::NotSignedIn | ErrorKind::Unauthorized)
    }

    pub fn is_entitlement_required(&self) -> bool {
        self.kind == ErrorKind::Forbidden && self.reason.as_deref() == Some("entitlement_required")
    }

    pub fn is_user_publishers_disabled(&self) -> bool {
        self.kind == ErrorKind::Forbidden && self.reason.as_deref() == Some("user_publishers_disabled")
    }

    pub fn is_artifact_verification_failed(&self) -> bool {
        self.kind == ErrorKind::Unavailable && self.reason.as_deref() == Some("artifact_verification_failed")
    }

    pub fn is_already_owned(&self) -> bool {
        self.kind == ErrorKind::InvalidRequest && self.reason.as_deref() == Some("already_owned")
    }

    /// Whether trying the same request later can succeed without the person changing
    /// anything. A tampered-artifact refusal is not transient; a general 503 is.
    pub fn is_transient(&self) -> bool {
        self.kind == ErrorKind::Unreachable || (self.kind == ErrorKind::Unavailable && !self.is_artifact_verification_failed())
    }
}

impl fmt::Display for MarketplaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "{:?} (HTTP {status}): {}", self.kind, self.detail),
            None => write!(f, "{:?}: {}", self.kind, self.detail),
        }
    }
}

impl std::error::Error for MarketplaceError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_metadata_reasons_map_to_stable_codes() {
        let err = MarketplaceError::from_status(401, Some("unauthorized"), None, "401");
        assert_eq!(err.code(), "unauthorized");
        assert!(err.is_signed_out());

        let err = MarketplaceError::from_status(403, Some("forbidden"), Some("entitlement_required"), "403");
        assert_eq!(err.code(), "forbidden");
        assert_eq!(err.reason.as_deref(), Some("entitlement_required"));
        assert!(err.is_entitlement_required());

        let err = MarketplaceError::from_status(403, Some("forbidden"), Some("user_publishers_disabled"), "403");
        assert!(err.is_user_publishers_disabled());

        let err = MarketplaceError::from_status(503, Some("unavailable"), Some("artifact_verification_failed"), "503");
        assert_eq!(err.code(), "unavailable");
        assert!(err.is_artifact_verification_failed());
        assert!(!err.is_transient());

        let err = MarketplaceError::from_status(503, Some("unavailable"), None, "503");
        assert!(err.is_transient());

        assert_eq!(MarketplaceError::from_status(404, Some("not_found"), None, "404").code(), "not_found");
        assert_eq!(MarketplaceError::from_status(400, Some("invalid_request"), None, "400").code(), "invalid_request");
        let owned = MarketplaceError::from_status(400, Some("invalid_request"), Some("already_owned"), "400");
        assert!(owned.is_already_owned(), "the server's stable already_owned reason is kept");
        assert!(!MarketplaceError::from_status(400, Some("invalid_request"), None, "400").is_already_owned());
        assert_eq!(MarketplaceError::from_status(409, Some("idempotency_conflict"), None, "409").code(), "idempotency_conflict");
        assert_eq!(MarketplaceError::from_status(409, Some("invalid_request"), None, "409").code(), "invalid_request");
        assert_eq!(MarketplaceError::from_status(502, None, None, "502").code(), "unavailable");
        assert_eq!(MarketplaceError::from_status(302, None, None, "302").code(), "invalid");
    }
}
