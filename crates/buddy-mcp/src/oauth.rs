//! Remote-server sign-in: the MCP authorization profile through the SDK's OAuth state machine.
//!
//! Protected-resource discovery, authorization-server discovery, dynamic client registration,
//! PKCE (S256), the `resource` indicator and token refresh all live in `rmcp::transport::auth`;
//! this module supplies what is the app's own: the OS credential store (one entry per server,
//! never a file), the loopback listener and the localized return page (D-036), and the
//! browser seam a test substitutes. A token is a secret: no type or error here prints one.

use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationRequest, CredentialRefreshGuard, CredentialStore, InMemoryStateStore, OAuthState,
    StoredCredentials,
};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

/// How long one connection may take to send its request head; a port probe must not hold the
/// callback path hostage.
const CONNECTION_READ_BOUND: Duration = Duration::from_secs(5);
const MAX_REQUEST_HEAD: usize = 16 * 1024;
/// The service name every entry of this app is filed under, as for the account session (D-015).
const SERVICE: &str = "io.github.vhidvz.golden-retriever";

/// Where one remote server's OAuth credentials are kept between launches. The app ships
/// [`KeyringStore`]; a test substitutes [`MemoryStore`] so no real credential store is touched.
pub trait CredentialBackend: Send + Sync {
    /// The serialized credentials for one server, or `None` when absent or unreadable.
    fn load(&self, server: &str) -> Option<String>;
    /// Persists the serialized credentials, replacing any earlier entry.
    fn save(&self, server: &str, value: &str) -> Result<(), String>;
    /// Removes the entry. A missing entry or an unreachable store is not an error.
    fn delete(&self, server: &str);
}

/// The credentials in the OS credential store: the Windows Credential Manager, the macOS
/// Keychain or the Secret Service on Linux.
#[derive(Debug, Default)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(&self, server: &str) -> Result<keyring::v1::Entry, String> {
        keyring::v1::Entry::new(SERVICE, &format!("mcp-oauth:{server}")).map_err(|error| format!("the credential store is not available: {error}"))
    }
}

impl CredentialBackend for KeyringStore {
    fn load(&self, server: &str) -> Option<String> {
        self.entry(server).ok()?.get_password().ok()
    }

    fn save(&self, server: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return Err("empty credentials are never stored".into());
        }
        self.entry(server)?.set_password(value).map_err(|error| format!("the credential store refused the entry: {error}"))
    }

    fn delete(&self, server: &str) {
        if let Ok(entry) = self.entry(server) {
            let _ = entry.delete_credential();
        }
    }
}

/// An in-memory backend for tests and the scenario seam.
#[derive(Debug, Default)]
pub struct MemoryStore {
    entries: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    /// Whether a server has stored credentials.
    pub fn has(&self, server: &str) -> bool {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(server)
    }

    /// The stored JSON for one server, for a test that checks what was kept.
    pub fn stored(&self, server: &str) -> Option<String> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(server).cloned()
    }
}

impl CredentialBackend for MemoryStore {
    fn load(&self, server: &str) -> Option<String> {
        self.stored(server)
    }

    fn save(&self, server: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return Err("empty credentials are never stored".into());
        }
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(server.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, server: &str) {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(server);
    }
}

/// Opens a page in the person's browser. The app passes its shell opener; a test records the
/// authorization URL and follows it as a browser would.
pub trait Opener: Send + Sync {
    fn open_url(&self, url: &Url) -> Result<(), String>;
}

/// Why an authorization attempt did not finish, as a contract code and a log-only detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthError {
    pub code: &'static str,
    pub detail: String,
}

impl OAuthError {
    fn unauthorized(detail: impl Into<String>) -> OAuthError {
        OAuthError { code: "unauthorized", detail: detail.into() }
    }

    fn unreachable(detail: impl Into<String>) -> OAuthError {
        OAuthError { code: "unreachable", detail: detail.into() }
    }
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(current) = source {
        text.push_str(": ");
        text.push_str(&current.to_string());
        source = current.source();
    }
    text
}

fn map_auth_error(error: &AuthError) -> OAuthError {
    let detail = error_chain(error);
    match error {
        AuthError::HttpError(_) | AuthError::DiscoveryRequestFailed { .. } => OAuthError::unreachable(detail),
        _ => OAuthError::unauthorized(detail),
    }
}

/// One lock per server, held across a refresh so two concurrent calls never present the same
/// refresh token at once (the service would read the second as theft and revoke the chain).
fn refresh_lock(server: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(map.entry(server.to_string()).or_default())
}

/// The SDK's credential store over one entry of [`CredentialBackend`].
struct ServerStore {
    backend: Arc<dyn CredentialBackend>,
    server: String,
    guard: Arc<tokio::sync::Mutex<()>>,
}

impl ServerStore {
    fn new(backend: Arc<dyn CredentialBackend>, server: &str) -> ServerStore {
        ServerStore { backend, server: server.to_string(), guard: refresh_lock(server) }
    }
}

#[async_trait::async_trait]
impl CredentialStore for ServerStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        match self.backend.load(&self.server) {
            None => Ok(None),
            Some(text) => {
                serde_json::from_str(&text).map(Some).map_err(|_| AuthError::CredentialStoreError("stored credentials could not be read".into()))
            }
        }
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let text = serde_json::to_string(&credentials).map_err(|_| AuthError::CredentialStoreError("credentials could not be encoded".into()))?;
        self.backend.save(&self.server, &text).map_err(AuthError::CredentialStoreError)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.backend.delete(&self.server);
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let guard = Arc::clone(&self.guard).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }
}

/// The HTTP client for remote MCP servers and their metadata: the system TLS stack and proxy
/// (the workspace's reqwest), no connection reuse stalls and no redirect following, so a
/// bearer token is never forwarded to another origin.
fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("the MCP HTTP client builds")
}

async fn manager(server: &str, url: &str, store: &Arc<dyn CredentialBackend>) -> Result<AuthorizationManager, OAuthError> {
    let mut manager = AuthorizationManager::new(url).await.map_err(|error| map_auth_error(&error))?;
    manager.set_credential_store(ServerStore::new(Arc::clone(store), server));
    manager.set_state_store(InMemoryStateStore::new());
    Ok(manager)
}

/// An authorized HTTP client for one server, loading stored credentials when there are any.
/// With none, the server is tried without a token: a public server connects, and a protected
/// one answers 401 so the caller can start [`authorize_interactive`].
pub(crate) async fn authorized_client(
    server: &str,
    url: &str,
    store: &Arc<dyn CredentialBackend>,
) -> Result<AuthClient<reqwest::Client>, OAuthError> {
    let mut manager = manager(server, url, store).await?;
    manager.initialize_from_store().await.map_err(|error| map_auth_error(&error))?;
    Ok(AuthClient::new(http_client(), manager))
}

/// The person-facing part of an authorization attempt: who opens the browser, the app's
/// language for the loopback page (D-036) and how long the callback is awaited.
pub(crate) struct Interactive<'a> {
    pub opener: &'a dyn Opener,
    pub language: Option<&'a str>,
    pub timeout: Duration,
}

/// Runs the OAuth authorization-code flow with PKCE in the system browser: discovers the
/// metadata (seeded by the server's challenge when there is one), registers the app as a
/// public client, opens the authorization page and saves the token pair to the credential
/// store when the one loopback callback returns.
pub(crate) async fn authorize_interactive(
    server: &str,
    url: &str,
    store: &Arc<dyn CredentialBackend>,
    interactive: &Interactive<'_>,
    challenge: Option<&str>,
    scopes: &[String],
) -> Result<(), OAuthError> {
    let manager = manager(server, url, store).await?;
    let callback = CallbackListener::bind().await?;
    let mut state = OAuthState::Unauthorized(manager);
    let mut request = AuthorizationRequest::new(callback.redirect_uri()).with_client_name("Golden Retriever").with_application_type("native");
    if let Some(challenge) = challenge {
        request = request.with_challenge(challenge);
    }
    if !scopes.is_empty() {
        request = request.with_scopes(scopes.iter().cloned());
    }
    state.start_authorization(request).await.map_err(|error| map_auth_error(&error))?;
    let address = state.get_authorization_url().await.map_err(|error| map_auth_error(&error))?;
    let address = Url::parse(&address).map_err(|error| OAuthError::unauthorized(format!("the authorization address was not a url: {error}")))?;
    interactive.opener.open_url(&address).map_err(|error| OAuthError::unauthorized(format!("the sign-in page could not be opened: {error}")))?;
    let pending = callback.wait(interactive.timeout, interactive.language).await?;
    let outcome = state.handle_callback_url(&pending.url).await;
    pending.answer(outcome.is_ok()).await;
    outcome.map_err(|error| map_auth_error(&error))
}

/// Forgets a removed server's stored credentials.
pub fn forget(server: &str, store: &dyn CredentialBackend) {
    store.delete(server);
}

/// Removes any stored token for `server` from a diagnostic line before it reaches the log.
/// A server may echo a request header in its own error body; the token is still never logged.
pub(crate) fn redact(store: &dyn CredentialBackend, server: &str, mut text: String) -> String {
    let Some(stored) = store.load(server) else { return text };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&stored) else { return text };
    let Some(tokens) = value.get("token_response") else { return text };
    for key in ["access_token", "refresh_token"] {
        let Some(token) = tokens.get(key).and_then(|token| token.as_str()).filter(|token| !token.is_empty()) else { continue };
        text = text.replace(token, "[redacted]");
    }
    text
}

/// The loopback listener for the one callback, on the IPv4 loopback literal and an ephemeral
/// port (RFC 8252, section 7.3). It closes when the attempt ends, whatever its outcome.
struct CallbackListener {
    listener: TcpListener,
    redirect_uri: String,
}

impl CallbackListener {
    async fn bind() -> Result<CallbackListener, OAuthError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| OAuthError::unauthorized(format!("no loopback port could be bound: {error}")))?;
        let address = listener.local_addr().map_err(|error| OAuthError::unauthorized(format!("the loopback address could not be read: {error}")))?;
        Ok(CallbackListener { listener, redirect_uri: format!("http://{address}/callback") })
    }

    fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    async fn wait(self, timeout: Duration, language: Option<&str>) -> Result<PendingCallback, OAuthError> {
        match tokio::time::timeout(timeout, self.accept(language)).await {
            Ok(result) => result,
            Err(_) => Err(OAuthError::unauthorized("the sign-in did not finish in time")),
        }
    }

    async fn accept(&self, language: Option<&str>) -> Result<PendingCallback, OAuthError> {
        loop {
            let (mut stream, _) =
                self.listener.accept().await.map_err(|error| OAuthError::unauthorized(format!("the loopback listener stopped: {error}")))?;
            let head = match tokio::time::timeout(CONNECTION_READ_BOUND, read_request_head(&mut stream)).await {
                Ok(Some(head)) => head,
                _ => continue,
            };
            let language = Language::of(&head, language);
            let Some(target) = request_target(&head) else {
                write_page(&mut stream, 400, &failure_page(language)).await;
                continue;
            };
            let (path, query) = match target.split_once('?') {
                Some((path, query)) => (path, query),
                None => (target, ""),
            };
            if path != "/callback" {
                write_page(&mut stream, 404, &not_found_page(language)).await;
                continue;
            }
            let url = if query.is_empty() { self.redirect_uri.clone() } else { format!("{}?{query}", self.redirect_uri) };
            return Ok(PendingCallback { url, stream, language });
        }
    }
}

/// The browser's one callback request, answered once the flow has decided whether it worked.
struct PendingCallback {
    url: String,
    stream: TcpStream,
    language: Language,
}

impl PendingCallback {
    async fn answer(mut self, ok: bool) {
        let page = if ok { success_page(self.language) } else { failure_page(self.language) };
        write_page(&mut self.stream, if ok { 200 } else { 400 }, &page).await;
    }
}

async fn read_request_head(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    while buffer.len() < MAX_REQUEST_HEAD {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    if buffer.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&buffer).into_owned())
}

fn request_target(head: &str) -> Option<&str> {
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if !method.eq_ignore_ascii_case("GET") {
        return None;
    }
    parts.next()
}

async fn write_page(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

/// The language of the loopback page: the app's own language when it names one (D-036),
/// otherwise the browser's ranked `Accept-Language` (RFC 9110, section 12.5.4).
#[derive(Clone, Copy)]
enum Language {
    English,
    Persian,
}

impl Language {
    fn of(head: &str, app_language: Option<&str>) -> Language {
        if let Some(language) = app_language.and_then(Language::of_tag) {
            return language;
        }
        let preferred = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("accept-language").then_some(value)
        });
        let Some(value) = preferred else { return Language::English };
        let mut best: Option<(f32, Language)> = None;
        for item in value.split(',') {
            let mut parts = item.split(';');
            let Some(language) = parts.next().and_then(Language::of_tag) else { continue };
            let quality = parts
                .filter_map(|parameter| {
                    let parameter = parameter.trim();
                    parameter.strip_prefix("q=").or_else(|| parameter.strip_prefix("Q="))
                })
                .find_map(|value| value.parse::<f32>().ok())
                .unwrap_or(1.0);
            if quality <= 0.0 {
                continue;
            }
            if best.is_none_or(|(best_quality, _)| quality > best_quality) {
                best = Some((quality, language));
            }
        }
        best.map_or(Language::English, |(_, language)| language)
    }

    fn of_tag(tag: &str) -> Option<Language> {
        let tag = tag.trim().to_ascii_lowercase();
        if tag == "fa" || tag.starts_with("fa-") {
            Some(Language::Persian)
        } else if tag == "en" || tag.starts_with("en-") {
            Some(Language::English)
        } else {
            None
        }
    }
}

fn success_page(language: Language) -> String {
    match language {
        Language::English => page("en", "ltr", "Connected", "You can return to Golden Retriever."),
        Language::Persian => page("fa", "rtl", "متصل شد", "می‌توانید به گلدن ریتریور برگردید."),
    }
}

fn failure_page(language: Language) -> String {
    match language {
        Language::English => page("en", "ltr", "Sign-in did not complete", "Return to the app and try again."),
        Language::Persian => page("fa", "rtl", "ورود انجام نشد", "به برنامه برگردید و دوباره تلاش کنید."),
    }
}

fn not_found_page(language: Language) -> String {
    match language {
        Language::English => page("en", "ltr", "Not found", "The app is not waiting for this page."),
        Language::Persian => page("fa", "rtl", "پیدا نشد", "برنامه منتظر این صفحه نیست."),
    }
}

fn page(language: &str, direction: &str, title: &str, line: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"{language}\" dir=\"{direction}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title></head>\
         <body style=\"margin: 4rem auto; max-width: 30rem; padding: 0 1rem; font-family: system-ui, sans-serif; text-align: center;\">\
         <h1 style=\"font-size: 1.4rem;\">{title}</h1><p>{line}</p></body></html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_callback_page_follows_the_apps_language_first() {
        assert!(matches!(Language::of("Accept-Language: en-US,en;q=0.9\r\n", Some("fa")), Language::Persian));
        let page = failure_page(Language::Persian);
        assert!(page.contains("dir=\"rtl\"") && page.contains("ورود انجام نشد"));
        assert!(success_page(Language::English).contains("Connected"));
    }

    #[test]
    fn the_browsers_languages_are_ranked_by_quality() {
        assert!(matches!(Language::of("Accept-Language: en;q=0.4,fa;q=0.9\r\n", None), Language::Persian));
        assert!(matches!(Language::of("Accept-Language: fa;q=0,en;q=0.5\r\n", None), Language::English));
        assert!(matches!(Language::of("Accept-Language: de\r\n", None), Language::English));
    }

    #[test]
    fn the_memory_store_round_trips_one_server() {
        let store = MemoryStore::new();
        assert!(store.load("a").is_none());
        store.save("a", "{\"one\":1}").expect("saved");
        store.save("b", "{\"two\":2}").expect("saved");
        assert_eq!(store.load("a").as_deref(), Some("{\"one\":1}"));
        store.delete("a");
        assert!(store.load("a").is_none());
        assert!(store.has("b"));
        assert!(store.save("c", "").is_err(), "empty credentials are never stored");
    }

    #[test]
    fn a_diagnostic_line_never_keeps_a_stored_token() {
        let store = MemoryStore::new();
        store
            .save("remote", r#"{"client_id":"c","token_response":{"access_token":"access-SECRET","refresh_token":"refresh-SECRET"}}"#)
            .expect("saved");
        let line = redact(&store, "remote", "server echoed Bearer access-SECRET and refresh-SECRET".into());
        assert!(!line.contains("SECRET"), "{line}");
        assert!(line.contains("[redacted]"));
    }
}
