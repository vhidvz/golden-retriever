//! The token endpoint, userinfo and revocation, over the endpoints the service's discovery
//! document names.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use url::Url;

use crate::{IdentityConfig, IdentityError, SecretToken};

/// The identity service's endpoints, as its discovery document names them.
pub(crate) struct Discovery {
    pub authorization_endpoint: Url,
    pub token_endpoint: Url,
    pub userinfo_endpoint: Url,
    pub revocation_endpoint: Option<Url>,
}

#[derive(Deserialize)]
struct DiscoveryDocument {
    authorization_endpoint: String,
    token_endpoint: String,
    userinfo_endpoint: String,
    #[serde(default)]
    revocation_endpoint: Option<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    expires_in: i64,
    refresh_token: String,
}

#[derive(Deserialize)]
struct UserInfoAnswer {
    sub: String,
}

/// A signed-in session: the pair of tokens and what they are for.
#[derive(Debug)]
pub struct Tokens {
    pub access: SecretToken,
    pub access_expires_at: i64,
    pub refresh: SecretToken,
    pub account_id: String,
}

/// A rotated token pair, before the account is read.
///
/// The token endpoint rotates the refresh token on every use, so a failure *after* its answer
/// (the userinfo call) would otherwise lose the new token: presenting the old one again reads
/// to the service as a replayed chain (RFC 9700, section 4.14). [`rotate`] hands the pair back
/// first so the caller can keep it; [`account_for`] reads the account separately.
#[derive(Debug)]
pub struct Rotated {
    pub access: SecretToken,
    pub access_expires_at: i64,
    pub refresh: SecretToken,
}

/// The HTTP client every exchange uses. The issuer decides the proxy: loopback traffic is
/// never sent through one. A redirect is not followed: the identity service has no reason to
/// redirect these calls, and following one could carry a token somewhere else.
pub(crate) fn client(cfg: &IdentityConfig) -> Result<reqwest::Client, IdentityError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("golden-retriever/", env!("CARGO_PKG_VERSION")));
    if is_loopback(&cfg.issuer) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|error| IdentityError::Protocol(format!("building the HTTP client: {error}")))
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Downloads the discovery document and parses its endpoints.
pub(crate) async fn discover(cfg: &IdentityConfig, http: &reqwest::Client) -> Result<Discovery, IdentityError> {
    let response = http.get(discovery_url(&cfg.issuer)?).send().await.map_err(transport)?;
    let document: DiscoveryDocument = answer_json(response).await?;
    Ok(Discovery {
        authorization_endpoint: endpoint(&document.authorization_endpoint, "the authorization endpoint")?,
        token_endpoint: endpoint(&document.token_endpoint, "the token endpoint")?,
        userinfo_endpoint: endpoint(&document.userinfo_endpoint, "the userinfo endpoint")?,
        revocation_endpoint: document.revocation_endpoint.as_deref().map(|raw| endpoint(raw, "the revocation endpoint")).transpose()?,
    })
}

/// The discovery URL is built by appending to the issuer. `Url::join` would replace the
/// issuer's last path segment instead of extending it.
fn discovery_url(issuer: &Url) -> Result<Url, IdentityError> {
    let text = format!("{}/.well-known/openid-configuration", issuer.as_str().trim_end_matches('/'));
    Url::parse(&text).map_err(|_| IdentityError::Protocol("the issuer does not form a discovery URL".into()))
}

fn endpoint(raw: &str, name: &str) -> Result<Url, IdentityError> {
    Url::parse(raw.trim()).map_err(|_| IdentityError::Protocol(format!("{name} is not a valid URL")))
}

/// Exchanges an authorization code for its token pair and reads the account id.
pub(crate) async fn exchange_code(
    http: &reqwest::Client,
    discovery: &Discovery,
    cfg: &IdentityConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<Tokens, IdentityError> {
    let response = post_form(
        http,
        &discovery.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", cfg.client_id.as_str()),
            ("code_verifier", verifier),
        ],
    )
    .await?;
    tokens_from(http, discovery, token_answer(response).await?).await
}

/// Rotates the refresh token and reads the account the new pair acts for.
pub async fn refresh(cfg: &IdentityConfig, refresh: &SecretToken) -> Result<Tokens, IdentityError> {
    let http = client(cfg)?;
    let discovery = discover(cfg, &http).await?;
    refresh_with(&http, &discovery, cfg, refresh).await
}

/// Rotates the refresh token *without* reading the account. The caller must keep
/// [`Rotated::refresh`] before anything else can fail: the service has already invalidated the
/// presented token, and presenting it again reads as theft and revokes the whole chain.
pub async fn rotate(cfg: &IdentityConfig, refresh: &SecretToken) -> Result<Rotated, IdentityError> {
    let http = client(cfg)?;
    let discovery = discover(cfg, &http).await?;
    let response = post_form(
        &http,
        &discovery.token_endpoint,
        &[("grant_type", "refresh_token"), ("refresh_token", refresh.expose()), ("client_id", cfg.client_id.as_str())],
    )
    .await?;
    let answer = token_answer(response).await?;
    pair_from(answer)
}

/// The account a fresh access token acts for: the userinfo endpoint's `sub`.
pub async fn account_for(cfg: &IdentityConfig, access: &SecretToken) -> Result<String, IdentityError> {
    let http = client(cfg)?;
    let discovery = discover(cfg, &http).await?;
    userinfo(&http, &discovery, access).await
}

fn pair_from(answer: TokenAnswer) -> Result<Rotated, IdentityError> {
    let access =
        SecretToken::new(answer.access_token).ok_or_else(|| IdentityError::Protocol("the token endpoint returned an empty access token".into()))?;
    let refresh =
        SecretToken::new(answer.refresh_token).ok_or_else(|| IdentityError::Protocol("the token endpoint returned an empty refresh token".into()))?;
    Ok(Rotated { access, access_expires_at: now_unix().saturating_add(answer.expires_in.max(0)), refresh })
}

pub(crate) async fn refresh_with(
    http: &reqwest::Client,
    discovery: &Discovery,
    cfg: &IdentityConfig,
    refresh: &SecretToken,
) -> Result<Tokens, IdentityError> {
    let response = post_form(
        http,
        &discovery.token_endpoint,
        &[("grant_type", "refresh_token"), ("refresh_token", refresh.expose()), ("client_id", cfg.client_id.as_str())],
    )
    .await?;
    tokens_from(http, discovery, token_answer(response).await?).await
}

/// Revokes the refresh token and, with it, the access tokens of its chain (RFC 7009).
pub async fn revoke(cfg: &IdentityConfig, refresh: &SecretToken) -> Result<(), IdentityError> {
    let http = client(cfg)?;
    let discovery = discover(cfg, &http).await?;
    let endpoint = discovery
        .revocation_endpoint
        .as_ref()
        .ok_or_else(|| IdentityError::Protocol("the discovery document names no revocation endpoint".into()))?;
    let response = post_form(&http, endpoint, &[("token", refresh.expose()), ("token_type_hint", "refresh_token")]).await?;
    checked(response).map(|_| ())
}

async fn tokens_from(http: &reqwest::Client, discovery: &Discovery, answer: TokenAnswer) -> Result<Tokens, IdentityError> {
    let Rotated { access, access_expires_at, refresh } = pair_from(answer)?;
    let account_id = userinfo(http, discovery, &access).await?;
    Ok(Tokens { access, access_expires_at, refresh, account_id })
}

async fn userinfo(http: &reqwest::Client, discovery: &Discovery, access: &SecretToken) -> Result<String, IdentityError> {
    let response = http.get(discovery.userinfo_endpoint.clone()).bearer_auth(access.expose()).send().await.map_err(transport)?;
    let answer: UserInfoAnswer = answer_json(response).await?;
    let subject = answer.sub.trim();
    if subject.is_empty() {
        return Err(IdentityError::Protocol("the userinfo answer carries no subject".into()));
    }
    Ok(subject.to_owned())
}

/// A form-encoded POST. Every value here is a protocol value, never a query parameter: the
/// code and the tokens travel in the body.
async fn post_form(http: &reqwest::Client, url: &Url, fields: &[(&str, &str)]) -> Result<reqwest::Response, IdentityError> {
    let body = {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            serializer.append_pair(name, value);
        }
        serializer.finish()
    };
    http.post(url.clone()).header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded").body(body).send().await.map_err(transport)
}

/// Reads a JSON answer after checking its status. A service that answers 5xx is down; a 4xx
/// is a refusal.
async fn answer_json<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> Result<T, IdentityError> {
    let response = checked(response)?;
    let text = response.text().await.map_err(transport)?;
    serde_json::from_str(&text).map_err(|_| IdentityError::Protocol("the identity service's answer is not valid JSON".into()))
}

async fn token_answer(response: reqwest::Response) -> Result<TokenAnswer, IdentityError> {
    let response = checked(response)?;
    let text = response.text().await.map_err(transport)?;
    serde_json::from_str(&text).map_err(|_| IdentityError::Protocol("the token answer is not valid".into()))
}

fn checked(response: reqwest::Response) -> Result<reqwest::Response, IdentityError> {
    let status = response.status().as_u16();
    match status {
        200..=299 => Ok(response),
        400..=499 => Err(IdentityError::Refused),
        500..=599 => Err(IdentityError::Unreachable),
        other => Err(IdentityError::Protocol(format!("the identity service answered HTTP {other}"))),
    }
}

fn transport(error: reqwest::Error) -> IdentityError {
    if error.is_decode() || error.is_body() {
        IdentityError::Protocol("the identity service's answer could not be read".into())
    } else {
        IdentityError::Unreachable
    }
}

/// The current instant in Unix seconds.
pub(crate) fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{CLIENT_ID, discovery_document};
    use http_stub::{Reply, Stub};

    fn config(issuer: &str) -> IdentityConfig {
        IdentityConfig { issuer: Url::parse(issuer).expect("the issuer is a url"), client_id: CLIENT_ID.into(), language: None }
    }

    #[test]
    fn debug_output_never_shows_a_token() {
        let tokens = Tokens {
            access: SecretToken::new("access-secret-value").expect("a token"),
            access_expires_at: 1_700_000_000,
            refresh: SecretToken::new("refresh-secret-value").expect("a token"),
            account_id: "account-1".into(),
        };
        let debug = format!("{tokens:?}");
        assert!(!debug.contains("access-secret-value"), "the access token never prints: {debug}");
        assert!(!debug.contains("refresh-secret-value"), "the refresh token never prints: {debug}");
        assert!(debug.contains("account-1"));
    }

    #[tokio::test]
    async fn refresh_rotates_the_pair_and_reads_the_account() {
        let service = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-2","token_type":"Bearer","expires_in":120,"refresh_token":"refresh-2","scope":"openid offline_access"}"#,
            ),
            Reply::json(200, r#"{"sub":"account-2"}"#),
        ])
        .await;
        let discovery = Stub::start(vec![Reply::json(200, &discovery_document(&service.base))]).await;
        let cfg = config(&format!("{}/id", discovery.base));
        let before = now_unix();

        let tokens = refresh(&cfg, &SecretToken::new("refresh-1").expect("a token")).await.expect("refresh the session");

        assert_eq!(tokens.access.expose(), "access-2");
        assert_eq!(tokens.refresh.expose(), "refresh-2");
        assert_eq!(tokens.account_id, "account-2");
        assert!(tokens.access_expires_at >= before + 120, "the lifetime is the service's: {tokens:?}");

        let requests = service.requests();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/id/token");
        let body = requests[0].body_text();
        assert!(body.contains("grant_type=refresh_token"), "the refresh grant is sent: {body}");
        assert!(body.contains("refresh_token=refresh-1"), "the presented token is sent: {body}");
        assert!(body.contains("client_id=golden-retriever-desktop"), "the client id is sent: {body}");
        assert_eq!(requests[1].path, "/id/userinfo");
        assert_eq!(requests[1].header("authorization"), Some("Bearer access-2"));
    }

    #[tokio::test]
    async fn revoke_ends_the_session_on_the_server() {
        let service = Stub::start(vec![Reply::json(200, "{}")]).await;
        let discovery = Stub::start(vec![Reply::json(200, &discovery_document(&service.base))]).await;
        let cfg = config(&format!("{}/id", discovery.base));

        revoke(&cfg, &SecretToken::new("refresh-1").expect("a token")).await.expect("revoke the session");

        let requests = service.requests();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/id/revoke");
        let body = requests[0].body_text();
        assert!(body.contains("token=refresh-1"), "the token is revoked: {body}");
        assert!(body.contains("token_type_hint=refresh_token"), "the hint names a refresh token: {body}");
    }

    // The token endpoint rotates the presented token before the account is read. A userinfo
    // failure after that must not lose the rotated token: the caller keeps it from `rotate`
    // and presents it next time, never the used one (RFC 9700, section 4.14).
    #[tokio::test]
    async fn a_rotation_is_kept_before_the_account_is_read() {
        let service = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-2","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-2","scope":"openid offline_access"}"#,
            ),
            Reply::json(503, ""),
        ])
        .await;
        let discovery =
            Stub::start(vec![Reply::json(200, &discovery_document(&service.base)), Reply::json(200, &discovery_document(&service.base))]).await;
        let cfg = config(&format!("{}/id", discovery.base));
        let before = now_unix();

        let rotated = rotate(&cfg, &SecretToken::new("refresh-1").expect("a token")).await.expect("the pair rotates");

        assert_eq!(rotated.refresh.expose(), "refresh-2", "the rotation is handed back before the account is read");
        assert_eq!(rotated.access.expose(), "access-2");
        assert!(rotated.access_expires_at >= before + 3600);
        let requests = service.requests();
        assert_eq!(requests.len(), 1, "a rotation reads no account");
        assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("POST", "/id/token"));

        let error = account_for(&cfg, &rotated.access).await.err();
        assert_eq!(error, Some(IdentityError::Unreachable), "the account read can fail after the rotation is safe");
    }

    #[tokio::test]
    async fn account_for_reads_the_userinfo_subject() {
        let service = Stub::start(vec![Reply::json(200, r#"{"sub":"account-2"}"#)]).await;
        let discovery = Stub::start(vec![Reply::json(200, &discovery_document(&service.base))]).await;
        let cfg = config(&format!("{}/id", discovery.base));

        let subject = account_for(&cfg, &SecretToken::new("access-2").expect("a token")).await.expect("read the account");

        assert_eq!(subject, "account-2");
        let requests = service.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].path, "/id/userinfo");
        assert_eq!(requests[0].header("authorization"), Some("Bearer access-2"));
    }

    #[tokio::test]
    async fn a_refused_refresh_is_refused_and_a_down_service_is_unreachable() {
        let service = Stub::start(vec![Reply::json(400, r#"{"error":"invalid_grant"}"#)]).await;
        let discovery = Stub::start(vec![Reply::json(200, &discovery_document(&service.base))]).await;
        let cfg = config(&format!("{}/id", discovery.base));
        assert_eq!(refresh(&cfg, &SecretToken::new("used-1").expect("a token")).await.err(), Some(IdentityError::Refused));

        let down = Stub::start(vec![Reply::json(503, "")]).await;
        let cfg = config(&format!("{}/id", down.base));
        assert_eq!(refresh(&cfg, &SecretToken::new("used-2").expect("a token")).await.err(), Some(IdentityError::Unreachable));
    }
}
