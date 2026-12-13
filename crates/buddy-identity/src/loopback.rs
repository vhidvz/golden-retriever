//! The loopback listener for the one callback, and the sign-in attempt around it.
//!
//! The listener binds the IPv4 loopback literal on an ephemeral port (never `localhost`),
//! serves one request to `/callback` and closes when the attempt ends, whatever its outcome
//! (RFC 8252, section 7.3; D-015). The page it answers is in the language the browser asks
//! for; the app's own locale is not available this early.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::pkce::{self, Pkce};
use crate::tokens::{self, Discovery, Tokens};
use crate::{IdentityConfig, IdentityError, random_secret};

/// How long one connection may take to send its request head. A port probe that never sends
/// anything must not hold the callback path hostage.
const CONNECTION_READ_BOUND: Duration = Duration::from_secs(5);
/// A request head is a few hundred bytes; anything larger is not a browser callback.
const MAX_REQUEST_HEAD: usize = 16 * 1024;

/// One sign-in attempt: the PKCE pair and `state` it will accept, and the listener waiting
/// for its callback.
pub struct SignIn {
    http: reqwest::Client,
    cfg: IdentityConfig,
    discovery: Discovery,
    pkce: Pkce,
    state: String,
    listener: TcpListener,
    redirect_uri: String,
}

impl SignIn {
    /// Downloads the discovery document, binds `127.0.0.1:0` and builds the authorization URL
    /// for the system browser.
    pub async fn begin(cfg: &IdentityConfig) -> Result<(SignIn, Url), IdentityError> {
        Self::begin_at(cfg, 0).await
    }

    /// [`SignIn::begin`] on a chosen loopback port instead of an ephemeral one. Port 0 asks
    /// the OS for a free one; a test uses a held port to exercise the unavailable case.
    pub async fn begin_at(cfg: &IdentityConfig, port: u16) -> Result<(SignIn, Url), IdentityError> {
        let http = tokens::client(cfg)?;
        let discovery = tokens::discover(cfg, &http).await?;
        let pkce = pkce::new_pkce();
        let state = random_secret();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.map_err(|_| IdentityError::PortUnavailable)?;
        let address = listener.local_addr().map_err(|_| IdentityError::PortUnavailable)?;
        let redirect_uri = format!("http://{address}/callback");
        let mut authorize = discovery.authorization_endpoint.clone();
        {
            let mut query = authorize.query_pairs_mut();
            query.append_pair("response_type", "code");
            query.append_pair("client_id", cfg.client_id.as_str());
            query.append_pair("redirect_uri", &redirect_uri);
            query.append_pair("state", &state);
            query.append_pair("code_challenge", &pkce.challenge);
            query.append_pair("code_challenge_method", "S256");
            query.append_pair("scope", "openid offline_access");
        }
        Ok((SignIn { http, cfg: cfg.clone(), discovery, pkce, state, listener, redirect_uri }, authorize))
    }

    /// Waits for the callback, checks its `state`, exchanges its code and reads the account
    /// id. The listener is closed when this returns, whatever the outcome. `timeout` bounds
    /// the whole attempt, not only the wait: a callback that arrives in time but whose
    /// exchange never answers ends as [`IdentityError::Timeout`] too.
    pub async fn finish(self, timeout: Duration) -> Result<Tokens, IdentityError> {
        match tokio::time::timeout(timeout, self.serve_callback()).await {
            Ok(result) => result,
            Err(_) => Err(IdentityError::Timeout),
        }
    }

    async fn serve_callback(&self) -> Result<Tokens, IdentityError> {
        loop {
            let (mut stream, _) = self.listener.accept().await.map_err(|_| IdentityError::Cancelled)?;
            let head = match tokio::time::timeout(CONNECTION_READ_BOUND, read_request_head(&mut stream)).await {
                Ok(Some(head)) => head,
                _ => continue,
            };
            let language = Language::of(&head, self.cfg.language.as_deref());
            let Some(target) = request_target(&head) else {
                write_page(&mut stream, 400, &failure_page(language)).await;
                continue;
            };
            let (path, query) = split_target(target);
            if path != "/callback" {
                write_page(&mut stream, 404, &not_found_page(language)).await;
                continue;
            }
            let fields = query_fields(query);
            if fields.get("state").map(String::as_str) != Some(self.state.as_str()) {
                write_page(&mut stream, 400, &failure_page(language)).await;
                return Err(IdentityError::StateMismatch);
            }
            if fields.contains_key("error") {
                // The service's error text is for the app, not the page: the page only says
                // the sign-in did not complete, and the text never reaches this listener.
                write_page(&mut stream, 400, &failure_page(language)).await;
                return Err(IdentityError::Refused);
            }
            let Some(code) = fields.get("code") else {
                write_page(&mut stream, 400, &failure_page(language)).await;
                return Err(IdentityError::Protocol("the callback carries no code".into()));
            };
            match tokens::exchange_code(&self.http, &self.discovery, &self.cfg, code, &self.redirect_uri, &self.pkce.verifier).await {
                Ok(tokens) => {
                    write_page(&mut stream, 200, &success_page(language)).await;
                    return Ok(tokens);
                }
                Err(error) => {
                    write_page(&mut stream, 400, &failure_page(language)).await;
                    return Err(error);
                }
            }
        }
    }
}

/// Reads up to the end of the request head. An empty connection (a probe) gives `None`, so
/// the listener keeps waiting.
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

/// The request target of a GET, or `None` for any other shape.
fn request_target(head: &str) -> Option<&str> {
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if !method.eq_ignore_ascii_case("GET") {
        return None;
    }
    parts.next()
}

fn split_target(target: &str) -> (&str, &str) {
    match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    }
}

fn query_fields(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes()).map(|(name, value)| (name.into_owned(), value.into_owned())).collect()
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
/// otherwise the browser's, Persian when it prefers `fa`, English otherwise.
#[derive(Clone, Copy)]
enum Language {
    English,
    Persian,
}

impl Language {
    /// The app's language wins; without one (or with one this build does not know) the
    /// browser's `Accept-Language` decides. The tags are ranked by their `q` values, not by
    /// their order (RFC 9110, section 12.5.4), and a `q=0` tag is not acceptable at all.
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
                .filter_map(|parameter| parameter.trim().strip_prefix("q=").or_else(|| parameter.trim().strip_prefix("Q=")))
                .find_map(|value| value.trim().parse::<f32>().ok())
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
        Language::English => page("en", "ltr", "Sign-in complete", "You can return to the app."),
        Language::Persian => page("fa", "rtl", "ورود انجام شد", "می‌توانید به برنامه برگردید."),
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
    use std::collections::HashMap;
    use std::time::Duration;

    use http_stub::{Reply, Stub};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::pkce::pkce_from_verifier;
    use crate::test_support::{CLIENT_ID, discovery_document, placeholder_discovery_document};
    use crate::tokens::now_unix;

    fn config(issuer: &str) -> IdentityConfig {
        IdentityConfig { issuer: Url::parse(issuer).expect("the issuer is a url"), client_id: CLIENT_ID.into(), language: None }
    }

    fn config_in(issuer: &str, language: &str) -> IdentityConfig {
        IdentityConfig { language: Some(language.into()), ..config(issuer) }
    }

    fn param(url: &Url, name: &str) -> String {
        url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned()).expect("the url carries the parameter")
    }

    async fn begin_with(stub: &Stub) -> (SignIn, Url) {
        SignIn::begin(&config(&format!("{}/id", stub.base))).await.expect("begin a sign-in")
    }

    async fn send_callback(address: (&str, u16), path_and_query: &str, language: Option<&str>) -> String {
        let mut stream = TcpStream::connect(address).await.expect("reach the listener");
        let accept = language.map(|value| format!("Accept-Language: {value}\r\n")).unwrap_or_default();
        let request = format!("GET {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1\r\n{accept}Connection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.expect("send the callback");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.expect("read the page");
        answer
    }

    fn address_of(redirect: &Url) -> (&str, u16) {
        (redirect.host_str().expect("a host"), redirect.port().expect("an explicit port"))
    }

    #[tokio::test]
    async fn the_listener_binds_127_0_0_1() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = begin_with(&stub).await;

        assert_eq!(param(&authorize, "response_type"), "code");
        assert_eq!(param(&authorize, "client_id"), CLIENT_ID);
        assert_eq!(param(&authorize, "code_challenge_method"), "S256");
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        assert_eq!(redirect.scheme(), "http");
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");
        let port = redirect.port().expect("an explicit port");
        assert_ne!(port, 0);

        // The listener is bound and accepting before the browser opens.
        let stream = TcpStream::connect(("127.0.0.1", port)).await.expect("the listener is bound");
        drop(stream);
        drop(signin);
    }

    #[tokio::test]
    async fn a_callback_with_the_wrong_state_is_refused_and_closes_the_listener() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = begin_with(&stub).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let address = address_of(&redirect);
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });

        let answer = send_callback(address, "/callback?code=the-code&state=not-the-state", None).await;

        assert!(answer.starts_with("HTTP/1.1 400"), "the callback is refused: {answer}");
        assert!(answer.contains("Return to the app"), "the page tells the person what to do: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::StateMismatch));
        assert!(TcpStream::connect(address).await.is_err(), "the listener is closed");
    }

    #[tokio::test]
    async fn a_sign_in_without_a_callback_times_out() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, _authorize) = begin_with(&stub).await;

        let started = std::time::Instant::now();
        let result = signin.finish(Duration::from_millis(150)).await;

        assert_eq!(result.err(), Some(IdentityError::Timeout));
        assert!(started.elapsed() >= Duration::from_millis(150), "the attempt waits for its timeout");
    }

    #[tokio::test]
    async fn a_sign_in_completes_when_the_callback_carries_the_state() {
        let service = Stub::start(vec![
            Reply::json(
                200,
                r#"{"access_token":"access-1","token_type":"Bearer","expires_in":3600,"refresh_token":"refresh-1","scope":"openid offline_access"}"#,
            ),
            Reply::json(200, r#"{"sub":"account-1"}"#),
        ])
        .await;
        let discovery = Stub::start(vec![Reply::json(200, &discovery_document(&service.base))]).await;
        let (signin, authorize) = begin_with(&discovery).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let state = param(&authorize, "state");
        let before = now_unix();
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });

        let answer = send_callback(address_of(&redirect), &format!("/callback?code=the-code&state={state}"), None).await;

        assert!(answer.starts_with("HTTP/1.1 200"), "the page reports success: {answer}");
        let tokens = finish.await.expect("the sign-in task finishes").expect("the sign-in succeeds");
        assert_eq!(tokens.access.expose(), "access-1");
        assert_eq!(tokens.refresh.expose(), "refresh-1");
        assert_eq!(tokens.account_id, "account-1");
        assert!(tokens.access_expires_at >= before + 3600);

        // The exchange proves the verifier behind the challenge the browser was given.
        let requests = service.requests();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/id/token");
        let fields: HashMap<String, String> =
            url::form_urlencoded::parse(&requests[0].body).map(|(name, value)| (name.into_owned(), value.into_owned())).collect();
        assert_eq!(fields.get("grant_type").map(String::as_str), Some("authorization_code"));
        assert_eq!(fields.get("code").map(String::as_str), Some("the-code"));
        assert_eq!(fields.get("client_id").map(String::as_str), Some(CLIENT_ID));
        let verifier = fields.get("code_verifier").expect("the exchange carries the verifier");
        assert_eq!(pkce_from_verifier(verifier).challenge, param(&authorize, "code_challenge"));
        assert_eq!(requests[1].path, "/id/userinfo");
        assert_eq!(requests[1].header("authorization"), Some("Bearer access-1"));
    }

    #[tokio::test]
    async fn the_callback_page_follows_the_browsers_language() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = begin_with(&stub).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });

        let answer = send_callback(address_of(&redirect), "/callback?code=the-code&state=wrong", Some("fa-IR,fa;q=0.9,en;q=0.8")).await;

        assert!(answer.contains("dir=\"rtl\""), "the Persian page reads right to left: {answer}");
        assert!(answer.contains("برنامه"), "the Persian page is in Persian: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::StateMismatch));
    }

    /// D-036: the app's own language chooses the page, so a Persian app does not show an
    /// English page just because the browser prefers English.
    #[tokio::test]
    async fn the_callback_page_follows_the_apps_language_first() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = SignIn::begin(&config_in(&format!("{}/id", stub.base), "fa")).await.expect("begin a sign-in");
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });

        // The browser asks for English; the app is in Persian, and the app wins.
        let answer = send_callback(address_of(&redirect), "/callback?code=the-code&state=wrong", Some("en-US,en;q=0.9")).await;

        assert!(answer.contains("dir=\"rtl\""), "the app's language wins over the browser's: {answer}");
        assert!(answer.contains("برنامه"), "the page is in the app's language: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::StateMismatch));
    }

    /// Accept-Language ranks its tags by quality; the first listed is not always the preferred.
    /// A tag with `q=0` is not acceptable at all.
    #[tokio::test]
    async fn the_browser_languages_are_ranked_by_quality() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document()), Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = begin_with(&stub).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });
        let answer = send_callback(address_of(&redirect), "/callback?code=the-code&state=wrong", Some("en;q=0.4,fa;q=0.9")).await;
        assert!(answer.contains("dir=\"rtl\""), "the higher-quality tag wins, not the first: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::StateMismatch));

        let (signin, authorize) = begin_with(&stub).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let finish = tokio::spawn(async move { signin.finish(Duration::from_secs(5)).await });
        let answer = send_callback(address_of(&redirect), "/callback?code=the-code&state=wrong", Some("fa;q=0,en;q=0.5")).await;
        assert!(answer.contains("lang=\"en\""), "a q=0 language is not acceptable: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::StateMismatch));
    }

    /// A request for another path is a 404 in the language the person reads, not always English.
    #[tokio::test]
    async fn the_not_found_page_follows_the_browsers_language() {
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;
        let (signin, authorize) = begin_with(&stub).await;
        let redirect = Url::parse(&param(&authorize, "redirect_uri")).expect("the redirect is a url");
        let finish = tokio::spawn(async move { signin.finish(Duration::from_millis(200)).await });

        let answer = send_callback(address_of(&redirect), "/elsewhere", Some("fa-IR,fa;q=0.9")).await;

        assert!(answer.starts_with("HTTP/1.1 404"), "an unknown path is not found: {answer}");
        assert!(answer.contains("dir=\"rtl\""), "the 404 page reads in the browser's language: {answer}");
        assert!(answer.contains("پیدا نشد"), "the 404 page is in Persian: {answer}");
        assert_eq!(finish.await.expect("the sign-in task finishes").err(), Some(IdentityError::Timeout));
    }

    /// A port that another listener holds is unavailable, reported before a browser is opened.
    #[tokio::test]
    async fn a_busy_port_is_unavailable() {
        let held = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("hold a loopback port");
        let port = held.local_addr().expect("the held port").port();
        let stub = Stub::start(vec![Reply::json(200, &placeholder_discovery_document())]).await;

        let error = SignIn::begin_at(&config(&format!("{}/id", stub.base)), port).await.err();

        assert_eq!(error, Some(IdentityError::PortUnavailable));
    }
}
