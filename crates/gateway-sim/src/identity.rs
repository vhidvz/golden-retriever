//! The sim's identity service: an OAuth 2.0 authorization-code flow with PKCE (S256), an
//! OIDC-shaped discovery document and a userinfo endpoint, at `/id`.
//!
//! The sim approves its one test account at once: `authorize` validates the request and
//! redirects to the loopback URI with a code and the caller's state. `token` verifies the
//! PKCE challenge and rotates refresh tokens; a rotated token presented again revokes the
//! whole chain (RFC 9700, section 4.14). `userinfo` answers the account's subject and
//! `revoke` ends a session. Token lifetimes are changed through the control endpoint.
//!
//! Tokens are opaque random values. They are secrets: no handler or debug representation
//! writes one, and the token store has no printable form.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::ledger::Violation;
use crate::models::{authenticate, consume_lost_response, lost_body, status_fault, status_response};
use crate::state::{ServerSettings, SimAccount, SimState, StoredToken};

/// The public client id the sim's default identity configuration registers. The P4a client
/// is configured with it.
pub const SIM_CLIENT_ID: &str = "golden-retriever-desktop";
/// The account `authorize` approves at once.
pub const SIM_ACCOUNT_ID: &str = "account-sim-1";
/// The Buddy id the issued token names.
pub const SIM_BUDDY_ID: &str = "golden-retriever";

pub(crate) const DISCOVERY_PATH: &str = "/id/.well-known/openid-configuration";
pub(crate) const AUTHORIZE_PATH: &str = "/id/authorize";
pub(crate) const TOKEN_PATH: &str = "/id/token";
pub(crate) const USERINFO_PATH: &str = "/id/userinfo";
pub(crate) const REVOKE_PATH: &str = "/id/revoke";

/// How long an authorization code may be exchanged. RFC 6749 suggests a short lifetime; the
/// sim does not make it configurable.
const CODE_TTL_SECS: i64 = 300;

/// The identity service's sub-router, nested at `/id`.
pub(crate) fn router() -> Router<Arc<SimState>> {
    Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .route("/revoke", post(revoke))
}

/// One authorization code the sim issued. The code itself is the map key and a secret; the
/// record keeps what the exchange must match and the family the exchange created.
#[derive(Clone)]
struct AuthorizationCode {
    account: SimAccount,
    client_id: String,
    redirect_uri: String,
    challenge: String,
    scope: String,
    issued_at: i64,
    expires_at: i64,
    consumed: bool,
    family: Option<String>,
}

/// One refresh-token chain. The current token is the only one that may be used; every
/// rotated token stays in the index, marked used, so a replay can be detected.
#[derive(Clone)]
struct RefreshFamily {
    account: SimAccount,
    client_id: String,
    scope: String,
    revoked: bool,
    current: String,
}

/// One refresh token in a chain. A used token is a rotated-away token; presenting it again
/// revokes the chain.
#[derive(Clone)]
struct RefreshToken {
    family: String,
    issued_at: i64,
    expires_at: i64,
    used: bool,
}

/// A pair of tokens the token endpoint answers with, before the access token is registered.
struct IssuedTokens {
    access: String,
    refresh: String,
    issued_at: i64,
    access_expires_at: i64,
    expires_in: i64,
    scope: String,
    family: String,
    account: SimAccount,
}

/// Why a grant was refused. The distinction the handler needs is `Reuse`, which names the
/// chain the handler must also strip of its access tokens.
enum GrantError {
    InvalidGrant,
    InvalidClient,
    Reuse { family: String },
}

/// The identity service's book: codes, refresh chains and the token lifetimes. Access tokens
/// live in the shared token store, linked by family id.
pub(crate) struct IdentityBook {
    access_ttl_secs: i64,
    refresh_ttl_secs: i64,
    codes: HashMap<String, AuthorizationCode>,
    families: HashMap<String, RefreshFamily>,
    refresh_tokens: HashMap<String, RefreshToken>,
}

impl IdentityBook {
    pub(crate) fn new(settings: &ServerSettings) -> IdentityBook {
        IdentityBook {
            access_ttl_secs: settings.identity_access_ttl_secs.max(0),
            refresh_ttl_secs: settings.identity_refresh_ttl_secs.max(0),
            codes: HashMap::new(),
            families: HashMap::new(),
            refresh_tokens: HashMap::new(),
        }
    }

    /// Sets the lifetimes for the tokens issued afterwards. Issued tokens keep their expiry.
    pub(crate) fn set_lifetimes(&mut self, access_secs: i64, refresh_secs: i64) {
        self.access_ttl_secs = access_secs.max(0);
        self.refresh_ttl_secs = refresh_secs.max(0);
    }

    /// Every invariant the identity state makes checkable: a code and a refresh token are
    /// single-use, a family has one current token, a refresh token names its family, and a
    /// revoked family has no live access token.
    pub(crate) fn check_invariants(&self, tokens: &HashMap<String, StoredToken>) -> Vec<Violation> {
        let mut violations = Vec::new();
        for code in self.codes.values() {
            if !is_s256_challenge(&code.challenge) {
                violations.push(Violation::new("identity", "an authorization code carries no S256 challenge"));
            }
            if code.expires_at <= code.issued_at {
                violations.push(Violation::new("identity", "an authorization code expires at or before its issue"));
            }
            if code.family.is_some() && !code.consumed {
                violations.push(Violation::new("identity", "an authorization code names a family before it was consumed"));
            }
            if let Some(family_id) = &code.family {
                match self.families.get(family_id) {
                    None => violations.push(Violation::new("identity", "an authorization code names a missing refresh family")),
                    Some(family) if family.account != code.account => {
                        violations.push(Violation::new("identity", "an authorization code and its family name different accounts"))
                    }
                    Some(_) => {}
                }
            }
        }
        let mut currents = std::collections::HashSet::new();
        for (family_id, family) in &self.families {
            if !currents.insert(family.current.as_str()) {
                violations.push(Violation::new("identity", "two refresh families share one current token"));
            }
            match self.refresh_tokens.get(&family.current) {
                None => violations.push(Violation::new("identity", "a refresh family's current token is missing")),
                Some(record) if record.family != *family_id => {
                    violations.push(Violation::new("identity", "a refresh family's current token names another family"))
                }
                Some(record) if record.used => violations.push(Violation::new("identity", "a refresh family's current token is already used")),
                Some(_) => {}
            }
        }
        for record in self.refresh_tokens.values() {
            if !self.families.contains_key(&record.family) {
                violations.push(Violation::new("identity", "a refresh token names a missing family"));
            }
            if record.expires_at <= record.issued_at {
                violations.push(Violation::new("identity", "a refresh token expires at or before its issue"));
            }
        }
        for stored in tokens.values() {
            let Some(family_id) = &stored.family else { continue };
            match self.families.get(family_id) {
                None => violations.push(Violation::new("identity", "an access token names a missing refresh family")),
                Some(family) if family.revoked => {
                    violations.push(Violation::new("identity", "a revoked refresh family still has a live access token"))
                }
                Some(family) if family.account != stored.account => {
                    violations.push(Violation::new("identity", "an access token and its family name different accounts"))
                }
                Some(_) => {}
            }
            if stored.expires_at <= stored.issued_at {
                violations.push(Violation::new("identity", "an access token expires at or before its issue"));
            }
        }
        violations
    }
}

impl IdentityBook {
    /// Records a code for an approved authorization request and returns its value.
    fn issue_code(&mut self, account: SimAccount, client_id: String, redirect_uri: String, challenge: String, scope: String, now: i64) -> String {
        let code = random_secret();
        let record = AuthorizationCode {
            account,
            client_id,
            redirect_uri,
            challenge,
            scope,
            issued_at: now,
            expires_at: now.saturating_add(CODE_TTL_SECS),
            consumed: false,
            family: None,
        };
        self.codes.insert(code.clone(), record);
        code
    }

    fn consume(&mut self, code: &str) {
        if let Some(record) = self.codes.get_mut(code) {
            record.consumed = true;
        }
    }

    /// Exchanges an authorization code. The code is single-use: the first exchange attempt
    /// consumes it, whether or not the verifier matches. The PKCE check is the S256 form
    /// (RFC 7636): base64url-no-pad SHA-256 of the verifier equals the recorded challenge.
    fn exchange_code(&mut self, code: &str, client_id: &str, redirect_uri: &str, verifier: &str, now: i64) -> Result<IssuedTokens, GrantError> {
        let Some(record) = self.codes.get(code) else { return Err(GrantError::InvalidGrant) };
        if record.consumed || now >= record.expires_at {
            return Err(GrantError::InvalidGrant);
        }
        let record = record.clone();
        self.consume(code);
        if record.client_id != client_id || record.redirect_uri != redirect_uri {
            return Err(GrantError::InvalidGrant);
        }
        let valid = valid_verifier(verifier) && constant_time_eq(&s256(verifier), &record.challenge);
        if !valid {
            return Err(GrantError::InvalidGrant);
        }
        let family_id = random_secret();
        let access = random_secret();
        let refresh = random_secret();
        let access_expires_at = now.saturating_add(self.access_ttl_secs);
        let refresh_expires_at = now.saturating_add(self.refresh_ttl_secs);
        self.refresh_tokens
            .insert(refresh.clone(), RefreshToken { family: family_id.clone(), issued_at: now, expires_at: refresh_expires_at, used: false });
        self.families.insert(
            family_id.clone(),
            RefreshFamily {
                account: record.account.clone(),
                client_id: record.client_id.clone(),
                scope: record.scope.clone(),
                revoked: false,
                current: refresh.clone(),
            },
        );
        if let Some(entry) = self.codes.get_mut(code) {
            entry.family = Some(family_id.clone());
        }
        Ok(IssuedTokens {
            access,
            refresh,
            issued_at: now,
            access_expires_at,
            expires_in: self.access_ttl_secs,
            scope: record.scope,
            family: family_id,
            account: record.account,
        })
    }

    /// Rotates a refresh token. The presented token becomes used and a fresh pair is issued.
    /// A used token presented again means the chain was stolen: every token of the chain is
    /// revoked (RFC 9700, section 4.14), and the caller strips the family's access tokens.
    fn exchange_refresh(&mut self, refresh: &str, client_id: &str, now: i64) -> Result<IssuedTokens, GrantError> {
        let Some(record) = self.refresh_tokens.get(refresh) else { return Err(GrantError::InvalidGrant) };
        let record = record.clone();
        let Some(family) = self.families.get(&record.family) else { return Err(GrantError::InvalidGrant) };
        let family = family.clone();
        if family.client_id != client_id {
            return Err(GrantError::InvalidClient);
        }
        if family.revoked {
            return Err(GrantError::InvalidGrant);
        }
        if record.used {
            if let Some(entry) = self.families.get_mut(&record.family) {
                entry.revoked = true;
            }
            return Err(GrantError::Reuse { family: record.family });
        }
        if now >= record.expires_at {
            return Err(GrantError::InvalidGrant);
        }
        let access = random_secret();
        let next = random_secret();
        let access_expires_at = now.saturating_add(self.access_ttl_secs);
        let refresh_expires_at = now.saturating_add(self.refresh_ttl_secs);
        if let Some(entry) = self.refresh_tokens.get_mut(refresh) {
            entry.used = true;
        }
        self.refresh_tokens
            .insert(next.clone(), RefreshToken { family: record.family.clone(), issued_at: now, expires_at: refresh_expires_at, used: false });
        if let Some(entry) = self.families.get_mut(&record.family) {
            entry.current = next.clone();
        }
        Ok(IssuedTokens {
            access,
            refresh: next,
            issued_at: now,
            access_expires_at,
            expires_in: self.access_ttl_secs,
            scope: family.scope,
            family: record.family,
            account: family.account,
        })
    }

    /// Revokes the chain a known refresh token belongs to and returns its family id. An
    /// unknown token returns `None`: the caller may still hold an access token to remove.
    fn revoke_refresh(&mut self, token: &str) -> Option<String> {
        let family = self.refresh_tokens.get(token)?.family.clone();
        if let Some(entry) = self.families.get_mut(&family) {
            entry.revoked = true;
        }
        Some(family)
    }
}

/// A token, code or family id: 32 random bytes from the OS, base64url without padding. The
/// sim never prints one.
fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Compares two secrets without an early return, so the comparison does not leak the
/// position of the first difference.
fn constant_time_eq(left: &str, right: &str) -> bool {
    left.len() == right.len() && left.bytes().zip(right.bytes()).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
}

/// An S256 challenge is base64url without padding of a SHA-256 digest: 43 characters.
fn is_s256_challenge(value: &str) -> bool {
    value.len() == 43 && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The S256 code challenge: base64url without padding of SHA-256(ASCII(verifier)) (RFC 7636,
/// section 4.2). Verified against Appendix B's example in the tests.
fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A code verifier is 43 to 128 RFC 3986 unreserved characters (RFC 7636, section 4.1).
fn valid_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
}

// --- The route handlers -------------------------------------------------------------------

/// The OIDC-shaped discovery document. The issuer is the sim's `/id` root; the client
/// fetches `{issuer}/.well-known/openid-configuration` and reads the endpoints from here.
async fn discovery(State(state): State<Arc<SimState>>) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, DISCOVERY_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, DISCOVERY_PATH) {
        return lost_body();
    }
    Json(json!({
        "issuer": endpoint(&state, "id"),
        "authorization_endpoint": endpoint(&state, "id/authorize"),
        "token_endpoint": endpoint(&state, "id/token"),
        "userinfo_endpoint": endpoint(&state, "id/userinfo"),
        "revocation_endpoint": endpoint(&state, "id/revoke"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["openid", "profile", "offline_access"],
        "subject_types_supported": ["public"],
    }))
    .into_response()
}

/// The authorization endpoint. The sim approves its test account at once: a valid request
/// is answered with a 302 to the loopback redirect, carrying `code` and the caller's
/// `state`. A redirect URI that is not the IPv4 loopback is refused without a redirect, so
/// the endpoint can never bounce a person to another host (RFC 8252, section 7.3).
async fn authorize(State(state): State<Arc<SimState>>, RawQuery(query): RawQuery) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, AUTHORIZE_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, AUTHORIZE_PATH) {
        return lost_body();
    }
    let fields = query_fields(query.as_deref());
    let Some(redirect) = fields.get("redirect_uri").and_then(|raw| loopback_redirect(raw)) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "the redirect uri is not an IPv4 loopback address");
    };
    let state_value = fields.get("state").map(String::as_str);
    let client_id = fields.get("client_id").map(String::as_str).unwrap_or_default();
    if client_id != state.config().settings.identity_client_id {
        return oauth_error(StatusCode::BAD_REQUEST, "unauthorized_client", "the client is not registered");
    }
    if fields.get("response_type").map(String::as_str) != Some("code") {
        return redirect_error(&redirect, "unsupported_response_type", "the response type is not code", state_value);
    }
    if fields.get("code_challenge_method").map(String::as_str) != Some("S256") {
        return redirect_error(&redirect, "invalid_request", "the code challenge method is not S256", state_value);
    }
    let challenge = fields.get("code_challenge").map(String::as_str).unwrap_or_default();
    if !is_s256_challenge(challenge) {
        return redirect_error(&redirect, "invalid_request", "the code challenge is not an S256 challenge", state_value);
    }
    let scope = fields.get("scope").cloned().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| "openid".to_owned());
    let settings = &state.config().settings;
    let account = SimAccount::new(&settings.identity_account_id, &settings.identity_buddy_id);
    let now = state.now_unix();
    let code = {
        let mut identity = state.identity();
        identity.issue_code(account, client_id.to_owned(), redirect.as_str().to_owned(), challenge.to_owned(), scope, now)
    };
    let mut location = redirect;
    {
        let mut pairs = location.query_pairs_mut();
        pairs.append_pair("code", &code);
        if let Some(value) = state_value {
            pairs.append_pair("state", value);
        }
    }
    found(location)
}

/// The token endpoint: the authorization-code grant (with PKCE) and the refresh grant. The
/// response is the OAuth token response; the sim issues no id_token, and the client reads
/// the subject from userinfo.
async fn token(State(state): State<Arc<SimState>>, body: Bytes) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, TOKEN_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, TOKEN_PATH) {
        return lost_body();
    }
    let fields = form_fields(&body);
    let client_id = fields.get("client_id").map(String::as_str).unwrap_or_default();
    if client_id != state.config().settings.identity_client_id {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client", "the client is not registered");
    }
    let now = state.now_unix();
    match fields.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let (Some(code), Some(redirect_uri), Some(verifier)) = (fields.get("code"), fields.get("redirect_uri"), fields.get("code_verifier"))
            else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "the code, its redirect uri and its verifier are required");
            };
            // The guard is held across the token registration, so the book and the token
            // store move together and the invariant check can never see half the change.
            let mut identity = state.identity();
            let exchange = identity.exchange_code(code, client_id, redirect_uri, verifier, now);
            match exchange {
                Ok(issued) => issued_response(&state, issued),
                Err(_) => oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the code is not valid for this request"),
            }
        }
        Some("refresh_token") => {
            let Some(refresh) = fields.get("refresh_token") else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "the refresh token is required");
            };
            // The guard is held across the revocation and the registration, so the family
            // and its access tokens never disagree under the invariant check.
            let mut identity = state.identity();
            let exchange = identity.exchange_refresh(refresh, client_id, now);
            match exchange {
                Ok(issued) => issued_response(&state, issued),
                Err(GrantError::Reuse { family }) => {
                    // The chain was stolen: no access token of the family may keep working.
                    state.revoke_tokens_for_family(&family);
                    oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the refresh token was already used")
                }
                Err(_) => oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", "the refresh token is not valid"),
            }
        }
        Some(_) => oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "the grant type is not supported"),
        None => oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "the grant type is required"),
    }
}

/// The userinfo endpoint. The subject is the account id, which is also what the model and
/// payment gateways resolve from the same bearer token.
async fn userinfo(State(state): State<Arc<SimState>>, headers: HeaderMap) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, USERINFO_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, USERINFO_PATH) {
        return lost_body();
    }
    let Some(account) = authenticate(&state, &headers) else {
        let mut response = oauth_error(StatusCode::UNAUTHORIZED, "invalid_token", "the access token is not valid");
        response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer error=\"invalid_token\""));
        return response;
    };
    Json(json!({"sub": account.account_id})).into_response()
}

/// The revocation endpoint (RFC 7009). A refresh token revokes its whole chain; an access
/// token is removed alone; an unknown token is not an error.
async fn revoke(State(state): State<Arc<SimState>>, body: Bytes) -> Response {
    if let Some((code, retry_after)) = status_fault(&state, REVOKE_PATH) {
        return status_response(code, retry_after);
    }
    if consume_lost_response(&state, REVOKE_PATH) {
        return lost_body();
    }
    let fields = form_fields(&body);
    let Some(token) = fields.get("token") else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "the token is required");
    };
    // The guard is held across the token removal, so the family and its access tokens move
    // together under the invariant check.
    let mut identity = state.identity();
    match identity.revoke_refresh(token) {
        Some(family) => state.revoke_tokens_for_family(&family),
        None => state.remove_token(token),
    }
    StatusCode::OK.into_response()
}

fn issued_response(state: &SimState, issued: IssuedTokens) -> Response {
    state.register_issued_token(&issued.access, issued.account.clone(), &issued.family, issued.issued_at, issued.access_expires_at);
    let mut response = Json(json!({
        "access_token": issued.access,
        "token_type": "Bearer",
        "expires_in": issued.expires_in,
        "refresh_token": issued.refresh,
        "scope": issued.scope,
    }))
    .into_response();
    // A token response is never cached (RFC 6749, section 5.1).
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

fn endpoint(state: &SimState, path: &str) -> String {
    state.base_url().join(path).expect("the sim's identity endpoint is valid").to_string()
}

/// The only redirect URI the sim accepts: `http://127.0.0.1:{port}/{path}`, with an
/// explicit non-default port, no credentials and no fragment. `localhost` is never accepted
/// (RFC 8252, section 7.3; the client binds the IPv4 loopback literal).
fn loopback_redirect(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "http" || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return None;
    }
    match url.host() {
        Some(url::Host::Ipv4(address)) if address == Ipv4Addr::LOCALHOST => {}
        _ => return None,
    }
    let port = url.port()?;
    if port == 0 {
        return None;
    }
    Some(url)
}

fn query_fields(query: Option<&str>) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()).map(|(name, value)| (name.into_owned(), value.into_owned())).collect()
}

fn form_fields(body: &Bytes) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).map(|(name, value)| (name.into_owned(), value.into_owned())).collect()
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    (status, Json(json!({"error": code, "error_description": description}))).into_response()
}

fn found(location: Url) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location.as_str())
        .body(axum::body::Body::empty())
        .expect("a redirect response is valid")
}

fn redirect_error(redirect: &Url, error: &str, description: &str, state: Option<&str>) -> Response {
    let mut location = redirect.clone();
    {
        let mut pairs = location.query_pairs_mut();
        pairs.append_pair("error", error);
        pairs.append_pair("error_description", description);
        if let Some(value) = state {
            pairs.append_pair("state", value);
        }
    }
    found(location)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use reqwest::StatusCode;
    use serde_json::Value;
    use url::Url;

    use super::*;
    use crate::Fault;
    use crate::Sim;
    use crate::state::SimConfig;

    /// RFC 7636 Appendix B's verifier and its S256 challenge.
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const REDIRECT: &str = "http://127.0.0.1:45123/callback";

    /// The sim's own client: no proxy sees loopback traffic, and a redirect is inspected,
    /// not followed.
    fn http() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().expect("build the test HTTP client")
    }

    async fn authorize_with(sim: &Sim, http: &reqwest::Client, redirect: &str, challenge: &str, state: &str) -> reqwest::Response {
        let mut url = sim.base_url().join("id/authorize").expect("a valid authorize url");
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", SIM_CLIENT_ID)
            .append_pair("redirect_uri", redirect)
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("scope", "openid offline_access");
        http.get(url).send().await.expect("reach the sim")
    }

    fn redirect_target(response: &reqwest::Response) -> Option<Url> {
        let value = response.headers().get(axum::http::header::LOCATION)?.to_str().ok()?;
        Url::parse(value).ok()
    }

    fn code_and_state(response: &reqwest::Response) -> (String, Option<String>) {
        let target = redirect_target(response).expect("the authorize answer redirects");
        let params: HashMap<String, String> = target.query_pairs().map(|(name, value)| (name.into_owned(), value.into_owned())).collect();
        (params.get("code").cloned().expect("the redirect carries a code"), params.get("state").cloned())
    }

    /// Posts an application/x-www-form-urlencoded body. The sim's tests do not enable the
    /// HTTP client's form feature; the body is built with the same encoder the routes parse.
    async fn post_form(http: &reqwest::Client, url: Url, fields: &[(&str, &str)]) -> reqwest::Response {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            serializer.append_pair(name, value);
        }
        http.post(url)
            .header(axum::http::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(serializer.finish())
            .send()
            .await
            .expect("reach the sim")
    }

    async fn exchange(sim: &Sim, http: &reqwest::Client, code: &str, redirect: &str, verifier: &str) -> reqwest::Response {
        let url = sim.base_url().join("id/token").expect("a valid token url");
        post_form(
            http,
            url,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect),
                ("client_id", SIM_CLIENT_ID),
                ("code_verifier", verifier),
            ],
        )
        .await
    }

    async fn refresh_with(sim: &Sim, http: &reqwest::Client, token: &str) -> reqwest::Response {
        let url = sim.base_url().join("id/token").expect("a valid token url");
        post_form(http, url, &[("grant_type", "refresh_token"), ("refresh_token", token), ("client_id", SIM_CLIENT_ID)]).await
    }

    async fn userinfo_with(sim: &Sim, http: &reqwest::Client, token: &str) -> reqwest::Response {
        http.get(sim.base_url().join("id/userinfo").expect("a valid userinfo url")).bearer_auth(token).send().await.expect("reach the sim")
    }

    /// The full flow: authorize, exchange the code, and return the pair.
    async fn sign_in(sim: &Sim, http: &reqwest::Client) -> (String, String) {
        let authorization = authorize_with(sim, http, REDIRECT, CHALLENGE, "state-sign-in").await;
        assert_eq!(authorization.status(), StatusCode::FOUND, "authorize redirects at once");
        let (code, _) = code_and_state(&authorization);
        let response = exchange(sim, http, &code, REDIRECT, VERIFIER).await;
        assert_eq!(response.status(), StatusCode::OK, "the code and its verifier are accepted");
        let body: Value = response.json().await.expect("the token answer is JSON");
        let access = body["access_token"].as_str().expect("the answer carries an access token").to_owned();
        let refresh = body["refresh_token"].as_str().expect("the answer carries a refresh token").to_owned();
        (access, refresh)
    }

    #[test]
    fn the_s256_challenge_matches_rfc7636_appendix_b() {
        assert_eq!(s256(VERIFIER), CHALLENGE);
    }

    #[tokio::test]
    async fn the_discovery_document_names_the_service_endpoints() {
        let sim = Sim::start(SimConfig::default()).await;
        let document: Value = http()
            .get(sim.base_url().join("id/.well-known/openid-configuration").expect("a valid discovery url"))
            .send()
            .await
            .expect("reach the sim")
            .json()
            .await
            .expect("the discovery document is JSON");
        let endpoint = |path: &str| sim.base_url().join(path).expect("a valid endpoint").to_string();
        assert_eq!(document["issuer"], endpoint("id"));
        assert_eq!(document["authorization_endpoint"], endpoint("id/authorize"));
        assert_eq!(document["token_endpoint"], endpoint("id/token"));
        assert_eq!(document["userinfo_endpoint"], endpoint("id/userinfo"));
        assert_eq!(document["revocation_endpoint"], endpoint("id/revoke"));
        assert_eq!(document["response_types_supported"][0], "code");
        assert_eq!(document["grant_types_supported"][1], "refresh_token");
        assert_eq!(document["code_challenge_methods_supported"][0], "S256");
        assert_eq!(document["token_endpoint_auth_methods_supported"][0], "none");
        assert_eq!(document["scopes_supported"][2], "offline_access");
    }

    #[tokio::test]
    async fn a_wrong_verifier_is_refused() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = http();
        let authorization = authorize_with(&sim, &http, REDIRECT, CHALLENGE, "state-wrong").await;
        assert_eq!(authorization.status(), StatusCode::FOUND);
        let (code, state) = code_and_state(&authorization);
        assert_eq!(state.as_deref(), Some("state-wrong"), "the state is echoed");

        let wrong = format!("{VERIFIER}0");
        let refused = exchange(&sim, &http, &code, REDIRECT, &wrong).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "a wrong verifier is refused");
        let body: Value = refused.json().await.expect("the refusal is JSON");
        assert_eq!(body["error"], "invalid_grant");
        assert!(body.get("access_token").is_none(), "a refused exchange issues no token");

        let retried = exchange(&sim, &http, &code, REDIRECT, VERIFIER).await;
        assert_eq!(retried.status(), StatusCode::BAD_REQUEST, "an exchange attempt consumes the code");

        let (access, _) = sign_in(&sim, &http).await;
        let response = userinfo_with(&sim, &http, &access).await;
        assert_eq!(response.status(), StatusCode::OK, "the correct verifier issues a working token");
        let body: Value = response.json().await.expect("userinfo is JSON");
        assert_eq!(body["sub"], SIM_ACCOUNT_ID, "the subject is the account id");

        // The same bearer token reaches the two gateways: they read the one token store.
        let prices =
            http.get(sim.base_url().join("pay/v1/prices").expect("a valid prices url")).bearer_auth(&access).send().await.expect("reach the sim");
        assert_eq!(prices.status(), StatusCode::OK, "the identity token is accepted by the payment gateway");
        let credits = http
            .get(sim.base_url().join("models/v1/credits").expect("a valid credits url"))
            .bearer_auth(&access)
            .send()
            .await
            .expect("reach the sim");
        assert_eq!(credits.status(), StatusCode::OK, "the identity token is accepted by the model gateway");

        let violations = sim.check_invariants();
        assert!(violations.is_empty(), "the identity state is consistent: {violations:?}");
    }

    #[tokio::test]
    async fn a_replayed_refresh_token_revokes_the_chain() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = http();
        let (first_access, first_refresh) = sign_in(&sim, &http).await;

        let rotated = refresh_with(&sim, &http, &first_refresh).await;
        assert_eq!(rotated.status(), StatusCode::OK, "the current refresh token rotates");
        let body: Value = rotated.json().await.expect("the token answer is JSON");
        let second_access = body["access_token"].as_str().expect("a fresh access token").to_owned();
        let second_refresh = body["refresh_token"].as_str().expect("a fresh refresh token").to_owned();
        assert!(second_access != first_access, "a refresh issues a fresh access token");
        assert!(second_refresh != first_refresh, "a refresh rotates the refresh token");
        assert_eq!(userinfo_with(&sim, &http, &second_access).await.status(), StatusCode::OK);

        let replay = refresh_with(&sim, &http, &first_refresh).await;
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST, "a rotated token is refused");

        assert_eq!(
            refresh_with(&sim, &http, &second_refresh).await.status(),
            StatusCode::BAD_REQUEST,
            "the chain's current token is revoked with it"
        );
        assert_eq!(
            userinfo_with(&sim, &http, &second_access).await.status(),
            StatusCode::UNAUTHORIZED,
            "the chain's access token is revoked with it"
        );
        assert_eq!(userinfo_with(&sim, &http, &first_access).await.status(), StatusCode::UNAUTHORIZED);

        let (fresh_access, _) = sign_in(&sim, &http).await;
        assert_eq!(userinfo_with(&sim, &http, &fresh_access).await.status(), StatusCode::OK, "another sign-in is untouched by the revoked chain");
        let violations = sim.check_invariants();
        assert!(violations.is_empty(), "the identity state is consistent: {violations:?}");
    }

    #[tokio::test]
    async fn only_loopback_redirects_are_accepted() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = http();
        let refused = [
            "https://127.0.0.1:45123/callback",
            "http://localhost:45123/callback",
            "http://127.0.0.2:45123/callback",
            "http://[::1]:45123/callback",
            "http://127.0.0.1/callback",
            "http://127.0.0.1:0/callback",
            "http://user@127.0.0.1:45123/callback",
            "http://127.0.0.1:45123/callback#fragment",
        ];
        for redirect in refused {
            let response = authorize_with(&sim, &http, redirect, CHALLENGE, "state-refused").await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "refused redirect: {redirect}");
            assert!(redirect_target(&response).is_none(), "no redirect is issued for: {redirect}");
        }

        let authorization = authorize_with(&sim, &http, REDIRECT, CHALLENGE, "state-good").await;
        assert_eq!(authorization.status(), StatusCode::FOUND, "the IPv4 loopback redirect is accepted");
        let (code, state) = code_and_state(&authorization);
        assert_eq!(state.as_deref(), Some("state-good"));

        let mismatched = exchange(&sim, &http, &code, "http://127.0.0.1:45124/callback", VERIFIER).await;
        assert_eq!(mismatched.status(), StatusCode::BAD_REQUEST, "the code is bound to its redirect uri");

        let (access, _) = sign_in(&sim, &http).await;
        assert_eq!(userinfo_with(&sim, &http, &access).await.status(), StatusCode::OK);
        let violations = sim.check_invariants();
        assert!(violations.is_empty(), "the identity state is consistent: {violations:?}");
    }

    #[tokio::test]
    async fn a_revoked_refresh_token_signs_out() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = http();
        let (access, refresh) = sign_in(&sim, &http).await;
        assert_eq!(userinfo_with(&sim, &http, &access).await.status(), StatusCode::OK);

        let url = sim.base_url().join("id/revoke").expect("a valid revocation url");
        let response = post_form(&http, url, &[("token", refresh.as_str()), ("token_type_hint", "refresh_token")]).await;
        assert_eq!(response.status(), StatusCode::OK, "a revocation is accepted");
        assert_eq!(refresh_with(&sim, &http, &refresh).await.status(), StatusCode::BAD_REQUEST, "the revoked token is refused");
        assert_eq!(userinfo_with(&sim, &http, &access).await.status(), StatusCode::UNAUTHORIZED, "its access token is revoked with it");

        let url = sim.base_url().join("id/revoke").expect("a valid revocation url");
        let unknown = post_form(&http, url, &[("token", "not-a-token")]).await;
        assert_eq!(unknown.status(), StatusCode::OK, "an unknown token is not an error (RFC 7009)");
        let violations = sim.check_invariants();
        assert!(violations.is_empty(), "the identity state is consistent: {violations:?}");
    }

    #[tokio::test]
    async fn a_short_lived_access_token_expires_and_refreshes() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = http();
        sim.control().set_token_lifetimes(60, 3_600).await.expect("set the token lifetimes");
        let (access, refresh) = sign_in(&sim, &http).await;
        assert_eq!(userinfo_with(&sim, &http, &access).await.status(), StatusCode::OK);

        sim.control().set_fault(Fault::ClockOffset(61)).await.expect("advance the sim clock");
        assert_eq!(userinfo_with(&sim, &http, &access).await.status(), StatusCode::UNAUTHORIZED, "the access token has expired");

        let rotated = refresh_with(&sim, &http, &refresh).await;
        assert_eq!(rotated.status(), StatusCode::OK, "the refresh token outlives the access token");
        let body: Value = rotated.json().await.expect("the token answer is JSON");
        let fresh_access = body["access_token"].as_str().expect("a fresh access token").to_owned();
        assert_eq!(userinfo_with(&sim, &http, &fresh_access).await.status(), StatusCode::OK, "the refreshed token works");
        let violations = sim.check_invariants();
        assert!(violations.is_empty(), "the identity state is consistent: {violations:?}");
    }
}
