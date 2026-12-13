//! Signing the person in to the shared server.
//!
//! The flow is OAuth 2.0's authorization code with PKCE (S256) and a loopback redirect,
//! opened in the system browser (RFC 8252; D-015). [`SignIn::begin`] binds `127.0.0.1:0`,
//! returns the authorization URL for the browser and [`SignIn::finish`] waits for the one
//! callback, exchanges its code and reads the account id from `userinfo.sub`. [`refresh`]
//! rotates the token pair and [`revoke`] ends the session on the server.
//!
//! A token is a secret: no type here prints one and no error message carries one.

mod loopback;
mod pkce;
mod store;
mod tokens;

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use url::Url;

pub use buddy_account::SecretToken;
pub use loopback::SignIn;
pub use pkce::{Pkce, new_pkce, pkce_from_verifier};
pub use store::{KeyringStore, RefreshStore};
pub use tokens::{Rotated, Tokens, account_for, refresh, revoke, rotate};

/// Where the identity service is and which public client this app is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityConfig {
    /// The issuer root, for example `http://127.0.0.1:8080/id`. The discovery document is
    /// fetched from `{issuer}/.well-known/openid-configuration`.
    pub issuer: Url,
    /// The registered public client id. This client holds no secret.
    pub client_id: String,
    /// The language of the app's interface (`en`, `fa`), which the loopback page follows
    /// (D-036). `None` falls back to the browser's `Accept-Language`.
    pub language: Option<String>,
}

/// Why signing in, refreshing or revoking did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityError {
    /// The service could not be reached, or it answered as down (5xx).
    Unreachable,
    /// The service refused the request (4xx): a bad code, a used refresh token, an
    /// unregistered client.
    Refused,
    /// The callback's `state` did not match the attempt. Its code was not exchanged.
    StateMismatch,
    /// The listener stopped accepting before a callback arrived.
    Cancelled,
    /// The attempt did not finish within its timeout: the wait for the callback, or the
    /// token exchange that follows it.
    Timeout,
    /// The loopback port could not be bound.
    PortUnavailable,
    /// The service's answer was not the protocol's shape.
    Protocol(String),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::Unreachable => f.write_str("the identity service could not be reached"),
            IdentityError::Refused => f.write_str("the identity service refused the request"),
            IdentityError::StateMismatch => f.write_str("the callback did not belong to this sign-in"),
            IdentityError::Cancelled => f.write_str("the sign-in listener stopped before the callback"),
            IdentityError::Timeout => f.write_str("the sign-in attempt did not finish within its timeout"),
            IdentityError::PortUnavailable => f.write_str("no loopback port could be bound for the callback"),
            IdentityError::Protocol(detail) => write!(f, "the identity service's answer was not understood: {detail}"),
        }
    }
}

impl std::error::Error for IdentityError {}

/// 32 random bytes from the OS, base64url without padding (43 characters). It makes the PKCE
/// verifier and the callback `state`, both of which RFC 7636 and the plan specify at 32 bytes.
pub(crate) fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) const CLIENT_ID: &str = "golden-retriever-desktop";

    /// A discovery document whose endpoints point at `base`.
    pub(crate) fn discovery_document(base: &str) -> String {
        format!(
            r#"{{"issuer":"{base}/id","authorization_endpoint":"{base}/id/authorize","token_endpoint":"{base}/id/token","userinfo_endpoint":"{base}/id/userinfo","revocation_endpoint":"{base}/id/revoke"}}"#
        )
    }

    /// A discovery document for tests that never contact an endpoint: any valid URL works.
    pub(crate) fn placeholder_discovery_document() -> String {
        discovery_document("http://127.0.0.1:9")
    }
}
