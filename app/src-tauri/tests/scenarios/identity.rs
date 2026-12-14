//! SC-50 to SC-53 and SC-62: signing in through the system browser, the session that
//! survives an expired access token, a refused refresh, an interrupted sign-in, and an
//! identity service that is down.
//!
//! The sign-in scenarios drive the app's real flow. The system browser is a test `Opener`:
//! it records the authorize URL and follows the redirect with the suite's own HTTP client,
//! exactly as a browser would, including the final request to the loopback callback.

use crate::support::{self, Fixture, assert_clean};
use golden_retriever_lib::testing;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

/// The metered catalogue model and its one-answer charge, as the other suites compute them.
fn charged_for_hi() -> i64 {
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    support::price_micro(support::actual_cost_micro(&model, "hi"), support::MARGIN_BP)
}

/// How a test browser treats the authorize redirect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Follow {
    /// Follow it as a browser would.
    AsIs,
    /// Follow it with another `state`, as a forged callback would.
    WrongState,
    /// Follow it with another `code`, as a wrong value would.
    WrongCode,
    /// Do not follow it: the person closed the browser.
    Closed,
}

/// The system browser, substituted: it records every page it would open and follows the
/// authorize redirect to the loopback callback.
struct Browser {
    follow: Follow,
    opened: Mutex<Vec<Url>>,
    outcome: Arc<Mutex<Option<Result<(), String>>>>,
}

impl Browser {
    fn new(follow: Follow) -> Browser {
        Browser { follow, opened: Mutex::new(Vec::new()), outcome: Arc::new(Mutex::new(None)) }
    }

    fn opened(&self) -> Vec<Url> {
        self.opened.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.outcome.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    /// One query parameter of the authorize URL it was given.
    fn param(&self, name: &str) -> String {
        self.opened()
            .first()
            .and_then(|url| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned()))
            .unwrap_or_else(|| panic!("the authorize URL names {name}"))
    }

    fn redirect_uri(&self) -> Url {
        Url::parse(&self.param("redirect_uri")).expect("the redirect is a url")
    }
}

impl testing::Opener for Browser {
    fn open_url(&self, url: &Url) -> Result<(), String> {
        self.opened.lock().unwrap_or_else(|poison| poison.into_inner()).push(url.clone());
        if self.follow == Follow::Closed {
            return Ok(());
        }
        let follow = self.follow;
        let url = url.clone();
        let outcome = Arc::clone(&self.outcome);
        tokio::spawn(async move {
            let result = follow_authorize(url, follow).await;
            *outcome.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(result);
        });
        Ok(())
    }

    fn open_path(&self, _path: &std::path::Path) -> Result<(), String> {
        Ok(())
    }
}

/// The browser's side of the dance: the authorize endpoint redirects to `127.0.0.1`, and the
/// browser requests that callback, which is what the app's listener answers.
async fn follow_authorize(authorize: Url, follow: Follow) -> Result<(), String> {
    let client = support::http();
    let response = client.get(authorize).send().await.map_err(|error| format!("the authorize page: {error}"))?;
    if response.status() != reqwest::StatusCode::FOUND {
        return Err(format!("the authorize endpoint answered {} rather than a redirect", response.status()));
    }
    let location = response.headers().get("location").and_then(|value| value.to_str().ok()).ok_or("the redirect names no location")?.to_owned();
    let mut callback = Url::parse(&location).map_err(|error| format!("the redirect is not a url: {error}"))?;
    if follow == Follow::WrongState || follow == Follow::WrongCode {
        let tampered = if follow == Follow::WrongState { "state" } else { "code" };
        let pairs: Vec<(String, String)> = callback.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
        {
            let mut query = callback.query_pairs_mut();
            query.clear();
            for (name, value) in pairs {
                if name == tampered {
                    query.append_pair(&name, "not-the-apps-value");
                } else {
                    query.append_pair(&name, &value);
                }
            }
        }
    }
    // Any answer is the listener's page; the scenario asserts the app's own outcome.
    client.get(callback).send().await.map_err(|error| format!("the loopback callback: {error}"))?;
    Ok(())
}

/// Waits for the browser's follow task to finish, failing the test instead of hanging.
async fn browser_done(browser: &Browser) {
    support::wait_until(|| browser.outcome().is_some()).await;
    assert_eq!(browser.outcome(), Some(Ok(())), "the browser followed the redirect");
}

/// A sign-in through the app's real flow, returning the fixture, the in-memory store and the
/// signed-in state. `access_secs` sets the sim's access-token lifetime before sign-in.
async fn signed_in(tag: &str, access_secs: Option<i64>) -> (Fixture, Arc<support::MemoryStore>, testing::AppState) {
    let fixture = Fixture::bare(tag, support::sim_config()).await;
    support::write_gateways(&fixture.paths, &fixture.sim);
    if let Some(access) = access_secs {
        fixture.sim.control().set_token_lifetimes(access, 3_600).await.expect("set the token lifetimes");
    }
    let store = Arc::new(support::MemoryStore::default());
    let state = support::state_with_store(fixture.paths.clone(), None, support::DEAD_LOCAL, fixture.clock.clone(), Arc::clone(&store));
    let browser = Browser::new(Follow::AsIs);
    testing::sign_in(&state, &browser, Duration::from_secs(5), 0).await.expect("the sign-in completes");
    browser_done(&browser).await;
    (fixture, store, state)
}

/// Runs one turn with the prompt "hi".
async fn run(state: &testing::AppState, route: testing::Route, model: &str, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, route, model, "hi", false), &events, Arc::new(tokio::sync::Notify::new())).await;
    events
}

/// Revokes a refresh token on the sim, as the server would when the person signs out elsewhere.
async fn revoke_on_server(sim: &support::SimTarget, token: &str) {
    let url = sim.base_url().join("id/revoke").expect("a valid revocation url");
    let response = support::http()
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!("token={token}&token_type_hint=refresh_token"))
        .send()
        .await
        .expect("reach the revocation endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "the revocation is accepted");
}

/// Presents an already-rotated refresh token again, as a thief would. The sim answers with a
/// refusal and revokes the whole chain (RFC 9700, section 4.14).
async fn replay_on_server(sim: &support::SimTarget, token: &str) {
    let url = sim.base_url().join("id/token").expect("a valid token url");
    let response = support::http()
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(format!("grant_type=refresh_token&refresh_token={token}&client_id={}", gateway_sim::SIM_CLIENT_ID))
        .send()
        .await
        .expect("reach the token endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST, "the replayed token is refused");
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

// SC-50: the system browser opens with PKCE (S256) and state; the redirect is on 127.0.0.1;
// the refresh token is in the credential store and nowhere else. A fresh launch resumes the
// session from that store (D-015).
#[tokio::test]
async fn sc_50_sign_in() {
    let fixture = Fixture::bare("sc50", support::sim_config()).await;
    support::write_gateways(&fixture.paths, &fixture.sim);
    let store = Arc::new(support::MemoryStore::default());
    let state = support::state_with_store(fixture.paths.clone(), None, support::DEAD_LOCAL, fixture.clock.clone(), Arc::clone(&store));
    let browser = Browser::new(Follow::AsIs);

    testing::sign_in(&state, &browser, Duration::from_secs(5), 0).await.expect("the sign-in completes");
    browser_done(&browser).await;

    let session = state.session().expect("a session");
    assert_eq!(session.account_id, gateway_sim::SIM_ACCOUNT_ID, "the account id comes from userinfo");

    // The authorize URL the system browser received.
    assert_eq!(browser.opened().len(), 1, "one page was opened");
    assert_eq!(browser.param("response_type"), "code");
    assert_eq!(browser.param("client_id"), gateway_sim::SIM_CLIENT_ID);
    assert_eq!(browser.param("code_challenge_method"), "S256");
    let challenge = browser.param("code_challenge");
    assert_eq!(challenge.len(), 43, "an S256 challenge is 43 base64url characters: {challenge}");
    assert!(
        challenge.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "the challenge is base64url without padding: {challenge}"
    );
    let state_value = browser.param("state");
    assert!(!state_value.is_empty(), "the attempt carries its state");
    let redirect = browser.redirect_uri();
    assert_eq!(redirect.scheme(), "http");
    assert_eq!(redirect.host_str(), Some("127.0.0.1"), "the redirect is the IPv4 loopback literal, never localhost");
    assert!(redirect.port().is_some_and(|port| port != 0), "the loopback port is explicit");
    assert_eq!(redirect.path(), "/callback");

    // D-015: the refresh token is in the credential store and nowhere else.
    let refresh = store.stored().expect("the store holds the refresh token");
    assert!(!refresh.is_empty());

    // The store is what resumes the session on a later launch.
    drop(state);
    let resumed = support::state_with_store(fixture.paths.clone(), None, support::DEAD_LOCAL, fixture.clock.clone(), Arc::clone(&store));
    assert!(testing::resume_session(&resumed).await, "a stored refresh token resumes the session");
    assert_eq!(resumed.session().expect("a resumed session").account_id, gateway_sim::SIM_ACCOUNT_ID);

    assert_clean(&fixture.sim);
}

// SC-51: the access token expires mid-session. The chat gets 401, the app refreshes once,
// reloads the connections, and retries once; the answer arrives and only the answer is
// charged — the refused request is not metered.
#[tokio::test]
async fn sc_51_the_access_token_expires_and_one_refresh_retries() {
    let (fixture, store, state) = signed_in("sc51", Some(60)).await;
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let charged = charged_for_hi();

    // Sixty seconds on, the access token the app holds is expired; the refresh token is not.
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("expire the access token");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc51").await;

    assert!(events.finished(), "the turn succeeds after one refresh and one retry: {:?}", events.all());
    assert!(events.failed().is_empty(), "{:?}", events.all());
    assert!(state.signed_in(), "a successful refresh keeps the person signed in");
    assert!(store.stored().is_some(), "the rotated refresh token is stored");
    assert!(!state.identity.sign_in_unreachable());

    // One answer was charged: the refused 401 was not metered and the retry was not doubled.
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged) },
        "one answer, one charge"
    );

    // The rotated token is the one the next request uses.
    let again = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc51-again").await;
    assert!(again.finished(), "the rotated session works: {:?}", again.all());
    assert_clean(&fixture.sim);
}

// SC-52: the refresh fails. The person is signed out with a message, paid routes are
// blocked, and the local route and his life are untouched. Both ways a chain dies: the
// refresh token revoked on the server, and an already-rotated token replayed.
#[tokio::test]
async fn sc_52_a_failed_refresh_signs_out() {
    // The refresh token revoked: the next refresh is refused.
    let (fixture, store, state) = signed_in("sc52a", Some(60)).await;
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    assert!(matches!(state.account.entitlements().credits, testing::CreditState::Balance { .. }), "a credit is known before the refusal");
    let presented = store.stored().expect("a stored refresh token");
    revoke_on_server(&fixture.sim, &presented).await;
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("expire the access token");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc52a").await;

    assert_eq!(events.failed(), [(testing::FailureCode::NotSignedIn, None)], "signed out with a message");
    assert!(!state.signed_in(), "the session is ended");
    assert!(store.stored().is_none(), "the refused token is deleted from the store");
    // The refused session leaves no stale pass or balance beside "not signed in".
    let overview = testing::account_overview(&state).await;
    assert_eq!(overview["signed_in"], false);
    assert_eq!(overview["entitlements"]["time_pass"]["state"], "unknown", "no stale pass");
    assert_eq!(overview["entitlements"]["credits"]["state"], "unknown", "no stale balance");

    // Paid routes are blocked; the blocked attempt sends nothing.
    let before = fixture.sim.requests_served();
    let blocked = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc52a-blocked").await;
    assert_eq!(blocked.failed(), [(testing::FailureCode::NotSignedIn, None)]);
    assert_eq!(fixture.sim.requests_served(), before, "a blocked route sends no request");

    // The local route and his life are untouched.
    let local = support::local_runtime(vec![support::local_chat_reply()]).await;
    let local_state = support::state_with_store(fixture.paths.clone(), None, &local.base, fixture.clock.clone(), Arc::clone(&store));
    let local_events = run(&local_state, testing::Route::Local, "gemma4:e4b", "sc52-local").await;
    assert!(local_events.finished(), "the local route still answers: {:?}", local_events.all());
    let status = local_state.life.status();
    assert!(!status.state.name.is_empty(), "his life still runs without an account");

    // A rotated token replayed: the chain is revoked, and the next refresh signs out too.
    let (fixture, store, state) = signed_in("sc52b", Some(60)).await;
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let original = store.stored().expect("a stored refresh token");
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("expire the access token");
    let refreshed = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc52b-rotate").await;
    assert!(refreshed.finished(), "one refresh rotates the pair: {:?}", refreshed.all());
    let rotated = store.stored().expect("the rotated token is stored");
    assert_ne!(rotated, original, "the token was rotated");

    replay_on_server(&fixture.sim, &original).await;
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(122)).await.expect("expire the new access token too");
    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc52b").await;

    assert_eq!(events.failed(), [(testing::FailureCode::NotSignedIn, None)], "the replay ends the session");
    assert!(!state.signed_in());
    assert!(store.stored().is_none());
    let overview = testing::account_overview(&state).await;
    assert_eq!(overview["entitlements"]["time_pass"]["state"], "unknown", "no stale pass after the replay");
    assert_eq!(overview["entitlements"]["credits"]["state"], "unknown", "no stale balance after the replay");
    assert_clean(&fixture.sim);
}

// SC-53: sign-in interrupted four ways - a closed browser, a wrong state, a wrong code and a
// busy port. Each leaves no session with a clear message, the listener is closed, and Try
// again works.
#[tokio::test]
async fn sc_53_an_interrupted_sign_in_leaves_no_session() {
    let fixture = Fixture::bare("sc53", support::sim_config()).await;
    support::write_gateways(&fixture.paths, &fixture.sim);
    let store = Arc::new(support::MemoryStore::default());
    let state = support::state_with_store(fixture.paths.clone(), None, support::DEAD_LOCAL, fixture.clock.clone(), Arc::clone(&store));

    // The browser is closed: no callback arrives within the attempt's bound.
    let closed = Browser::new(Follow::Closed);
    let error = testing::sign_in(&state, &closed, Duration::from_millis(200), 0).await.err();
    assert_eq!(error, Some(testing::SignInError::Interrupted), "a closed browser is an interrupted sign-in");
    assert!(!state.signed_in(), "no session");
    assert!(store.stored().is_none(), "nothing was stored");
    let redirect = closed.redirect_uri();
    assert!(
        tokio::net::TcpStream::connect((redirect.host_str().expect("a host"), redirect.port().expect("a port"))).await.is_err(),
        "the listener is closed after the timeout"
    );

    // A callback with another state: refused before the code is exchanged.
    let wrong_state = Browser::new(Follow::WrongState);
    let error = testing::sign_in(&state, &wrong_state, Duration::from_secs(5), 0).await.err();
    browser_done(&wrong_state).await;
    assert_eq!(error, Some(testing::SignInError::Interrupted), "a mismatched state is an interrupted sign-in");
    assert!(!state.signed_in());
    let redirect = wrong_state.redirect_uri();
    assert!(
        tokio::net::TcpStream::connect((redirect.host_str().expect("a host"), redirect.port().expect("a port"))).await.is_err(),
        "the listener is closed after the refusal"
    );

    // A callback with a code the service does not know: the exchange is refused.
    let wrong_code = Browser::new(Follow::WrongCode);
    let error = testing::sign_in(&state, &wrong_code, Duration::from_secs(5), 0).await.err();
    browser_done(&wrong_code).await;
    assert_eq!(error, Some(testing::SignInError::Refused), "a wrong code is a refusal");
    assert!(!state.signed_in());

    // A loopback port another listener holds: unavailable before a browser is opened.
    let held = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("hold a loopback port");
    let port = held.local_addr().expect("the held address").port();
    let unopened = Browser::new(Follow::AsIs);
    let error = testing::sign_in(&state, &unopened, Duration::from_secs(5), port).await.err();
    assert_eq!(error, Some(testing::SignInError::PortUnavailable), "a busy port is unavailable");
    assert!(unopened.opened().is_empty(), "no page is opened when the port cannot be bound");
    drop(held);

    // Try again works.
    let retry = Browser::new(Follow::AsIs);
    testing::sign_in(&state, &retry, Duration::from_secs(5), 0).await.expect("the retry signs in");
    browser_done(&retry).await;
    assert!(state.signed_in(), "the retry leaves a session");
    assert!(store.stored().is_some(), "and its refresh token is stored");
    assert_clean(&fixture.sim);
}

// SC-62: the identity service is down at refresh. The session is kept, not signed out; the
// paid routes read "can't reach sign-in" and try again later, when the service is back.
#[tokio::test]
async fn sc_62_an_unreachable_identity_keeps_the_session() {
    let (fixture, store, state) = signed_in("sc62", Some(60)).await;
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let charged = charged_for_hi();
    let refresh = store.stored().expect("a stored refresh token");

    // The access token expires; the identity service answers as down at refresh.
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("expire the access token");
    fixture
        .sim
        .control()
        .set_fault(gateway_sim::Fault::Status { path: "id/.well-known/openid-configuration".into(), code: 500, retry_after: None })
        .await
        .expect("take the identity service down");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc62").await;

    assert_eq!(events.failed(), [(testing::FailureCode::SignInUnreachable, None)], "the route reads can't reach sign-in");
    assert!(events.deltas().is_empty(), "nothing streamed");
    assert!(state.signed_in(), "SC-62: the session is kept, not signed out");
    assert!(state.identity.sign_in_unreachable());
    assert_eq!(state.sign_in_state(), testing::SignInState::Unreachable);
    assert_eq!(store.stored().as_deref(), Some(refresh.as_str()), "the refresh token is kept for a later try");

    // The service is back; the sim's clock still says the access token is expired. The next
    // paid attempt is the "retry later": it refreshes successfully and answers.
    fixture.sim.control().clear_faults().await.expect("bring the identity service back");
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("keep the access token expired");
    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc62-retry").await;

    assert!(events.finished(), "the retry later succeeds: {:?}", events.all());
    assert!(!state.identity.sign_in_unreachable(), "the retry cleared the unreachable state");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged) },
        "the refused 401 was not metered; only the answered request was"
    );

    // The local route and his life are untouched by the identity outage.
    let local = support::local_runtime(vec![support::local_chat_reply()]).await;
    let local_state = support::state_with_store(fixture.paths.clone(), None, &local.base, fixture.clock.clone(), Arc::clone(&store));
    let local_events = run(&local_state, testing::Route::Local, "gemma4:e4b", "sc62-local").await;
    assert!(local_events.finished(), "the local route still answers: {:?}", local_events.all());
    let status = local_state.life.status();
    assert!(!status.state.name.is_empty(), "his life still runs while the identity service is down");
    assert_clean(&fixture.sim);
}

// SC-51's purchase half: the same one refresh and one retry, with the idempotency key fixed.
// An expired access token must not create a second checkout, and a later poll must read the
// same one after its own refresh.
#[tokio::test]
async fn a_purchase_refreshes_once_after_an_expired_access_token() {
    let (fixture, _store, state) = signed_in("sc51-purchase", Some(60)).await;
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(61)).await.expect("expire the access token");

    let started = support::start_purchase(&state, &fixture.opener, testing::Purchase::TopUp { amount_cents: 500 }).await;

    assert_eq!(started["state"], "awaiting_payment", "the purchase starts after one refresh");
    let attempt = support::attempt_id(&started);
    let session = support::session_id(&started);
    let attempts = support::persisted_attempts(&fixture.paths);
    assert_eq!(attempts.len(), 1, "one attempt was recorded");
    let key = attempts[0]["idempotency_key"].as_str().expect("one idempotency key").to_owned();
    let report = fixture.sim.control().account_report(gateway_sim::SIM_ACCOUNT_ID).await.expect("read the books");
    assert_eq!(report["data"]["sessions"], 1, "one checkout");
    assert_eq!(report["data"]["client_keys"], serde_json::json!([key]), "under the attempt's key");

    // The poll after another expiry refreshes once more and reads the same checkout.
    fixture.sim.control().set_fault(gateway_sim::Fault::ClockOffset(122)).await.expect("expire the refreshed access token");
    let polled = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the poll succeeds after one refresh");
    let view = serde_json::to_value(polled).expect("an attempt view");
    assert_eq!(support::session_id(&view), session, "the same checkout");
    let report = fixture.sim.control().account_report(gateway_sim::SIM_ACCOUNT_ID).await.expect("read the books");
    assert_eq!(report["data"]["sessions"], 1, "no second checkout");
    assert_eq!(report["data"]["client_keys"], serde_json::json!([key]), "still one key");
    assert_eq!(support::persisted_attempts(&fixture.paths).len(), 1, "still one attempt");
    assert!(state.signed_in(), "the rotation kept the session");
    assert_clean(&fixture.sim);
}

// A token is a secret: after a sign-in, every file under the data and config folders and the
// log is searched for both tokens; there is no match (SC-50). The log sink is process-wide,
// so the test takes the suite's log lock and points it at this fixture before signing in: the
// search then really covers the file the sign-in's own lines wrote.
#[tokio::test]
async fn refresh_tokens_never_reach_a_file_or_log() {
    let fixture = Fixture::bare("sc50-search", support::sim_config()).await;
    support::write_gateways(&fixture.paths, &fixture.sim);
    let store = Arc::new(support::MemoryStore::default());
    let state = support::state_with_store(fixture.paths.clone(), None, support::DEAD_LOCAL, fixture.clock.clone(), Arc::clone(&store));

    let _log = testing::log_test_guard().await;
    testing::redirect_log(fixture.paths.log_dir());
    let browser = Browser::new(Follow::AsIs);
    testing::sign_in(&state, &browser, Duration::from_secs(5), 0).await.expect("the sign-in completes");
    browser_done(&browser).await;

    let access = state.session().expect("a session").token.expose().to_owned();
    let refresh = store.stored().expect("the store holds the refresh token");
    let log = fixture.paths.log_dir().join("golden-retriever.log");
    let logged = std::fs::read_to_string(&log).expect("the sign-in wrote its log");
    assert!(logged.contains("signed in"), "the searched log is the one this sign-in wrote: {logged}");

    let mut files = Vec::new();
    files_under(&state.paths.data_dir, &mut files);
    files_under(&state.paths.config_dir, &mut files);
    assert!(files.contains(&log), "the sign-in's log is among the searched files");
    for file in &files {
        let bytes = std::fs::read(file).unwrap_or_default();
        assert!(!contains(&bytes, access.as_bytes()), "{} carries the access token", file.display());
        assert!(!contains(&bytes, refresh.as_bytes()), "{} carries the refresh token", file.display());
    }
}
