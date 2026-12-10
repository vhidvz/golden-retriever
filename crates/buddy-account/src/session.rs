//! Who the app is acting for when it talks to the gateways.
//!
//! How a person signs in is not decided yet (requirements OQ-1). Until it is, a session can
//! only come from developer configuration, and the interface says that sign-in is not
//! available rather than pretending to have an account.

use std::fmt;

/// A bearer credential. Its `Debug` and `Display` never print the value, so it cannot leak
/// into logs, panics or error messages by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    /// `None` for an empty or whitespace-only value: an empty secret is a missing secret.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| SecretToken(trimmed.to_owned()))
    }

    /// The raw value, for building an `Authorization` header and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The account the app acts for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountSession {
    /// The server's identifier for the account. It is sent with a checkout so a confirmed
    /// payment can be credited to the right account; it is not a secret.
    pub account_id: String,
    pub token: SecretToken,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secret_never_prints() {
        let token = SecretToken::new("sk-very-secret").unwrap();
        assert_eq!(format!("{token:?}"), "SecretToken(<redacted>)");
        assert_eq!(token.to_string(), "<redacted>");
        let session = AccountSession { account_id: "acct_1".into(), token };
        assert!(!format!("{session:?}").contains("very-secret"));
    }

    #[test]
    fn empty_secrets_are_missing_secrets() {
        assert!(SecretToken::new("").is_none());
        assert!(SecretToken::new("   \n").is_none());
        assert_eq!(SecretToken::new("  abc  ").unwrap().expose(), "abc");
    }
}
