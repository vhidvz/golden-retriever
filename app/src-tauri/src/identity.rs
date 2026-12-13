//! Signing the person in to the shared server, keeping the session, and ending it (D-015).
//!
//! The access token lives in memory and reaches the gateways only as a request header. The
//! refresh token is rotated on every use and kept in the OS credential store
//! ([`buddy_identity::KeyringStore`]); it is never written to a file. Without a working store
//! the person signs in on each launch, and the one they just made still lasts until the app
//! closes.
//!
//! A developer session from `BUDDY_ACCOUNT_*` is a labelled override: sign-in cannot replace
//! it and nothing is stored. A refresh that cannot reach the identity service keeps the
//! session and sets [`Identity::sign_in_unreachable`], which is what SC-62 reads; only the
//! service's definite refusal ends the session.

use crate::AppState;
use crate::log::{info, warning};
use crate::ports::Opener;
use buddy_account::{AccountSession, SecretToken};
use buddy_identity::{IdentityConfig, IdentityError, RefreshStore, SignIn, Tokens};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the person has to finish signing in in the browser before the loopback listener
/// gives up: long enough to read the service's page and approve, and never open-ended.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);

/// Why signing in did not finish, as a code the interface words in each language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInError {
    /// No `identity` section in the settings file.
    NotConfigured,
    /// The `identity` section is present but invalid.
    Invalid,
    /// The session comes from `BUDDY_ACCOUNT_*`; sign-in cannot replace it.
    Disabled,
    /// The system browser could not be opened.
    OpenFailed,
    /// No usable callback: closed browser, wrong `state`, a timeout, or a refused code.
    Interrupted,
    /// The identity service could not be reached.
    Unreachable,
    /// The identity service refused the request.
    Refused,
    /// No loopback port could be bound.
    PortUnavailable,
    /// The service's answer was not understood.
    Protocol,
}

impl SignInError {
    /// The interface code. Raw reasons never reach the person.
    pub fn code(&self) -> &'static str {
        match self {
            SignInError::NotConfigured => "identity_not_configured",
            SignInError::Invalid => "identity_invalid",
            SignInError::Disabled => "sign_in_disabled",
            SignInError::OpenFailed | SignInError::Interrupted => "sign_in_interrupted",
            SignInError::Unreachable => "sign_in_unreachable",
            SignInError::Refused => "sign_in_refused",
            SignInError::PortUnavailable => "sign_in_unavailable",
            SignInError::Protocol => "protocol",
        }
    }
}

impl From<IdentityError> for SignInError {
    fn from(error: IdentityError) -> SignInError {
        match error {
            IdentityError::Unreachable => SignInError::Unreachable,
            IdentityError::Refused => SignInError::Refused,
            IdentityError::StateMismatch | IdentityError::Cancelled | IdentityError::Timeout => SignInError::Interrupted,
            IdentityError::PortUnavailable => SignInError::PortUnavailable,
            IdentityError::Protocol(_) => SignInError::Protocol,
        }
    }
}

/// How a session refresh ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// A fresh token pair is in place; the caller may retry its request.
    Refreshed,
    /// The identity service could not be reached (SC-62): the session is kept and the paid
    /// routes read "can't reach sign-in" until a later attempt succeeds.
    Unreachable,
    /// The service refused the refresh token, so the session is ended (SC-52).
    SignedOut,
}

/// The account state the app keeps between requests: the session, the refresh token's home
/// and how the last refresh ended.
pub struct Identity {
    /// Where the refresh token is kept between launches. `KeyringStore` in the app; a
    /// scenario substitutes an in-memory store so no real credential store is touched.
    store: Arc<dyn RefreshStore>,
    /// This launch's refresh token. The store is its long-term home; this keeps a session on
    /// a machine without a store and avoids reading the store on every refresh.
    refresh: Mutex<Option<SecretToken>>,
    /// One refresh at a time. A refresh rotates the token, so two concurrent presentations
    /// of the same token would read to the service as theft and revoke the whole chain
    /// (RFC 9700, section 4.14). A request that lost the race reuses the winner's result.
    refreshing: tokio::sync::Mutex<()>,
    /// The last refresh could not reach the identity service; the session is kept.
    unreachable: AtomicBool,
    /// The session came from `BUDDY_ACCOUNT_*`.
    developer: bool,
}

impl Identity {
    pub fn new(store: Arc<dyn RefreshStore>, developer: bool) -> Identity {
        Identity { store, refresh: Mutex::new(None), refreshing: tokio::sync::Mutex::new(()), unreachable: AtomicBool::new(false), developer }
    }

    /// Whether the session comes from `BUDDY_ACCOUNT_*`; sign-in is disabled while it is.
    pub fn developer(&self) -> bool {
        self.developer
    }

    /// Whether the last refresh could not reach the identity service (SC-62).
    pub fn sign_in_unreachable(&self) -> bool {
        self.unreachable.load(Ordering::SeqCst)
    }

    /// The refresh token to present: the launch's own, or the stored one, read once.
    fn refresh_token(&self) -> Option<SecretToken> {
        if let Some(token) = self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()).clone() {
            return Some(token);
        }
        let stored = self.store.load()?;
        let token = SecretToken::new(stored)?;
        *self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(token.clone());
        Some(token)
    }

    /// Takes a fresh pair as the session. The access token goes to the state, the rotated
    /// refresh token to the store; the settings clients are rebuilt with the new header.
    fn adopt(&self, state: &AppState, tokens: Tokens) {
        if let Err(error) = self.store.save(tokens.refresh.expose()) {
            // The error text never carries the token. Without a store the session still
            // lasts this launch; the note in the account page says so.
            warning!("{error}");
        }
        *self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(tokens.refresh);
        *state.session.write().unwrap_or_else(|poison| poison.into_inner()) =
            Some(AccountSession { account_id: tokens.account_id, token: tokens.access });
        self.unreachable.store(false, Ordering::SeqCst);
        state.reload_connections();
    }

    /// Ends the session everywhere it is kept: the store and the state.
    fn clear(&self, state: &AppState) {
        self.store.delete();
        *self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        *state.session.write().unwrap_or_else(|poison| poison.into_inner()) = None;
        self.unreachable.store(false, Ordering::SeqCst);
        state.reload_connections();
    }

    /// The sign-in connection as configured, with the app's own language for the loopback
    /// page (D-036). `None` when the settings have no usable identity section.
    fn config(state: &AppState) -> Result<IdentityConfig, SignInError> {
        let connections = state.connections();
        match (&connections.identity, &connections.identity_config) {
            (crate::settings::Setup::Configured, Some(config)) => {
                let mut config = (**config).clone();
                // The browser's Accept-Language is the fallback when the app has no known
                // language; the app's owns this when it does.
                config.language = state.life.language().filter(|language| language == "en" || language == "fa");
                Ok(config)
            }
            (crate::settings::Setup::Invalid { .. }, _) => Err(SignInError::Invalid),
            _ => Err(SignInError::NotConfigured),
        }
    }

    /// Signs the person in through the system browser: begins the attempt, opens it, and
    /// waits for the one loopback callback. `port` 0 asks for an ephemeral one; a test uses a
    /// held port for the unavailable case, and `timeout` bounds the whole attempt.
    pub async fn sign_in(&self, state: &AppState, opener: &dyn Opener, timeout: Duration, port: u16) -> Result<(), SignInError> {
        if self.developer {
            return Err(SignInError::Disabled);
        }
        let config = Identity::config(state)?;
        let (attempt, authorize) = SignIn::begin_at(&config, port).await.map_err(SignInError::from)?;
        if let Err(error) = opener.open_url(&authorize) {
            warning!("could not open the sign-in page: {error}");
            return Err(SignInError::OpenFailed);
        }
        let tokens = attempt.finish(timeout).await.map_err(SignInError::from)?;
        self.adopt(state, tokens);
        info!("signed in");
        Ok(())
    }

    /// Resumes the session from the store at launch. `false` for a developer session, no
    /// stored token, or a refresh that did not succeed (an unreachable service keeps the
    /// stored token for a later try; a refused one deletes it).
    pub async fn resume(&self, state: &AppState) -> bool {
        if self.developer || self.refresh_token().is_none() {
            return false;
        }
        matches!(self.refresh_after(state, None).await, RefreshOutcome::Refreshed)
    }

    /// Rotates the session after a request was refused with 401. `rejected` is the access
    /// token that request presented: when another request already refreshed it, this reuses
    /// that result rather than rotating again.
    pub async fn refresh_after(&self, state: &AppState, rejected: Option<&SecretToken>) -> RefreshOutcome {
        let _one_at_a_time = self.refreshing.lock().await;
        if let (Some(rejected), Some(current)) = (rejected, state.session())
            && current.token != *rejected
        {
            return RefreshOutcome::Refreshed;
        }
        let config = match Identity::config(state) {
            Ok(config) => config,
            // A configured-but-invalid or missing sign-in connection cannot renew a token.
            // The session is kept: it may still be usable, and nothing is claimed about it.
            Err(_) => {
                self.unreachable.store(true, Ordering::SeqCst);
                return RefreshOutcome::Unreachable;
            }
        };
        let Some(token) = self.refresh_token() else {
            self.clear(state);
            return RefreshOutcome::SignedOut;
        };
        match buddy_identity::refresh(&config, &token).await {
            Ok(tokens) => {
                self.adopt(state, tokens);
                RefreshOutcome::Refreshed
            }
            // SC-62: the service could not be used; keep the session and say so until a
            // later attempt reaches it. A broken answer is the same kind of "not now".
            Err(error @ (IdentityError::Unreachable | IdentityError::Protocol(_))) => {
                info!("the session could not be refreshed: {error}");
                self.unreachable.store(true, Ordering::SeqCst);
                RefreshOutcome::Unreachable
            }
            // SC-52: the service refused the token (revoked, or a rotated token replayed).
            // That is final; the session ends and the store is emptied.
            Err(error) => {
                info!("the session was refused: {error}");
                self.clear(state);
                RefreshOutcome::SignedOut
            }
        }
    }

    /// Retries a refresh that failed as unreachable, when one did. The account and models
    /// refresh buttons call this, so "retry later" does not need a chat attempt first.
    pub async fn retry_if_unreachable(&self, state: &AppState) {
        if self.sign_in_unreachable() && state.signed_in() {
            let _ = self.refresh_after(state, None).await;
        }
    }

    /// Signs out: revokes the refresh token on the server when it can be reached, and always
    /// deletes it locally. A developer session is left alone.
    pub async fn sign_out(&self, state: &AppState) {
        if self.developer {
            return;
        }
        let token = self.refresh_token();
        if let Some(token) = &token
            && let Ok(config) = Identity::config(state)
            && let Err(error) = buddy_identity::revoke(&config, token).await
        {
            // The local deletion is what makes the next launch signed out; the server's copy
            // is unreachable and will expire on its own.
            info!("could not revoke the session on the server: {error}");
        }
        self.clear(state);
        info!("signed out");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::{FakeClock, TestOpener};
    use crate::settings::Setup;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;

    /// A loopback address nothing listens on, for the app's unused local runtime.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

    /// An in-memory store: the scenario suite's stand-in for the credential store, so no
    /// test opens the machine's real one.
    #[derive(Default)]
    struct MemoryStore {
        token: Mutex<Option<String>>,
    }

    impl RefreshStore for MemoryStore {
        fn load(&self) -> Option<String> {
            self.token.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
        }

        fn save(&self, token: &str) -> Result<(), String> {
            *self.token.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(token.to_owned());
            Ok(())
        }

        fn delete(&self) {
            *self.token.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-identity-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn settings(paths: &Paths, issuer: &str) {
        let text = serde_json::json!({ "identity": { "issuer": issuer, "client_id": "golden-retriever-desktop" } });
        std::fs::write(paths.settings_file(), serde_json::to_vec_pretty(&text).unwrap()).unwrap();
    }

    fn state(paths: Paths, store: Arc<MemoryStore>) -> AppState {
        crate::AppState::with_identity(paths, None, Ai::with_local_url(DEAD_LOCAL), Arc::new(FakeClock::new(1_700_000_000, 0.0)), store).unwrap()
    }

    /// The discovery document pointing every endpoint at `base`.
    fn discovery(base: &str) -> String {
        format!(
            r#"{{"issuer":"{base}/id","authorization_endpoint":"{base}/id/authorize","token_endpoint":"{base}/id/token","userinfo_endpoint":"{base}/id/userinfo","revocation_endpoint":"{base}/id/revoke"}}"#
        )
    }

    /// Points the settings at a discovery stub whose document names `service` as the
    /// identity service. The discovery stub outlives this call: its server task keeps the
    /// listener alive (the returned handle is not needed after the request is recorded).
    async fn settings_for(paths: &Paths, service: &Stub) {
        let document = discovery(&service.base);
        let discovery_stub = Stub::start(vec![Reply::json(200, &document)]).await;
        settings(paths, &format!("{}/id", discovery_stub.base));
    }

    /// A service that rotates one token pair and reads its account.
    async fn refresh_service() -> Stub {
        Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2","scope":"openid offline_access"}"#,
            ),
            Reply::json(200, r#"{"sub":"account-1"}"#),
        ])
        .await
    }

    #[tokio::test]
    async fn a_refresh_rotates_the_token_into_the_store_and_the_session() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let service = refresh_service().await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths, Arc::clone(&store));
        // A session with the token the service will reject as already rotated.
        let old = SecretToken::new("access-1").unwrap();
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: old.clone() });

        let outcome = state.identity.refresh_after(&state, Some(&old)).await;

        assert_eq!(outcome, RefreshOutcome::Refreshed);
        let session = state.session().expect("a session");
        assert_eq!(session.token.expose(), "access-2");
        assert_eq!(store.load().as_deref(), Some("refresh-2"), "the rotated token is the stored one");
        assert!(!state.identity.sign_in_unreachable());
        let requests = service.requests();
        assert!(requests[0].body_text().contains("refresh_token=refresh-1"), "the stored token is presented");
    }

    #[tokio::test]
    async fn a_second_request_reuses_a_refresh_that_already_happened() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let service = refresh_service().await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths, store);
        let old = SecretToken::new("access-1").unwrap();
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: old.clone() });
        state.identity.refresh_after(&state, Some(&old)).await;

        // The second request still holds the old token; another request already rotated it.
        let outcome = state.identity.refresh_after(&state, Some(&old)).await;

        assert_eq!(outcome, RefreshOutcome::Refreshed, "the winner's result is reused");
        assert_eq!(service.requests().len(), 2, "no second rotation was sent");
        assert_eq!(state.session().unwrap().token.expose(), "access-2");
    }

    #[tokio::test]
    async fn an_unreachable_service_keeps_the_session_and_a_refusal_ends_it() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let down = Stub::start(vec![Reply::json(503, "")]).await;
        settings(&paths, &format!("{}/id", down.base));
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths.clone(), Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::Unreachable);
        assert!(state.signed_in(), "SC-62: the session is kept");
        assert!(state.identity.sign_in_unreachable(), "the paid routes read can't reach sign-in");
        assert_eq!(store.load().as_deref(), Some("refresh-1"), "the token is kept for a later try");

        // The service answers again with a refusal: the session is final and ends.
        let refused = Stub::start(vec![Reply::json(400, r#"{"error":"invalid_grant"}"#)]).await;
        settings_for(&paths, &refused).await;
        state.reload_connections();
        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::SignedOut);
        assert!(!state.signed_in(), "SC-52: a refused refresh signs the person out");
        assert!(store.load().is_none(), "the refresh token is deleted");
        assert!(!state.identity.sign_in_unreachable());
    }

    #[tokio::test]
    async fn sign_out_revokes_on_the_server_and_empties_the_store() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let revoke = Stub::start(vec![Reply::json(200, "{}")]).await;
        settings_for(&paths, &revoke).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths, Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        state.identity.sign_out(&state).await;

        assert!(!state.signed_in());
        assert!(store.load().is_none());
        let requests = revoke.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("POST", "/id/revoke"));
        assert!(requests[0].body_text().contains("token=refresh-1"));
    }

    #[tokio::test]
    async fn a_developer_session_cannot_sign_in_and_is_never_stored() {
        let dir = TempDir::new();
        let service = refresh_service().await;
        settings_for(&dir.paths(), &service).await;
        let store = Arc::new(MemoryStore::default());
        let developer = AccountSession { account_id: "acct-dev".into(), token: SecretToken::new("dev-token").unwrap() };
        let state = crate::AppState::with_identity(
            dir.paths(),
            Some(developer.clone()),
            Ai::with_local_url(DEAD_LOCAL),
            Arc::new(FakeClock::new(1_700_000_000, 0.0)),
            Arc::clone(&store) as Arc<dyn RefreshStore>,
        )
        .unwrap();
        assert!(state.identity.developer());

        let error = state.identity.sign_in(&state, &TestOpener::new(), Duration::from_millis(100), 0).await.err();

        assert_eq!(error, Some(SignInError::Disabled));
        assert_eq!(state.session(), Some(developer), "the developer session is untouched");
        assert!(store.load().is_none(), "nothing is persisted for the override");
        state.identity.sign_out(&state).await;
        assert!(state.signed_in(), "sign-out does not clear the developer's session either");
    }

    #[tokio::test]
    async fn a_missing_or_invalid_identity_section_is_named() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let store = Arc::new(MemoryStore::default());
        let state = state(paths.clone(), Arc::clone(&store));
        assert_eq!(state.identity.sign_in(&state, &TestOpener::new(), Duration::from_millis(100), 0).await.err(), Some(SignInError::NotConfigured));

        std::fs::write(paths.settings_file(), r#"{ "identity": { "issuer": "https://example.com/id", "client_id": "x" } }"#).unwrap();
        state.reload_connections();
        assert_eq!(state.connections().identity, Setup::Invalid { reason: "identity".into() });
        assert_eq!(state.identity.sign_in(&state, &TestOpener::new(), Duration::from_millis(100), 0).await.err(), Some(SignInError::Invalid));
    }
}
