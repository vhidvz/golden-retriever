use std::fmt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentErrorKind {
    /// No credential for the gateway; nothing was sent.
    NotSignedIn,
    /// The purchase is not offered: no matching price, a switched-off one, or a different
    /// amount or currency. Nothing was sent.
    NotOffered,
    Unreachable,
    Timeout,
    Unauthorized,
    /// 400: the gateway refused the request's parameters.
    InvalidRequest,
    /// 409 / `idempotency_error`: the same key was reused with different parameters. A bug
    /// on this side; the attempt must not be retried with that key.
    IdempotencyConflict,
    NotFound,
    RateLimited,
    Unavailable,
    /// The response broke the contract, or the checkout page it named is not a safe URL.
    Protocol,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaymentError {
    pub kind: PaymentErrorKind,
    pub status: Option<u16>,
    /// `error.metadata.reason` from the server's error envelope, kept as a stable code.
    pub reason: Option<String>,
    pub retry_after: Option<Duration>,
    /// For logs only; may name the payment vendor.
    pub detail: String,
}

impl PaymentError {
    pub(crate) fn new(kind: PaymentErrorKind, detail: impl Into<String>) -> Self {
        PaymentError { kind, status: None, reason: None, retry_after: None, detail: detail.into() }
    }

    pub(crate) fn from_transport(err: &reqwest::Error) -> Self {
        let kind = if err.is_timeout() { PaymentErrorKind::Timeout } else { PaymentErrorKind::Unreachable };
        PaymentError::new(kind, err.to_string())
    }

    pub(crate) fn from_status(status: u16, error_type: Option<&str>, reason: Option<&str>, retry_after: Option<Duration>, detail: String) -> Self {
        let kind = match (status, error_type) {
            (_, Some("idempotency_error")) => PaymentErrorKind::IdempotencyConflict,
            (400, _) => PaymentErrorKind::InvalidRequest,
            (401, _) => PaymentErrorKind::Unauthorized,
            (403, _) => PaymentErrorKind::Unauthorized,
            (404, _) => PaymentErrorKind::NotFound,
            (409, _) => PaymentErrorKind::IdempotencyConflict,
            (429, _) => PaymentErrorKind::RateLimited,
            (500..=599, _) => PaymentErrorKind::Unavailable,
            _ => PaymentErrorKind::Protocol,
        };
        PaymentError { kind, status: Some(status), reason: reason.map(str::to_owned), retry_after, detail }
    }

    /// A skill checkout refused because the account already holds a granted entitlement.
    /// The server reports a 400 with `metadata.reason = "already_owned"`; an older server sent
    /// only the sentence, which is still recognized without showing the raw message.
    pub fn is_already_owned(&self) -> bool {
        self.kind == PaymentErrorKind::InvalidRequest
            && (self.reason.as_deref() == Some("already_owned") || self.detail.to_ascii_lowercase().contains("already owns"))
    }

    /// Whether retrying the same call (with the same idempotency key) can succeed. A
    /// transport failure during creation leaves the outcome unknown, and the idempotency key
    /// is exactly what makes retrying it safe.
    pub fn is_transient(&self) -> bool {
        matches!(self.kind, PaymentErrorKind::Unreachable | PaymentErrorKind::Timeout | PaymentErrorKind::RateLimited | PaymentErrorKind::Unavailable)
    }
}

impl fmt::Display for PaymentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(s) => write!(f, "{:?} (HTTP {s}): {}", self.kind, self.detail),
            None => write!(f, "{:?}: {}", self.kind, self.detail),
        }
    }
}

impl std::error::Error for PaymentError {}
