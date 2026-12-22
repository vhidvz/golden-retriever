//! Remote-server sign-in: the MCP authorization profile through the SDK's OAuth state machine.
//!
//! Protected-resource discovery, authorization-server discovery, dynamic client registration,
//! PKCE (S256), the `resource` indicator and token refresh all live in `rmcp::transport::auth`;
//! this module supplies what is the app's own: the OS credential store (one resource-bound entry
//! per server, never a file), the loopback listener and the localized return page (D-036), the
//! browser seam a test substitutes, and endpoint/TLS checks around the discovered metadata. A
//! token is a secret: no type or error here prints one.

use futures_util::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationMetadata, AuthorizationRequest, AuthorizationSession, CredentialRefreshGuard,
    CredentialStore, InMemoryStateStore, OAuthAddressPolicy, OAuthHttpClient, OAuthHttpClientError, OAuthHttpClientFuture, OAuthHttpRedirectPolicy,
    OAuthHttpRequest, StoredCredentials, WWWAuthenticateParams,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::{Host, Url};

/// How long one connection may take to send its request head; a port probe must not hold the
/// callback path hostage.
const CONNECTION_READ_BOUND: Duration = Duration::from_secs(5);
const MAX_REQUEST_HEAD: usize = 16 * 1024;
/// How long metadata discovery or client registration may take before the attempt gives up.
const DISCOVERY_BOUND: Duration = Duration::from_secs(15);
/// How long the code-for-token exchange may take after the callback arrives.
const TOKEN_EXCHANGE_BOUND: Duration = Duration::from_secs(30);
/// The service name every entry of this app is filed under, as for the account session (D-015).
const SERVICE: &str = "io.github.vhidvz.golden-retriever";
/// The non-secret index of servers that hold credentials. `@` cannot appear in a server name.
const INDEX_KEY: &str = "@index";
/// A Windows Credential Manager password is stored as UTF-16 and limited to 2560 bytes, so each
/// chunk stays under 1280 UTF-16 code units (1000 units leaves room for the header).
const CHUNK_UTF16_UNITS: usize = 1000;
/// The largest OAuth HTTP response body this client buffers.
const MAX_OAUTH_BODY: usize = 1024 * 1024;

/// Where one remote server's OAuth credentials are kept between launches. The app ships
/// [`KeyringStore`]; a test substitutes [`MemoryStore`] so no real credential store is touched.
pub trait CredentialBackend: Send + Sync {
    /// The stored value for one account (a server name, or the index), or `None` when absent.
    fn load(&self, account: &str) -> Option<String>;
    /// Persists the value, replacing any earlier entry.
    fn save(&self, account: &str, value: &str) -> Result<(), String>;
    /// Removes the entry. A missing entry or an unreachable store is not an error.
    fn delete(&self, account: &str);
}

/// The credentials in the OS credential store: the Windows Credential Manager, the macOS
/// Keychain or the Secret Service on Linux. A value longer than one entry allows is split
/// across numbered entries; the primary entry holds only a short header.
#[derive(Debug, Default)]
pub struct KeyringStore;

impl KeyringStore {
    fn entry(account: &str) -> Result<keyring::v1::Entry, String> {
        keyring::v1::Entry::new(SERVICE, &format!("mcp-oauth:{account}")).map_err(|error| format!("the credential store is not available: {error}"))
    }

    fn chunk_entry(account: &str, generation: u64, index: usize) -> Result<keyring::v1::Entry, String> {
        keyring::v1::Entry::new(SERVICE, &format!("mcp-oauth:{account}#{generation}-{index}"))
            .map_err(|error| format!("the credential store is not available: {error}"))
    }
}

/// Splits a value into pieces that each fit one Windows credential entry, without breaking a
/// Unicode scalar (a non-BMP scalar counts as a surrogate pair in UTF-16).
fn chunk_text(value: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut units = 0usize;
    for ch in value.chars() {
        let width = ch.len_utf16();
        if units + width > CHUNK_UTF16_UNITS && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            units = 0;
        }
        current.push(ch);
        units += width;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn parse_chunk_header(primary: &str) -> Option<(u64, usize)> {
    let rest = primary.strip_prefix("chunks:")?;
    let (generation, count) = rest.split_once(':')?;
    let generation = generation.parse().ok()?;
    let count: usize = count.parse().ok()?;
    (1..=256).contains(&count).then_some((generation, count))
}

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    nanos ^ NEXT.fetch_add(1, Ordering::Relaxed).rotate_left(17) | 1
}

impl CredentialBackend for KeyringStore {
    fn load(&self, account: &str) -> Option<String> {
        let primary = KeyringStore::entry(account).ok()?.get_password().ok()?;
        let Some((generation, count)) = parse_chunk_header(&primary) else { return Some(primary) };
        let mut value = String::new();
        for index in 0..count {
            let chunk = KeyringStore::chunk_entry(account, generation, index).ok()?.get_password().ok()?;
            value.push_str(&chunk);
        }
        Some(value)
    }

    fn save(&self, account: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return Err("empty credentials are never stored".into());
        }
        let previous = KeyringStore::entry(account).ok().and_then(|entry| entry.get_password().ok()).and_then(|primary| parse_chunk_header(&primary));
        let generation = next_generation();
        let chunks = chunk_text(value);
        let cleanup = |written: usize| {
            for index in 0..written {
                if let Ok(entry) = KeyringStore::chunk_entry(account, generation, index) {
                    let _ = entry.delete_credential();
                }
            }
        };
        for (index, chunk) in chunks.iter().enumerate() {
            let entry = match KeyringStore::chunk_entry(account, generation, index) {
                Ok(entry) => entry,
                Err(error) => {
                    cleanup(index);
                    return Err(error);
                }
            };
            if let Err(error) = entry.set_password(chunk) {
                cleanup(index);
                return Err(format!("the credential store refused the entry: {error}"));
            }
        }
        let header = format!("chunks:{generation}:{}", chunks.len());
        let primary = match KeyringStore::entry(account) {
            Ok(entry) => entry,
            Err(error) => {
                cleanup(chunks.len());
                return Err(error);
            }
        };
        if let Err(error) = primary.set_password(&header) {
            cleanup(chunks.len());
            return Err(format!("the credential store refused the entry: {error}"));
        }
        if let Some((old_generation, old_count)) = previous
            && old_generation != generation
        {
            for index in 0..old_count {
                if let Ok(entry) = KeyringStore::chunk_entry(account, old_generation, index) {
                    let _ = entry.delete_credential();
                }
            }
        }
        Ok(())
    }

    fn delete(&self, account: &str) {
        let previous = KeyringStore::entry(account).ok().and_then(|entry| entry.get_password().ok()).and_then(|primary| parse_chunk_header(&primary));
        if let Some((generation, count)) = previous {
            for index in 0..count {
                if let Ok(entry) = KeyringStore::chunk_entry(account, generation, index) {
                    let _ = entry.delete_credential();
                }
            }
        }
        if let Ok(entry) = KeyringStore::entry(account) {
            let _ = entry.delete_credential();
        }
    }
}

/// An in-memory backend for tests and the scenario seam. Its `Debug` never prints values.
#[derive(Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<String, String>>,
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<String> = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).keys().cloned().collect();
        formatter.debug_struct("MemoryStore").field("accounts", &keys).finish()
    }
}

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    /// Whether an account (a server name, or the index) has a stored value.
    pub fn has(&self, account: &str) -> bool {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(account)
    }

    /// The stored JSON for one account, for a test that checks what was kept.
    pub fn stored(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(account).cloned()
    }
}

impl CredentialBackend for MemoryStore {
    fn load(&self, account: &str) -> Option<String> {
        self.stored(account)
    }

    fn save(&self, account: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return Err("empty credentials are never stored".into());
        }
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(account);
    }
}

/// Opens a page in the person's browser. The app passes its shell opener; a test records the
/// authorization URL and follows it as a browser would.
pub trait Opener: Send + Sync {
    fn open_url(&self, url: &Url) -> Result<(), String>;
}

/// A scope upgrade the server asked for, carried to the next interactive connection or tool
/// list. The challenge is the server's `WWW-Authenticate` header; it carries no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepUpRequest {
    pub challenge: String,
    pub scopes: Vec<String>,
}

/// Extracts the required scopes from a `WWW-Authenticate` challenge.
pub(crate) fn step_up_from_challenge(challenge: &str, url: &str) -> StepUpRequest {
    let scopes = Url::parse(url)
        .ok()
        .map(|base| WWWAuthenticateParams::parse(challenge, &base))
        .and_then(|params| params.scope)
        .map(|scope| scope.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    StepUpRequest { challenge: challenge.to_string(), scopes }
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
        AuthError::HttpError(_) | AuthError::DiscoveryRequestFailed { .. } | AuthError::TokenRefreshFailed(_) => OAuthError::unreachable(detail),
        _ => OAuthError::unauthorized(detail),
    }
}

fn loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(name)) => name.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// TLS is required except for a loopback development endpoint; no URL carrying a credential
/// is accepted as an OAuth endpoint.
fn secure_endpoint(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() || url.host().is_none() {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => loopback_url(url),
        _ => false,
    }
}

fn validate_endpoint(raw: &str, what: &str, policy: &OAuthAddressPolicy) -> Result<(), OAuthError> {
    let url = Url::parse(raw).map_err(|error| OAuthError::unauthorized(format!("the {what} is not a url: {error}")))?;
    if !secure_endpoint(&url) || !policy.allows_url(&url) {
        return Err(OAuthError::unauthorized(format!("the {what} is not an allowed https or loopback http address")));
    }
    Ok(())
}

fn validate_metadata(metadata: &AuthorizationMetadata, policy: &OAuthAddressPolicy) -> Result<(), OAuthError> {
    validate_endpoint(&metadata.authorization_endpoint, "authorization endpoint", policy)?;
    validate_endpoint(&metadata.token_endpoint, "token endpoint", policy)?;
    if let Some(registration) = &metadata.registration_endpoint {
        validate_endpoint(registration, "registration endpoint", policy)?;
    }
    Ok(())
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(addr) => addr.is_private(),
        IpAddr::V6(addr) => (addr.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// The address policy for one remote server: a loopback base reaches loopback metadata, a
/// private-network resource (or a corporate hostname resolving private) reaches private
/// authorization servers, and a public resource reaches public addresses only. Link-local and
/// reserved addresses are never allowed.
async fn policy_for(base_url: &Url) -> OAuthAddressPolicy {
    let mut policy = OAuthAddressPolicy::new(base_url);
    if let Some(Host::Domain(domain)) = base_url.host() {
        let host = domain.to_string();
        let port = base_url.port_or_known_default().unwrap_or(443);
        let private = tokio::task::spawn_blocking(move || {
            (host.as_str(), port).to_socket_addrs().ok().is_some_and(|addrs| addrs.into_iter().any(|addr| is_private_ip(addr.ip())))
        })
        .await
        .unwrap_or(false);
        if private {
            policy = policy.allowing_private_addresses();
        }
    }
    policy
}

/// Resolves DNS for one OAuth request target and filters its addresses by the policy; any
/// other name (a configured proxy) resolves normally, because the proxy checks its own target.
struct TargetResolver {
    host: String,
    policy: OAuthAddressPolicy,
}

impl Resolve for TargetResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let lookup = name.as_str().to_owned();
        let filter = lookup.eq_ignore_ascii_case(&self.host);
        let policy = self.policy;
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || (lookup.as_str(), 0).to_socket_addrs())
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?;
            let addresses: Vec<SocketAddr> =
                if filter { addrs.filter(|address| policy.allows_resolved_ip(address.ip())).collect() } else { addrs.collect() };
            if addresses.is_empty() {
                return Err(Box::new(std::io::Error::other("no allowed address for the OAuth endpoint")) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// The HTTP client for remote MCP requests: the system TLS stack and proxy, no connection
/// reuse stalls, no redirect following, and no proxy for a loopback endpoint (the platform
/// rule: loopback is always reached directly).
fn http_client(url: &str) -> reqwest::Client {
    let mut builder =
        reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).pool_max_idle_per_host(0).redirect(reqwest::redirect::Policy::none());
    if Url::parse(url).is_ok_and(|parsed| loopback_url(&parsed)) {
        builder = builder.no_proxy();
    }
    builder.build().expect("the MCP HTTP client builds")
}

/// The OAuth HTTP operations (metadata, registration, token): same TLS/proxy policy as MCP
/// requests, endpoint scheme and address policy validated, and redirect targets kept on the
/// same allowed host.
struct OAuthHttp {
    policy: OAuthAddressPolicy,
}

impl OAuthHttp {
    fn new(policy: OAuthAddressPolicy) -> OAuthHttp {
        OAuthHttp { policy }
    }
}

impl OAuthHttpClient for OAuthHttp {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let OAuthHttpRequest { request, redirect_policy, timeout, .. } = request;
            let uri = request.uri().to_string();
            let parsed = Url::parse(&uri).map_err(|error| Box::new(error) as OAuthHttpClientError)?;
            if !secure_endpoint(&parsed) || !self.policy.allows_url(&parsed) {
                return Err(Box::new(std::io::Error::other("OAuth endpoint is not allowed")) as OAuthHttpClientError);
            }
            let host = parsed.host_str().map(str::to_string);
            let policy = self.policy;
            let redirect_host = host.clone();
            let follow = matches!(redirect_policy, OAuthHttpRedirectPolicy::Follow);
            let mut builder = reqwest::Client::builder()
                .timeout(timeout.unwrap_or(Duration::from_secs(30)))
                .connect_timeout(Duration::from_secs(10))
                .redirect(match redirect_policy {
                    OAuthHttpRedirectPolicy::Follow => reqwest::redirect::Policy::custom(move |attempt| {
                        if attempt.previous().len() >= 10 {
                            return attempt.error(std::io::Error::other("too many redirects"));
                        }
                        let target = attempt.url();
                        if secure_endpoint(target) && policy.allows_url(target) && target.host_str() == redirect_host.as_deref() {
                            attempt.follow()
                        } else {
                            attempt.error(std::io::Error::other("redirect outside the OAuth endpoint host"))
                        }
                    }),
                    _ => reqwest::redirect::Policy::none(),
                });
            if let Some(host) = host {
                builder = builder.dns_resolver(TargetResolver { host, policy });
            }
            if loopback_url(&parsed) {
                builder = builder.no_proxy();
            }
            let _ = follow;
            let client = builder.build().map_err(|error| Box::new(error) as OAuthHttpClientError)?;
            let request = reqwest::Request::try_from(request).map_err(|error| Box::new(error) as OAuthHttpClientError)?;
            let response = client.execute(request).await.map_err(|error| Box::new(error) as OAuthHttpClientError)?;
            let status = response.status();
            let version = response.version();
            let headers = response.headers().clone();
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|error| Box::new(error) as OAuthHttpClientError)?;
                if body.len() + chunk.len() > MAX_OAUTH_BODY {
                    return Err(Box::new(std::io::Error::other("OAuth response body too large")) as OAuthHttpClientError);
                }
                body.extend_from_slice(&chunk);
            }
            let mut response = http::Response::builder().status(status).version(version);
            for (name, value) in headers.iter() {
                response = response.header(name, value);
            }
            response.body(body).map_err(|error| Box::new(error) as OAuthHttpClientError)
        })
    }
}

/// The stored entry is bound to the resource URL it was issued for, so editing a server's URL
/// under the same name can never send the old bearer or refresh token to the new origin.
#[derive(Serialize, Deserialize)]
struct StoredEntry {
    resource: String,
    credentials: StoredCredentials,
}

fn parse_entry(text: &str) -> Option<StoredEntry> {
    serde_json::from_str(text).ok()
}

fn index_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn index_entries(backend: &dyn CredentialBackend) -> BTreeMap<String, String> {
    backend.load(INDEX_KEY).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn write_index(backend: &dyn CredentialBackend, index: &BTreeMap<String, String>) -> Result<(), String> {
    if index.is_empty() {
        backend.delete(INDEX_KEY);
        Ok(())
    } else {
        let text = serde_json::to_string(index).map_err(|_| "the credential index could not be encoded".to_string())?;
        backend.save(INDEX_KEY, &text)
    }
}

/// Records a server's URL before its secret is stored, so a crash cannot leave a token that no
/// index entry can reach; serialized so two servers signing in together never lose an entry.
fn remember_index(backend: &dyn CredentialBackend, server: &str, resource: &str) -> Result<(), String> {
    let _guard = index_lock();
    let mut index = index_entries(backend);
    if index.get(server).map(String::as_str) != Some(resource) {
        index.insert(server.to_string(), resource.to_string());
        write_index(backend, &index)?;
    }
    Ok(())
}

fn forget_index(backend: &dyn CredentialBackend, server: &str) {
    let _guard = index_lock();
    let mut index = index_entries(backend);
    if index.remove(server).is_some() {
        let _ = write_index(backend, &index);
    }
}

fn remove_entry(backend: &dyn CredentialBackend, server: &str) {
    backend.delete(server);
    forget_index(backend, server);
}

/// The credentials stored for a server at this resource URL, if they are usable as-is.
fn stored_identity(store: &Arc<dyn CredentialBackend>, server: &str, url: &str) -> Option<(String, Vec<String>)> {
    let entry = parse_entry(&store.load(server)?)?;
    if entry.resource != url {
        return None;
    }
    Some((entry.credentials.client_id, entry.credentials.granted_scopes))
}

/// One lock per server, held across a refresh so two concurrent calls never present the same
/// refresh token at once (the service would read the second as theft and revoke the chain).
fn refresh_lock(server: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut map = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(map.entry(server.to_string()).or_default())
}

/// The SDK's credential store over one resource-bound entry of [`CredentialBackend`].
struct ServerStore {
    backend: Arc<dyn CredentialBackend>,
    server: String,
    resource: String,
    guard: Arc<tokio::sync::Mutex<()>>,
}

impl ServerStore {
    fn new(backend: Arc<dyn CredentialBackend>, server: &str, resource: &str) -> ServerStore {
        ServerStore { backend, server: server.to_string(), resource: resource.to_string(), guard: refresh_lock(server) }
    }

    fn clear_entry(&self) {
        remove_entry(self.backend.as_ref(), &self.server);
    }
}

fn refresh_secret(credentials: &StoredCredentials) -> Option<String> {
    let value = serde_json::to_value(credentials).ok()?;
    value.get("token_response")?.get("refresh_token")?.as_str().map(str::to_string)
}

#[async_trait::async_trait]
impl CredentialStore for ServerStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let Some(text) = self.backend.load(&self.server) else { return Ok(None) };
        let Some(entry) = parse_entry(&text) else {
            self.clear_entry();
            return Ok(None);
        };
        if entry.resource != self.resource {
            self.clear_entry();
            return Ok(None);
        }
        Ok(Some(entry.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let entry = StoredEntry { resource: self.resource.clone(), credentials };
        let text = serde_json::to_string(&entry).map_err(|_| AuthError::CredentialStoreError("credentials could not be encoded".into()))?;
        remember_index(self.backend.as_ref(), &self.server, &self.resource).map_err(AuthError::CredentialStoreError)?;
        self.backend.save(&self.server, &text).map_err(AuthError::CredentialStoreError)?;
        Ok(())
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.clear_entry();
        Ok(())
    }

    async fn on_refresh_token_rejected(&self, rejected: &StoredCredentials) -> Result<(), AuthError> {
        if let Some(current) = self.load().await?
            && refresh_secret(&current) == refresh_secret(rejected)
        {
            self.clear().await?;
        }
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let guard = Arc::clone(&self.guard).lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }
}

async fn manager(server: &str, url: &str, store: &Arc<dyn CredentialBackend>) -> Result<(AuthorizationManager, OAuthAddressPolicy), OAuthError> {
    let base = Url::parse(url).map_err(|error| OAuthError::unauthorized(format!("the server address is not a url: {error}")))?;
    let policy = policy_for(&base).await;
    let mut manager =
        AuthorizationManager::new_with_oauth_http_client(url, Arc::new(OAuthHttp::new(policy))).await.map_err(|error| map_auth_error(&error))?;
    manager.set_credential_store(ServerStore::new(Arc::clone(store), server, url));
    manager.set_state_store(InMemoryStateStore::new());
    Ok((manager, policy))
}

/// An authorized HTTP client for one server, loading stored credentials when there are any.
/// With none, the server is tried without a token: a public server connects, and a protected
/// one answers 401 so the caller can start [`reauthorize`].
pub(crate) async fn authorized_client(
    server: &str,
    url: &str,
    store: &Arc<dyn CredentialBackend>,
) -> Result<AuthClient<reqwest::Client>, OAuthError> {
    let (mut manager, policy) = manager(server, url, store).await?;
    if stored_identity(store, server, url).is_some() {
        let resolution = tokio::time::timeout(DISCOVERY_BOUND, manager.resolve_metadata())
            .await
            .map_err(|_| OAuthError::unreachable("OAuth metadata discovery timed out"))?
            .map_err(|error| map_auth_error(&error))?;
        validate_metadata(&resolution.metadata, &policy)?;
        manager.set_metadata(resolution.metadata);
        manager.initialize_from_store().await.map_err(|error| map_auth_error(&error))?;
    }
    Ok(AuthClient::new(http_client(url), manager))
}

/// The person-facing part of an authorization attempt: who opens the browser, the app's
/// language for the loopback page (D-036) and how long the callback is awaited.
pub(crate) struct Interactive<'a> {
    pub opener: &'a dyn Opener,
    pub language: Option<&'a str>,
    pub timeout: Duration,
}

/// Runs the OAuth authorization-code flow with PKCE in the system browser: discovers the
/// metadata (seeded by the server's challenge when there is one), validates the endpoints and
/// authorization address, registers the app (or reuses the stored client for a step-up), opens
/// the authorization page and saves the resource-bound token pair to the credential store when
/// the one loopback callback returns.
///
/// A step-up reuses the stored client id and asks for the newly required scopes together with
/// the previously granted ones, so the existing client's refresh keeps working.
pub(crate) async fn reauthorize(
    server: &str,
    url: &str,
    store: &Arc<dyn CredentialBackend>,
    interactive: &Interactive<'_>,
    request: Option<&StepUpRequest>,
) -> Result<(), OAuthError> {
    let challenge = request.map(|request| request.challenge.as_str());
    let mut scopes: Vec<String> = request.map(|request| request.scopes.clone()).unwrap_or_default();
    let mut stored_client = None;
    if let Some((client_id, granted)) = stored_identity(store, server, url) {
        for scope in granted {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        stored_client = Some(client_id);
    }
    let (mut manager, policy) = manager(server, url, store).await?;
    let resolution = tokio::time::timeout(DISCOVERY_BOUND, manager.resolve_metadata_from_challenge(challenge))
        .await
        .map_err(|_| OAuthError::unreachable("OAuth metadata discovery timed out"))?
        .map_err(|error| map_auth_error(&error))?;
    validate_metadata(&resolution.metadata, &policy)?;
    manager.set_metadata(resolution.metadata);
    let callback = CallbackListener::bind().await?;
    let mut authorization = AuthorizationRequest::new(callback.redirect_uri()).with_client_name("Golden Retriever").with_application_type("native");
    if let Some(client_id) = stored_client.as_deref() {
        authorization = authorization.with_preregistered_client(client_id);
    }
    if let Some(challenge) = challenge {
        authorization = authorization.with_challenge(challenge);
    }
    if !scopes.is_empty() {
        authorization = authorization.with_scopes(scopes.iter().cloned());
    }
    let session = tokio::time::timeout(DISCOVERY_BOUND, AuthorizationSession::new(manager, authorization))
        .await
        .map_err(|_| OAuthError::unreachable("OAuth client registration timed out"))?
        .map_err(|(_manager, error)| map_auth_error(&error))?;
    let address = session.get_authorization_url().to_string();
    let address = Url::parse(&address).map_err(|error| OAuthError::unauthorized(format!("the authorization address was not a url: {error}")))?;
    if !secure_endpoint(&address) || !policy.allows_url(&address) {
        return Err(OAuthError::unauthorized("the authorization address is not an allowed https or loopback http address"));
    }
    interactive.opener.open_url(&address).map_err(|error| OAuthError::unauthorized(format!("the sign-in page could not be opened: {error}")))?;
    let pending = callback.wait(interactive.timeout, interactive.language).await?;
    let outcome = tokio::time::timeout(TOKEN_EXCHANGE_BOUND, session.handle_callback_url(&pending.url))
        .await
        .map_err(|_| OAuthError::unreachable("the token exchange timed out"))
        .and_then(|result| result.map(|_token| ()).map_err(|error| map_auth_error(&error)));
    pending.answer(outcome.is_ok()).await;
    outcome
}

/// Forgets a removed server's stored credentials and index entry.
pub fn forget(server: &str, store: &dyn CredentialBackend) {
    remove_entry(store, server);
}

/// Deletes every stored credential entry whose server is absent from the current file or whose
/// resource URL changed. Runs on refresh and at launch, so editing `mcp.json` by hand leaves no
/// orphaned token behind.
pub fn prune(store: &dyn CredentialBackend, keep: &[(String, String)]) {
    let _guard = index_lock();
    let keep: BTreeMap<&str, &str> = keep.iter().map(|(name, resource)| (name.as_str(), resource.as_str())).collect();
    let mut index = index_entries(store);
    let mut changed = false;
    index.retain(|server, resource| {
        let wanted = keep.get(server.as_str()).is_some_and(|kept| *kept == resource.as_str());
        if !wanted {
            store.delete(server);
            changed = true;
        }
        wanted
    });
    if changed {
        let _ = write_index(store, &index);
    }
}

/// Removes any stored token for `server` from a diagnostic line before it reaches the log.
/// A server may echo a request header in its own error body; the token is still never logged.
pub(crate) fn redact(store: &dyn CredentialBackend, server: &str, mut text: String) -> String {
    let Some(stored) = store.load(server) else { return text };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&stored) else { return text };
    let tokens = value.get("credentials").and_then(|entry| entry.get("token_response")).or_else(|| value.get("token_response"));
    let Some(tokens) = tokens else { return text };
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

    async fn accept(&self, app_language: Option<&str>) -> Result<PendingCallback, OAuthError> {
        loop {
            let (mut stream, _) =
                self.listener.accept().await.map_err(|error| OAuthError::unauthorized(format!("the loopback listener stopped: {error}")))?;
            let head = match tokio::time::timeout(CONNECTION_READ_BOUND, read_request_head(&mut stream)).await {
                Ok(Some(head)) => head,
                _ => continue,
            };
            let page_language = Language::of(&head, app_language);
            let Some(target) = request_target(&head) else {
                write_page(&mut stream, 400, &failure_page(page_language)).await;
                continue;
            };
            let (path, query) = match target.split_once('?') {
                Some((path, query)) => (path, query),
                None => (target, ""),
            };
            if path != "/callback" {
                write_page(&mut stream, 404, &not_found_page(page_language)).await;
                continue;
            }
            let url = if query.is_empty() { self.redirect_uri.clone() } else { format!("{}?{query}", self.redirect_uri) };
            return Ok(PendingCallback { url, stream, language: page_language });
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
        Language::English => page("en", "ltr", "Signed in", "You can return to Golden Retriever."),
        Language::Persian => page("fa", "rtl", "ورود انجام شد", "می‌توانید به گلدن ریتریور برگردید."),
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
        assert!(success_page(Language::English).contains("Signed in"));
    }

    #[test]
    fn the_browsers_languages_are_ranked_by_quality() {
        assert!(matches!(Language::of("Accept-Language: en;q=0.4,fa;q=0.9\r\n", None), Language::Persian));
        assert!(matches!(Language::of("Accept-Language: fa;q=0,en;q=0.5\r\n", None), Language::English));
        assert!(matches!(Language::of("Accept-Language: de\r\n", None), Language::English));
    }

    #[test]
    fn the_memory_store_round_trips_one_account_and_hides_its_values_in_debug() {
        let store = MemoryStore::new();
        assert!(store.load("a").is_none());
        store.save("a", "{\"token\":\"secret\"}").expect("saved");
        store.save("b", "{\"two\":2}").expect("saved");
        assert_eq!(store.load("a").as_deref(), Some("{\"token\":\"secret\"}"));
        assert!(!format!("{store:?}").contains("secret"));
        store.delete("a");
        assert!(store.load("a").is_none());
        assert!(store.has("b"));
        assert!(store.save("c", "").is_err(), "empty credentials are never stored");
    }

    #[test]
    fn a_diagnostic_line_never_keeps_a_stored_token() {
        let store = MemoryStore::new();
        let entry = serde_json::json!({
            "resource": "https://a.example/mcp",
            "credentials": {"client_id": "c", "token_response": {"access_token": "access-SECRET", "refresh_token": "refresh-SECRET"}}
        });
        store.save("remote", &entry.to_string()).expect("saved");
        let line = redact(&store, "remote", "server echoed Bearer access-SECRET and refresh-SECRET".into());
        assert!(!line.contains("SECRET"), "{line}");
        assert!(line.contains("[redacted]"));
    }

    #[test]
    fn a_long_credential_blob_is_chunked_below_the_windows_entry_limit() {
        let access = format!("access-{}", "a".repeat(1800));
        let refresh = format!("refresh-{}", "r".repeat(1500));
        let value = format!(r#"{{"credentials":{{"token_response":{{"access_token":"{access}","refresh_token":"{refresh}"}}}}}}"#);
        assert!(value.len() > 3000, "a realistic JWT-style pair exceeds one Windows entry");
        let chunks = chunk_text(&value);
        assert!(chunks.len() > 2);
        assert_eq!(chunks.concat(), value);
        for chunk in &chunks {
            let units: usize = chunk.chars().map(char::len_utf16).sum();
            assert!(units <= CHUNK_UTF16_UNITS, "one entry is at most {CHUNK_UTF16_UNITS} UTF-16 units (below 2560 bytes): {units}");
        }
        assert!(value.chars().any(|ch| ch == 'a'), "no chunk splits a scalar");
        assert_eq!(parse_chunk_header(&format!("chunks:42:{}", chunks.len())), Some((42, chunks.len())));
        assert_eq!(parse_chunk_header("{\"resource\":\"x\"}"), None);
    }

    #[test]
    fn only_secure_oauth_endpoints_are_accepted() {
        assert!(secure_endpoint(&Url::parse("https://mcp.acme.dev/mcp").unwrap()));
        assert!(secure_endpoint(&Url::parse("http://127.0.0.1:9000/authorize").unwrap()));
        assert!(secure_endpoint(&Url::parse("http://[::1]:9000/authorize").unwrap()));
        assert!(secure_endpoint(&Url::parse("http://localhost:9000/authorize").unwrap()));
        assert!(!secure_endpoint(&Url::parse("http://mcp.acme.dev/mcp").unwrap()));
        assert!(!secure_endpoint(&Url::parse("javascript:alert(1)").unwrap()));
        assert!(!secure_endpoint(&Url::parse("https://user:pass@mcp.acme.dev/mcp").unwrap()));
        let public = Url::parse("https://mcp.acme.dev/mcp").unwrap();
        let public_policy = OAuthAddressPolicy::new(&public);
        assert!(validate_endpoint("https://auth.acme.dev/token", "token endpoint", &public_policy).is_ok());
        assert_eq!(validate_endpoint("http://auth.acme.dev/token", "token endpoint", &public_policy).unwrap_err().code, "unauthorized");
        assert_eq!(
            validate_endpoint("http://127.0.0.1:9000/token", "token endpoint", &public_policy).unwrap_err().code,
            "unauthorized",
            "a public resource cannot direct OAuth traffic to loopback"
        );
        assert_eq!(
            validate_endpoint("https://10.0.0.5/token", "token endpoint", &public_policy).unwrap_err().code,
            "unauthorized",
            "a public resource cannot direct OAuth traffic to a private address"
        );
        let private_policy = public_policy.allowing_private_addresses();
        assert!(validate_endpoint("https://10.0.0.5/token", "token endpoint", &private_policy).is_ok());
        let loopback = Url::parse("http://127.0.0.1:9000/mcp").unwrap();
        let loopback_policy = OAuthAddressPolicy::new(&loopback);
        assert!(validate_endpoint("http://127.0.0.1:9001/token", "token endpoint", &loopback_policy).is_ok());
    }

    #[tokio::test]
    async fn credentials_without_a_discovered_issuer_stay_usable() {
        let store: Arc<dyn CredentialBackend> = Arc::new(MemoryStore::new());
        let entry = serde_json::json!({
            "resource": "https://a.example/mcp",
            "credentials": {
                "client_id": "c",
                "token_response": {"access_token": "access-1", "token_type": "Bearer", "expires_in": 3600}
            }
        });
        store.save("remote", &entry.to_string()).expect("saved");
        assert!(stored_identity(&store, "remote", "https://a.example/mcp").is_some(), "a legacy server's saved token remains usable");
        let server_store = ServerStore::new(Arc::clone(&store), "remote", "https://a.example/mcp");
        assert!(CredentialStore::load(&server_store).await.expect("load").is_some());
    }

    #[test]
    fn concurrent_index_updates_keep_every_server() {
        let store = Arc::new(MemoryStore::new());
        let workers: Vec<_> = (0..8)
            .map(|index| {
                let store = Arc::clone(&store);
                std::thread::spawn(move || {
                    remember_index(store.as_ref(), &format!("server{index}"), &format!("https://s{index}.example/mcp")).expect("indexed")
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker");
        }
        let index = index_entries(store.as_ref());
        assert_eq!(index.len(), 8, "no concurrent index write was lost: {index:?}");
    }

    #[test]
    fn pruning_deletes_entries_absent_or_moved_to_another_url() {
        let store = MemoryStore::new();
        store.save("gone", "credentials").expect("saved");
        store.save("moved", "credentials").expect("saved");
        store.save("kept", "credentials").expect("saved");
        store
            .save(INDEX_KEY, r#"{"gone":"https://gone.example/mcp","moved":"https://a.example/mcp","kept":"https://kept.example/mcp"}"#)
            .expect("index");
        prune(&store, &[("moved".into(), "https://b.example/mcp".into()), ("kept".into(), "https://kept.example/mcp".into())]);
        assert!(!store.has("gone"));
        assert!(!store.has("moved"));
        assert!(store.has("kept"));
        assert_eq!(store.load(INDEX_KEY).as_deref(), Some(r#"{"kept":"https://kept.example/mcp"}"#));
    }
}
