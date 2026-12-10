//! What went wrong, as a kind the app can act on. The message is for logs and diagnostics;
//! the interface words each kind itself.

use std::fmt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No credential is configured for a request that needs one. Nothing was sent.
    NotSignedIn,
    /// DNS, TCP, TLS or proxy failure: the gateway was not reached.
    Unreachable,
    /// Connected, then nothing for too long.
    Timeout,
    /// 401: the credential is missing, wrong, expired or revoked.
    Unauthorized,
    /// 402 for a metered model: the credit balance does not cover the request.
    InsufficientCredits,
    /// 402 with `metadata.reason = "time_pass_inactive"`: the model needs an active pass.
    TimePassInactive,
    /// 402 with `metadata.reason = "time_pass_allowance_exhausted"`: the pass's usage
    /// allowance is used up until it resets (D-016).
    AllowanceExhausted,
    /// 403: refused by policy or moderation.
    Forbidden,
    /// 404: the model or endpoint does not exist on this gateway.
    NotFound,
    /// 400: the request was malformed; a bug on this side.
    BadRequest,
    /// 429: too many requests; see `retry_after`.
    RateLimited,
    /// 502/503/504/524/529: the gateway or the upstream model is down or overloaded.
    Unavailable,
    /// The stream ended without its final frame: the answer is incomplete, and its cost is
    /// unknown until the gateway reconciles it.
    Interrupted,
    /// The response broke the contract (bad JSON, bad UTF-8, unexpected status).
    Protocol,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayError {
    pub kind: ErrorKind,
    pub status: Option<u16>,
    pub retry_after: Option<Duration>,
    /// A 402 credit refusal carries the reservation that did not fit, in integer
    /// micro-dollars (SC-22). Never shown as a balance, only as the amount needed.
    pub required_micro_usd: Option<i64>,
    /// Diagnostic text from the gateway or the transport. May name upstream vendors, so it is
    /// logged, never shown to the person.
    pub detail: String,
}

impl GatewayError {
    pub(crate) fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
        GatewayError { kind, status: None, retry_after: None, required_micro_usd: None, detail: detail.into() }
    }

    pub(crate) fn from_transport(err: &reqwest::Error) -> Self {
        let kind = if err.is_timeout() {
            ErrorKind::Timeout
        } else if err.is_connect() || err.is_request() {
            ErrorKind::Unreachable
        } else if err.is_body() || err.is_decode() {
            ErrorKind::Interrupted
        } else {
            ErrorKind::Unreachable
        };
        // reqwest's Display includes the URL; it carries no credential (those are headers).
        GatewayError::new(kind, err.to_string())
    }

    /// Maps an HTTP status (and the error body's metadata, when present) to a kind. The
    /// required amount is kept only for a 402, the only refusal the contract attaches it to.
    pub(crate) fn from_status(
        status: u16,
        reason: Option<&str>,
        required_micro_usd: Option<i64>,
        retry_after: Option<Duration>,
        detail: String,
    ) -> Self {
        let kind = match status {
            400 => ErrorKind::BadRequest,
            401 => ErrorKind::Unauthorized,
            402 if reason == Some("time_pass_inactive") => ErrorKind::TimePassInactive,
            402 if reason == Some("time_pass_allowance_exhausted") => ErrorKind::AllowanceExhausted,
            402 => ErrorKind::InsufficientCredits,
            403 => ErrorKind::Forbidden,
            404 => ErrorKind::NotFound,
            408 => ErrorKind::Timeout,
            429 => ErrorKind::RateLimited,
            502 | 503 | 504 | 524 | 529 => ErrorKind::Unavailable,
            500..=599 => ErrorKind::Unavailable,
            _ => ErrorKind::Protocol,
        };
        // Only a credit refusal carries a required amount. A pass refusal (inactive or
        // allowance-exhausted) has none, and a stray metadata value on it is ignored.
        let required_micro_usd = if kind == ErrorKind::InsufficientCredits { required_micro_usd } else { None };
        GatewayError { kind, status: Some(status), retry_after, required_micro_usd, detail }
    }

    /// Whether trying the same request again later can succeed without the person changing
    /// anything (buying, signing in, fixing input).
    pub fn is_transient(&self) -> bool {
        matches!(self.kind, ErrorKind::Unreachable | ErrorKind::Timeout | ErrorKind::RateLimited | ErrorKind::Unavailable | ErrorKind::Interrupted)
    }
}

impl fmt::Display for GatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(s) => write!(f, "{:?} (HTTP {s}): {}", self.kind, self.detail),
            None => write!(f, "{:?}: {}", self.kind, self.detail),
        }
    }
}

impl std::error::Error for GatewayError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping_covers_the_contract_codes() {
        let k = |s, r| GatewayError::from_status(s, r, None, None, String::new()).kind;
        assert_eq!(k(400, None), ErrorKind::BadRequest);
        assert_eq!(k(401, None), ErrorKind::Unauthorized);
        assert_eq!(k(402, None), ErrorKind::InsufficientCredits);
        assert_eq!(k(402, Some("time_pass_inactive")), ErrorKind::TimePassInactive);
        assert_eq!(k(402, Some("time_pass_allowance_exhausted")), ErrorKind::AllowanceExhausted);
        assert_eq!(k(402, Some("other")), ErrorKind::InsufficientCredits);
        assert_eq!(k(403, None), ErrorKind::Forbidden);
        assert_eq!(k(408, None), ErrorKind::Timeout);
        assert_eq!(k(429, None), ErrorKind::RateLimited);
        for s in [500, 502, 503, 504, 524, 529] {
            assert_eq!(k(s, None), ErrorKind::Unavailable, "{s}");
        }
        assert_eq!(k(302, None), ErrorKind::Protocol);
    }

    #[test]
    fn transient_means_retrying_unchanged_can_work() {
        let e = |kind| GatewayError::new(kind, "");
        assert!(e(ErrorKind::RateLimited).is_transient());
        assert!(e(ErrorKind::Unavailable).is_transient());
        assert!(!e(ErrorKind::InsufficientCredits).is_transient());
        assert!(!e(ErrorKind::TimePassInactive).is_transient());
        assert!(!e(ErrorKind::Unauthorized).is_transient());
        assert!(!e(ErrorKind::BadRequest).is_transient());
    }
}
