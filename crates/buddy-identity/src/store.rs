//! Where the refresh token is kept between launches: the OS credential store (D-015).
//!
//! A token is never written to a plain file. The store is best effort: a machine without a
//! working Secret Service reports "no stored token" and the person signs in again, which is
//! honest and never leaks the token.

/// Where a refresh token lives between launches. A test may substitute its own store; the
/// only implementation this build ships is [`KeyringStore`].
pub trait RefreshStore: Send + Sync {
    /// The stored refresh token, or `None` when none is stored or the store cannot be read.
    fn load(&self) -> Option<String>;
    /// Persists the token, replacing any earlier one.
    fn save(&self, t: &str) -> Result<(), String>;
    /// Removes the stored token. A missing entry is not an error.
    fn delete(&self);
}

/// The refresh token in the OS credential store: the Windows Credential Manager, the macOS
/// Keychain, or the Secret Service on Linux.
#[derive(Debug, Default)]
pub struct KeyringStore;

/// The service name every entry of this app is filed under.
const SERVICE: &str = "io.github.vhidvz.golden-retriever";
/// The entry's username. The account id is not known before the first sign-in, and the app
/// holds one session at a time.
const USERNAME: &str = "refresh-token";

impl KeyringStore {
    fn entry(&self) -> Result<keyring::v1::Entry, String> {
        keyring::v1::Entry::new(SERVICE, USERNAME).map_err(|error| format!("the credential store is not available: {error}"))
    }
}

impl RefreshStore for KeyringStore {
    fn load(&self) -> Option<String> {
        let entry = self.entry().ok()?;
        entry.get_password().ok()
    }

    fn save(&self, t: &str) -> Result<(), String> {
        if t.trim().is_empty() {
            return Err("an empty refresh token is never stored".into());
        }
        self.entry()?.set_password(t).map_err(|error| format!("the credential store refused the token: {error}"))
    }

    fn delete(&self) {
        if let Ok(entry) = self.entry() {
            // A missing entry and a store that cannot be reached both mean "nothing stored".
            let _ = entry.delete_credential();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store is a unit struct with no state; the Windows behaviour is manual evidence in
    /// T4.2. No test here opens the credential store, so the suite runs without a desktop
    /// secret service.
    #[test]
    fn the_keyring_store_satisfies_the_store_contract() {
        fn assert_store<T: RefreshStore + Default + Send + Sync>() {}
        assert_store::<KeyringStore>();
    }
}
