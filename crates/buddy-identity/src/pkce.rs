//! PKCE (RFC 7636): the S256 code challenge that binds the authorization code to the
//! exchange.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::random_secret;

/// One PKCE pair. The verifier is a secret until the exchange; the challenge is safe to send
/// through the browser.
#[derive(Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl fmt::Debug for Pkce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pkce").field("verifier", &"<redacted>").field("challenge", &self.challenge).finish()
    }
}

/// The S256 challenge of `verifier`: base64url without padding of SHA-256(ASCII(verifier))
/// (RFC 7636, section 4.2).
pub fn pkce_from_verifier(verifier: &str) -> Pkce {
    Pkce { verifier: verifier.to_owned(), challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) }
}

/// A fresh verifier and its challenge. The verifier is 32 random bytes in base64url without
/// padding (43 characters), inside RFC 7636's 43 to 128 unreserved characters.
pub fn new_pkce() -> Pkce {
    pkce_from_verifier(&random_secret())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7636 Appendix B's published pair.
    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        let pkce = pkce_from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(pkce.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(pkce.verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
    }

    #[test]
    fn a_fresh_pair_is_a_valid_rfc7636_verifier() {
        let first = new_pkce();
        let second = new_pkce();
        assert_eq!(first.verifier.len(), 43);
        assert!(first.verifier.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')));
        assert_eq!(first.challenge, pkce_from_verifier(&first.verifier).challenge);
        assert_ne!(first.verifier, second.verifier);
    }

    #[test]
    fn the_verifier_never_prints() {
        let pkce = pkce_from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        let debug = format!("{pkce:?}");
        assert!(!debug.contains(&pkce.verifier));
        assert!(debug.contains(&pkce.challenge));
    }
}
