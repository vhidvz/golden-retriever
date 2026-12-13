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
/// gives up: long enough to read the service's page and approve, short enough that a closed
/// browser does not leave the page waiting. The page also offers Cancel, which ends the
/// attempt at once.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// The identity service could not be used (SC-62): the session is kept and the paid
    /// routes read "can't reach sign-in" until a later attempt succeeds.
    Unreachable,
    /// The service refused the refresh token, so the session is ended (SC-52).
    SignedOut,
    /// A developer session (`BUDDY_ACCOUNT_*`) is never refreshed or replaced.
    Developer,
    /// No identity connection is configured, so the session cannot be renewed.
    NotConfigured,
    /// The identity connection's settings are invalid, so the session cannot be renewed.
    Invalid,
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
    /// One session mutation at a time: a refresh rotates the token, so two concurrent
    /// presentations of the same token would read to the service as theft and revoke the
    /// whole chain (RFC 9700, section 4.14); and a refresh or resume that began earlier must
    /// never write the session back after a sign-out, or replace the account a sign-in chose.
    refreshing: tokio::sync::Mutex<()>,
    /// The sign-in attempt waiting for its callback, so Cancel can end it at once.
    cancel: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The last refresh could not reach the identity service; the session is kept.
    unreachable: AtomicBool,
    /// The session came from `BUDDY_ACCOUNT_*`.
    developer: bool,
}

impl Identity {
    pub fn new(store: Arc<dyn RefreshStore>, developer: bool) -> Identity {
        Identity {
            store,
            refresh: Mutex::new(None),
            refreshing: tokio::sync::Mutex::new(()),
            cancel: Mutex::new(None),
            unreachable: AtomicBool::new(false),
            developer,
        }
    }

    /// Whether the session comes from `BUDDY_ACCOUNT_*`; sign-in is disabled while it is.
    pub fn developer(&self) -> bool {
        self.developer
    }

    /// Whether the last refresh could not reach the identity service (SC-62).
    pub fn sign_in_unreachable(&self) -> bool {
        self.unreachable.load(Ordering::SeqCst)
    }

    /// Whether a refresh token is held (this launch's, or one that could not be resumed at
    /// launch). The paid routes use it to tell "not signed in" from "a session exists but
    /// sign-in could not be reached yet".
    pub fn holds_refresh_token(&self) -> bool {
        self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()).is_some()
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

    /// Keeps a rotated refresh token at once: memory and the store. Called before anything
    /// that can fail after the service has already invalidated the presented token.
    fn remember(&self, token: SecretToken) {
        if let Err(error) = self.store.save(token.expose()) {
            // The error text never carries the token. Without a store the session still
            // lasts this launch; the note in the account page says so.
            warning!("{error}");
        }
        *self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(token);
    }

    /// Sets the session from a pair whose account is known. The refresh token is already kept.
    fn install(&self, state: &AppState, access: SecretToken, account_id: String) {
        *state.session.write().unwrap_or_else(|poison| poison.into_inner()) = Some(AccountSession { account_id, token: access });
        self.unreachable.store(false, Ordering::SeqCst);
        state.reload_connections();
    }

    /// Takes a fresh pair as the session. The access token goes to the state, the rotated
    /// refresh token to the store; the settings clients are rebuilt with the new header.
    fn adopt(&self, state: &AppState, tokens: Tokens) {
        self.remember(tokens.refresh);
        self.install(state, tokens.access, tokens.account_id);
    }

    /// Ends the session everywhere it is kept: the store, the state and the last server
    /// snapshot. A stale pass or balance must never sit beside "not signed in" (SC-52).
    fn clear(&self, state: &AppState) {
        self.store.delete();
        *self.refresh.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        *state.session.write().unwrap_or_else(|poison| poison.into_inner()) = None;
        state.account.forget_entitlements();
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
    ///
    /// A second attempt retires the first (its listener closes rather than waiting beside the
    /// new one), and [`Identity::cancel_sign_in`] ends a waiting attempt at once.
    pub async fn sign_in(&self, state: &AppState, opener: &dyn Opener, timeout: Duration, port: u16) -> Result<(), SignInError> {
        if self.developer {
            return Err(SignInError::Disabled);
        }
        let config = Identity::config(state)?;
        self.cancel_sign_in();
        let cancel = Arc::new(tokio::sync::Notify::new());
        *self.cancel.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::clone(&cancel));
        let outcome = async {
            let (attempt, authorize) = SignIn::begin_at(&config, port).await.map_err(SignInError::from)?;
            if let Err(error) = opener.open_url(&authorize) {
                warning!("could not open the sign-in page: {error}");
                return Err(SignInError::OpenFailed);
            }
            // Dropping the attempt on a cancel closes the loopback listener.
            tokio::select! {
                result = attempt.finish(timeout) => result.map_err(SignInError::from),
                () = cancel.notified() => Err(SignInError::Interrupted),
            }
        }
        .await;
        // Clear only our own handle: a later attempt may already have replaced it.
        {
            let mut slot = self.cancel.lock().unwrap_or_else(|poison| poison.into_inner());
            if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, &cancel)) {
                *slot = None;
            }
        }
        let tokens = outcome?;
        self.adopt_locked(state, tokens).await;
        info!("signed in");
        Ok(())
    }

    /// Ends a waiting sign-in attempt: its listener closes and its caller reads an
    /// interruption. The page's Cancel button uses this; a later attempt needs no notification.
    pub fn cancel_sign_in(&self) {
        if let Some(cancel) = self.cancel.lock().unwrap_or_else(|poison| poison.into_inner()).as_ref() {
            cancel.notify_one();
        }
    }

    /// Adopts a completed sign-in under the session lock: a refresh or launch resume that
    /// began earlier cannot overwrite the account the person just chose, and a sign-out
    /// cannot be undone by one.
    async fn adopt_locked(&self, state: &AppState, tokens: Tokens) {
        let _one_at_a_time = self.refreshing.lock().await;
        self.adopt(state, tokens);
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
        // A developer session is not ours to replace. Refreshing would rotate a stored token
        // and overwrite (or clear) the override the environment set.
        if self.developer {
            return RefreshOutcome::Developer;
        }
        let _one_at_a_time = self.refreshing.lock().await;
        if let (Some(rejected), Some(current)) = (rejected, state.session())
            && current.token != *rejected
        {
            return RefreshOutcome::Refreshed;
        }
        let config = match Identity::config(state) {
            Ok(config) => config,
            // A missing or invalid sign-in connection cannot renew a token, and trying again
            // will not change that: the caller reads the settings state's own words.
            Err(SignInError::Invalid) => return RefreshOutcome::Invalid,
            Err(_) => return RefreshOutcome::NotConfigured,
        };
        let Some(token) = self.refresh_token() else {
            self.clear(state);
            return RefreshOutcome::SignedOut;
        };
        let rotated = match buddy_identity::rotate(&config, &token).await {
            Ok(rotated) => rotated,
            // SC-62: the service could not be used; keep the session and say so until a
            // later attempt reaches it. A broken answer is the same kind of "not now".
            Err(error @ (IdentityError::Unreachable | IdentityError::Protocol(_))) => {
                info!("the session could not be refreshed: {error}");
                self.unreachable.store(true, Ordering::SeqCst);
                return RefreshOutcome::Unreachable;
            }
            // SC-52: the service refused the token (revoked, or a rotated token replayed).
            // That is final; the session ends and the store is emptied.
            Err(error) => {
                info!("the session was refused: {error}");
                self.clear(state);
                return RefreshOutcome::SignedOut;
            }
        };
        // The service has already invalidated the token just presented. Keep the rotated one
        // before the account read: if userinfo failed now and the old token were presented
        // again, the service would read a replayed chain and revoke it (RFC 9700 §4.14).
        self.remember(rotated.refresh);
        match buddy_identity::account_for(&config, &rotated.access).await {
            Ok(account_id) => {
                self.install(state, rotated.access, account_id);
                RefreshOutcome::Refreshed
            }
            Err(error) => {
                info!("the account of the rotated token could not be read: {error}");
                // The pair is valid and the rotated token is kept. When the account is
                // already known, its fresh access token is used too (the grant is the same
                // session); otherwise the next attempt renews from the stored token.
                if let Some(current) = state.session() {
                    *state.session.write().unwrap_or_else(|poison| poison.into_inner()) =
                        Some(AccountSession { account_id: current.account_id, token: rotated.access });
                    state.reload_connections();
                }
                self.unreachable.store(true, Ordering::SeqCst);
                RefreshOutcome::Unreachable
            }
        }
    }

    /// Retries a refresh that failed as unreachable, when one did. The account and models
    /// refresh buttons call this, so "retry later" does not need a chat attempt first. A
    /// session that could not be resumed at launch is retried the same way.
    pub async fn retry_if_unreachable(&self, state: &AppState) {
        if self.sign_in_unreachable() && self.holds_refresh_token() {
            let _ = self.refresh_after(state, None).await;
        }
    }

    /// Signs out: the local session ends first, then the refresh token is revoked on the
    /// server when it can be reached. A developer session is left alone.
    pub async fn sign_out(&self, state: &AppState) {
        if self.developer {
            return;
        }
        // The local session ends first, under the session lock: an in-flight refresh cannot
        // write it back, and a hung identity service cannot keep the token on this computer
        // while the person waits. The captured token is revoked afterwards, best effort.
        let token = {
            let _one_at_a_time = self.refreshing.lock().await;
            let token = self.refresh_token();
            self.clear(state);
            token
        };
        if let Some(token) = &token
            && let Ok(config) = Identity::config(state)
            && let Err(error) = buddy_identity::revoke(&config, token).await
        {
            // The local deletion already made the next launch signed out; the server's copy
            // is unreachable and will expire on its own.
            info!("could not revoke the session on the server: {error}");
        }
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
    use buddy_account::Entitlements;
    use buddy_ai::SignInState;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;
    use url::Url;

    /// A loopback address nothing listens on, for the app's unused local runtime.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

    /// A JSON answer whose body is split, with a pause before its second half: the request is
    /// recorded and the answer is in flight for `pause`.
    fn delayed_json(body: &str, pause: Duration) -> Reply {
        let split = body.len() / 2;
        let (first, second) = body.split_at(split);
        Reply {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            chunks: vec![first.as_bytes().to_vec(), second.as_bytes().to_vec()],
            pause,
            truncate: false,
        }
    }

    /// Waits for a stub to record a request, failing the test instead of hanging.
    async fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(tokio::time::Instant::now() < deadline, "the condition was not reached in time");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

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
    /// identity service. Each refresh reads the document before the token call and again
    /// before the account call, so the stub answers the document several times. It outlives
    /// this call: its server task keeps the listener alive.
    async fn settings_for(paths: &Paths, service: &Stub) {
        let document = discovery(&service.base);
        let discovery_stub =
            Stub::start(vec![Reply::json(200, &document), Reply::json(200, &document), Reply::json(200, &document), Reply::json(200, &document)])
                .await;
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

    // The token endpoint rotates before the account is read. A userinfo failure must keep the
    // rotated token, or the next attempt would replay the used one and the service would
    // revoke the chain (SC-52's replay case).
    #[tokio::test]
    async fn a_userinfo_failure_keeps_the_rotated_token() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let service = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2","scope":"openid offline_access"}"#,
            ),
            Reply::json(503, ""),
        ])
        .await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths.clone(), Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        let outcome = state.identity.refresh_after(&state, None).await;

        assert_eq!(outcome, RefreshOutcome::Unreachable);
        assert_eq!(store.load().as_deref(), Some("refresh-2"), "the rotated token is kept although the account read failed");
        assert_eq!(state.session().expect("a session").token.expose(), "access-2", "the account is known, so the fresh pair is used");
        assert!(state.signed_in());

        // The retry presents the rotated token, never the used one.
        let healthy = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-3","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-3","scope":"openid offline_access"}"#,
            ),
            Reply::json(200, r#"{"sub":"account-1"}"#),
        ])
        .await;
        settings_for(&paths, &healthy).await;
        state.reload_connections();
        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::Refreshed);
        assert!(healthy.requests()[0].body_text().contains("refresh_token=refresh-2"), "the rotated token is the one presented");
        assert_eq!(store.load().as_deref(), Some("refresh-3"));
    }

    // SC-62 at launch: a stored token whose service is down leaves no session, but the outage
    // is visible and the attempt is retried, not treated as "not signed in" forever.
    #[tokio::test]
    async fn a_launch_outage_is_visible_and_retried() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let down = Stub::start(vec![Reply::json(503, "")]).await;
        settings(&paths, &format!("{}/id", down.base));
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths.clone(), Arc::clone(&store));

        assert!(!state.identity.resume(&state).await, "the service is down");
        assert!(!state.signed_in());
        assert!(state.identity.sign_in_unreachable());
        assert!(state.identity.holds_refresh_token(), "the stored token is kept for a later try");
        assert_eq!(state.sign_in_state(), SignInState::Unreachable, "the outage is not 'not signed in'");

        let healthy = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2","scope":"openid offline_access"}"#,
            ),
            Reply::json(200, r#"{"sub":"account-1"}"#),
        ])
        .await;
        settings_for(&paths, &healthy).await;
        state.reload_connections();
        state.identity.retry_if_unreachable(&state).await;

        assert!(state.signed_in(), "the retry later resumes the session");
        assert_eq!(state.sign_in_state(), SignInState::SignedIn);
    }

    // A sign-in connection that is missing or invalid cannot be renewed by retrying: its own
    // state is named, and no outage flag is set.
    #[tokio::test]
    async fn a_broken_identity_connection_is_not_an_outage() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths.clone(), Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::NotConfigured);
        assert!(!state.identity.sign_in_unreachable(), "a missing section is not an outage");

        std::fs::write(paths.settings_file(), r#"{ "identity": { "issuer": "https://example.com/id", "client_id": "x" } }"#).unwrap();
        state.reload_connections();
        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::Invalid);
        assert!(!state.identity.sign_in_unreachable());
        assert!(state.signed_in(), "the session is kept either way");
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

    // The session lock is the authority: a refresh that began before a sign-out finishes
    // first, and the sign-out then ends the session it produced. The rotated token is the one
    // revoked, so the server's chain ends even when the refresh had already rotated it.
    #[tokio::test]
    async fn a_sign_out_cannot_be_undone_by_an_in_flight_refresh() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let token_body =
            r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2","scope":"openid offline_access"}"#;
        let service = Stub::start(vec![
            delayed_json(token_body, Duration::from_millis(150)),
            Reply::json(200, r#"{"sub":"account-1"}"#),
            Reply::json(200, "{}"),
        ])
        .await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths, Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        let refresh = state.identity.refresh_after(&state, None);
        let sign_out = async {
            wait_until(|| !service.requests().is_empty()).await;
            state.identity.sign_out(&state).await;
        };
        let (outcome, ()) = tokio::join!(refresh, sign_out);

        assert_eq!(outcome, RefreshOutcome::Refreshed, "the refresh finished first");
        assert!(!state.signed_in(), "the sign-out wins over the refresh that began before it");
        assert!(store.load().is_none(), "the session is gone from the store");
        let requests = service.requests();
        let revoke = requests.last().expect("the revoke was sent");
        assert_eq!(revoke.path, "/id/revoke");
        assert!(revoke.body_text().contains("token=refresh-2"), "the rotated token is revoked, ending the server's chain");
    }

    // Finding 2: the local session ends before the server is asked, so a hung or unreachable
    // identity service cannot leave the refresh token on this computer while the person waits.
    #[tokio::test]
    async fn sign_out_clears_locally_before_the_server_answers() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let document = discovery("http://127.0.0.1:9");
        let slow = Stub::start(vec![delayed_json(&document, Duration::from_millis(250))]).await;
        settings(&paths, &format!("{}/id", slow.base));
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-1").unwrap();
        let state = state(paths, Arc::clone(&store));
        *state.session.write().unwrap() = Some(AccountSession { account_id: "account-1".into(), token: SecretToken::new("access-1").unwrap() });

        let sign_out = state.identity.sign_out(&state);
        let observe = async {
            wait_until(|| !slow.requests().is_empty()).await;
            assert!(store.load().is_none(), "the store is cleared before the revoke answers");
            assert!(!state.signed_in(), "and the session is gone");
            assert_eq!(state.account.entitlements(), Entitlements::unknown(), "and the snapshot is forgotten");
        };
        let ((), ()) = tokio::join!(sign_out, observe);

        assert!(store.load().is_none());
        assert!(!state.signed_in());
    }

    // Finding 3: a closed browser no longer pins the page for the whole shipping bound, and
    // Cancel ends the attempt at once and closes the listener.
    #[tokio::test]
    async fn a_cancelled_sign_in_ends_at_once_and_closes_the_listener() {
        assert!(SIGN_IN_TIMEOUT <= Duration::from_secs(120), "the shipping bound must not leave the page waiting for minutes");
        let dir = TempDir::new();
        let paths = dir.paths();
        let service = Stub::start(vec![]).await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        let state = state(paths, Arc::clone(&store));
        let opener = TestOpener::new();

        let started = std::time::Instant::now();
        let sign_in = state.identity.sign_in(&state, &opener, SIGN_IN_TIMEOUT, 0);
        let cancel = async {
            wait_until(|| !opener.opened().is_empty()).await;
            state.identity.cancel_sign_in();
        };
        let (result, ()) = tokio::join!(sign_in, cancel);

        assert_eq!(result.err(), Some(SignInError::Interrupted));
        assert!(started.elapsed() < Duration::from_secs(5), "Cancel ends the attempt at once, not at the shipping bound");
        assert!(!state.signed_in());
        assert!(store.load().is_none());
        let authorize = opener.opened().remove(0);
        let redirect = Url::parse(&authorize.query_pairs().find(|(key, _)| key == "redirect_uri").expect("the authorize URL names its redirect").1)
            .expect("the redirect is a url");
        assert!(
            tokio::net::TcpStream::connect((redirect.host_str().expect("a host"), redirect.port().expect("a port"))).await.is_err(),
            "the listener is closed when the attempt is cancelled"
        );
    }

    // The launch resume and a fresh sign-in are serialized: the resume installs its account
    // first, then the sign-in replaces it. The store ends with the sign-in's token, never the
    // slower resume's.
    #[tokio::test]
    async fn a_slow_resume_cannot_replace_a_fresh_sign_in() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let token_body = r#"{"access_token":"access-old","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-old-2","scope":"openid offline_access"}"#;
        let service = Stub::start(vec![delayed_json(token_body, Duration::from_millis(150)), Reply::json(200, r#"{"sub":"account-old"}"#)]).await;
        settings_for(&paths, &service).await;
        let store = Arc::new(MemoryStore::default());
        store.save("refresh-old-1").unwrap();
        let state = state(paths, Arc::clone(&store));

        let resume = state.identity.resume(&state);
        let sign_in = async {
            wait_until(|| !service.requests().is_empty()).await;
            state
                .identity
                .adopt_locked(
                    &state,
                    Tokens {
                        access: SecretToken::new("access-new").unwrap(),
                        access_expires_at: 0,
                        refresh: SecretToken::new("refresh-new").unwrap(),
                        account_id: "account-new".into(),
                    },
                )
                .await;
        };
        let (resumed, ()) = tokio::join!(resume, sign_in);

        assert!(resumed, "the resume finished first");
        let session = state.session().expect("a session");
        assert_eq!(session.account_id, "account-new", "the sign-in wins over the slower resume");
        assert_eq!(session.token.expose(), "access-new");
        assert_eq!(store.load().as_deref(), Some("refresh-new"), "the store holds the sign-in's token");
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
        assert_eq!(state.session(), Some(developer.clone()), "the developer session is untouched");
        assert!(store.load().is_none(), "nothing is persisted for the override");

        // A 401 behind a developer session never rotates a stored token or ends the override.
        assert_eq!(state.identity.refresh_after(&state, None).await, RefreshOutcome::Developer);
        assert_eq!(state.session(), Some(developer), "the refresh path leaves the override alone");
        assert!(store.load().is_none(), "and stores nothing");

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
