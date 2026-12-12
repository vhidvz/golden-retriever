//! The one place the scenario suite sets itself up.
//!
//! A scenario starts the in-process sim, signs its test account in through the sim's own
//! identity service (PKCE, S256), writes `gateways.json` with the sim's loopback URLs, and
//! builds the app's `AppState` in a temp directory with a clock the test moves by hand.
//!
//! T3.7 will read `BUDDY_SCENARIO_BASE_URL` and `BUDDY_SCENARIO_TOKEN` here to target staging
//! and skip the scenarios that need fault control; the setup is kept in this file for that.

#![allow(dead_code)] // Each scenario file uses the part it needs.

use gateway_sim::{Route as SimRoute, SIM_ACCOUNT_ID, SIM_CLIENT_ID, ServerSettings, Sim, SimConfig, SimModel, SimPlan};
use golden_retriever_lib::testing::{
    self, AccountSession, AppState, ChatMessage, ChatTurn, FakeClock, ModelEvent, Opener, Paths, Purchase, Route, SecretToken,
};
use http_stub::{Reply, Stub};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

/// The metered catalogue model: a 100-token cap at one micro-dollar per million tokens, so
/// one answer's four completion tokens cost four micro-dollars upstream and six charged.
pub const METERED_MODEL: &str = "companion-metered";
/// The pass catalogue model, priced like the metered one.
pub const PASS_MODEL: &str = "companion-pass";
/// A pass model whose upstream rate is above the default pass ceiling (SC-34).
pub const CEILING_MODEL: &str = "companion-above-ceiling";
/// A metered model whose reservation never fits a small balance (SC-22).
pub const EXPENSIVE_MODEL: &str = "companion-expensive";

/// The sim's default policy margin (30%), used by the estimate helpers below.
pub const MARGIN_BP: u16 = 3_000;
/// The app's per-round completion cap (`MAX_TOKENS` in `chat.rs`).
pub const APP_MAX_TOKENS: u32 = 1_024;

/// One installed local model, as the stub runtime lists it.
pub const LOCAL_TAGS: &str = r#"{"models":[
    {"name":"gemma4:e4b","size":1000000,
     "details":{"family":"gemma","parameter_size":"4B","quantization_level":"Q4_K_M"}}
]}"#;

/// The pieces every scenario needs: a temp directory, a running sim with a signed-in test
/// account, the app's paths and a clock the test moves.
pub struct Fixture {
    pub dir: TempDir,
    pub paths: Paths,
    pub sim: Sim,
    pub session: AccountSession,
    pub clock: Arc<FakeClock>,
    pub opener: testing::TestOpener,
}

impl Fixture {
    /// A sim started from `config`, its test account signed in, and `gateways.json` written.
    pub async fn start(tag: &str, config: SimConfig) -> Fixture {
        let fixture = Fixture::bare(tag, config).await;
        write_gateways(&fixture.paths, &fixture.sim);
        fixture
    }

    /// The same, with no `gateways.json`: the "not set up" state.
    pub async fn bare(tag: &str, config: SimConfig) -> Fixture {
        let dir = TempDir::new(tag);
        let paths = testing::paths_in(&dir.0).expect("the scenario paths");
        let sim = Sim::start(config).await;
        // A long token lifetime so a scenario may move the sim's clock weeks ahead without
        // the access token expiring (the pass scenarios do).
        sim.control().set_token_lifetimes(90 * 24 * 60 * 60, 90 * 24 * 60 * 60).await.expect("set the token lifetimes");
        let session = sign_in(&sim).await;
        let clock = Arc::new(FakeClock::new(1_700_000_000, 0.0));
        Fixture { dir, paths, sim, session, clock, opener: testing::TestOpener::new() }
    }

    /// The state a scenario drives, with a dead local runtime.
    pub fn state(&self) -> AppState {
        self.state_with_local(DEAD_LOCAL)
    }

    /// The state with an explicit local runtime.
    pub fn state_with_local(&self, local_url: &str) -> AppState {
        app_state(self.paths.clone(), Some(self.session.clone()), local_url, self.clock.clone())
    }
}

/// A unique directory under the system temp dir, removed when the test ends.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("gr-scenario-{tag}-{}-{nanos}-{serial}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create the scenario directory");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One plan row, at the owner's price for the app's own plan keys.
pub fn plan(key: &str, months: u32, price_cents: i64) -> SimPlan {
    SimPlan { key: key.to_owned(), months, price_cents, currency: "usd".to_owned(), lookup_key: key.to_owned(), active: true }
}

/// One catalogue model with a 100-token output cap and a tool-capable list entry.
pub fn model(public_id: &str, route: SimRoute, prompt_rate: i64, completion_rate: i64) -> SimModel {
    SimModel {
        public_id: public_id.to_owned(),
        display_name: public_id.to_owned(),
        route,
        offered: true,
        allowed_operations: vec!["chat".to_owned()],
        max_output_tokens: 100,
        context_length: 8_192,
        prompt_rate_micro_per_mtok: prompt_rate,
        completion_rate_micro_per_mtok: completion_rate,
        supported_parameters: vec!["tools".to_owned()],
        restricted_regions: Vec::new(),
    }
}

/// The sim the scenarios share: the owner's three plans and four catalogue models.
pub fn sim_config() -> SimConfig {
    SimConfig {
        plans: vec![plan("cloud_pass_1m", 1, 500), plan("cloud_pass_3m", 3, 1_000), plan("cloud_pass_9m", 9, 2_000)],
        catalog: vec![
            model(METERED_MODEL, SimRoute::Metered, 0, 1_000_000),
            model(PASS_MODEL, SimRoute::TimePass, 0, 1_000_000),
            model(CEILING_MODEL, SimRoute::TimePass, 0, 20_000_000),
            model(EXPENSIVE_MODEL, SimRoute::Metered, 0, 100_000_000_000),
        ],
        settings: ServerSettings::default(),
    }
}

/// A loopback HTTP client that never goes through a proxy.
pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("build the scenario HTTP client")
}

/// Signs the sim's one test account in through its identity service with PKCE (S256) and
/// returns the session the app would hold. The verifier is RFC 7636 Appendix B's public test
/// value; it protects nothing here and is not a credential.
pub async fn sign_in(sim: &Sim) -> AccountSession {
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const REDIRECT: &str = "http://127.0.0.1:45123/callback";
    const STATE: &str = "scenario-state";
    let client = http();
    let mut authorize = sim.base_url().join("id/authorize").expect("a valid authorize path");
    authorize
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", SIM_CLIENT_ID)
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("state", STATE)
        .append_pair("code_challenge", CHALLENGE)
        .append_pair("code_challenge_method", "S256")
        .append_pair("scope", "openid offline_access");
    let response = client.get(authorize).send().await.expect("reach the sim's authorize endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::FOUND, "the sim approves its test account at once");
    let location = response.headers().get("location").and_then(|value| value.to_str().ok()).expect("the redirect location").to_owned();
    assert_eq!(query_value(&location, "state").as_deref(), Some(STATE), "the state is echoed");
    let code = query_value(&location, "code").expect("the redirect carries the code");

    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", REDIRECT),
        ("client_id", SIM_CLIENT_ID),
        ("code_verifier", VERIFIER),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={value}"))
    .collect::<Vec<String>>()
    .join("&");
    let response = client
        .post(sim.base_url().join("id/token").expect("a valid token path"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .expect("reach the sim's token endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "the code is exchanged");
    let body: serde_json::Value = response.json().await.expect("the token response is JSON");
    let access = body["access_token"].as_str().expect("the token response carries an access token").to_owned();
    AccountSession { account_id: SIM_ACCOUNT_ID.to_owned(), token: SecretToken::new(access).expect("the sim issued a token") }
}

/// One query parameter of a URL, without percent-decoding (the sim's values are plain).
fn query_value(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| value.to_owned())
    })
}

/// Writes `gateways.json` with the sim's model and payment URLs, as the person's setup would.
pub fn write_gateways(paths: &Paths, sim: &Sim) {
    write_gateways_with_top_up_min(paths, sim, 500);
}

/// The same file with an explicit top-up minimum (SC-23 needs a one-cent top-up).
pub fn write_gateways_with_top_up_min(paths: &Paths, sim: &Sim, min_cents: i64) {
    let pay = sim.base_url().join("pay").expect("a valid payments url");
    write_gateways_with(paths, sim, pay.as_str(), min_cents);
}

/// The same file with the payment gateway at another loopback address (SC-61 points it at a
/// dead port and then back at the sim).
pub fn write_gateways_with_payment_base(paths: &Paths, sim: &Sim, payment_base: &str) {
    write_gateways_with(paths, sim, payment_base, 500);
}

fn write_gateways_with(paths: &Paths, sim: &Sim, payment_base: &str, min_cents: i64) {
    let models = sim.base_url().join("models/v1").expect("a valid models url");
    let text = serde_json::json!({
        "model_gateway": { "base_url": models.as_str(), "contract": "v1" },
        "payment_gateway": {
            "base_url": payment_base,
            "api_version": "2026-11-18.endive",
            "success_url": "https://pay.buddy.app/done",
            "cancel_url": "https://pay.buddy.app/cancelled",
            "currency": "USD",
            "top_up_min_cents": min_cents,
            "top_up_max_cents": 50_000
        }
    });
    std::fs::write(paths.settings_file(), serde_json::to_vec_pretty(&text).expect("the settings are JSON")).expect("write gateways.json");
}

/// Writes a `gateways.json` whose model gateway is `base_url` (a scripted stub, for the
/// client-shape scenarios).
pub fn write_model_gateway(paths: &Paths, base_url: &str) {
    let text = serde_json::json!({ "model_gateway": { "base_url": base_url, "contract": "v1" } });
    std::fs::write(paths.settings_file(), serde_json::to_vec_pretty(&text).expect("the settings are JSON")).expect("write gateways.json");
}

/// The app's state in `paths`, with the local runtime at `local_url` and the test's clock.
pub fn app_state(paths: Paths, session: Option<AccountSession>, local_url: &str, clock: Arc<FakeClock>) -> AppState {
    testing::state_with(paths, session, testing::ai_at(local_url), clock).expect("build the app state")
}

/// A dead loopback address, for a state that must never read the local runtime.
pub const DEAD_LOCAL: &str = "http://127.0.0.1:9";

/// The app's events, collected in order for assertions.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<ModelEvent>>>);

impl Events {
    pub fn send(&self, event: ModelEvent) {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner()).push(event);
    }

    pub fn all(&self) -> Vec<ModelEvent> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    pub fn deltas(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::Delta { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    pub fn failed(&self) -> Vec<(testing::FailureCode, Option<i64>)> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::Failed { code, required_micro_usd } => Some((code, required_micro_usd)),
                _ => None,
            })
            .collect()
    }

    pub fn finished(&self) -> bool {
        self.all().iter().any(|event| matches!(event, ModelEvent::Finished { .. }))
    }

    pub fn started(&self) -> bool {
        self.all().iter().any(|event| matches!(event, ModelEvent::Started { .. }))
    }

    pub fn tool_uses(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::ToolUsed { name } => Some(name),
                _ => None,
            })
            .collect()
    }
}

/// One request round of a turn, as a scenario builds it.
pub fn turn(request_id: &str, route: Route, model: &str, prompt: &str, tools: bool) -> ChatTurn {
    ChatTurn {
        request_id: request_id.to_owned(),
        route,
        model: model.to_owned(),
        messages: vec![ChatMessage { role: "user".to_owned(), content: prompt.to_owned(), tool_calls: Vec::new(), tool_call_id: None }],
        tools,
    }
}

/// Runs one turn to its end. A turn that never ends fails the test instead of hanging it.
pub async fn drive(state: &AppState, turn: ChatTurn, events: &Events, cancel: Arc<Notify>) {
    let send = |event| events.send(event);
    tokio::time::timeout(Duration::from_secs(20), testing::run_turn(state, turn, &send, cancel)).await.expect("the turn finishes in time");
}

/// Runs one turn on a task, for the scenarios that hold it open or kill it mid-answer.
pub fn spawn_turn(state: Arc<AppState>, turn: ChatTurn, events: Events, cancel: Arc<Notify>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let send = |event| events.send(event);
        let _ = testing::run_turn(&state, turn, &send, cancel).await;
    })
}

/// Waits until `condition` holds, failing the test after a few seconds instead of hanging.
pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "the condition was not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The purchase attempts the app persisted, oldest first (the file's own order).
pub fn persisted_attempts(paths: &Paths) -> Vec<serde_json::Value> {
    match std::fs::read(paths.purchases()) {
        Ok(bytes) => {
            serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|file| file["attempts"].as_array().cloned()).unwrap_or_default()
        }
        Err(_) => Vec::new(),
    }
}

/// Rewrites one persisted attempt's state, as a crash between the request and its answer
/// would leave it. The idempotency key and the attempt id are untouched.
pub fn rewrite_attempt_state(paths: &Paths, id: &str, state: serde_json::Value) {
    let bytes = std::fs::read(paths.purchases()).expect("the purchase record exists");
    let mut file: serde_json::Value = serde_json::from_slice(&bytes).expect("the purchase record is JSON");
    let attempts = file["attempts"].as_array_mut().expect("the record holds attempts");
    let attempt = attempts.iter_mut().find(|attempt| attempt["id"] == id).expect("the attempt is persisted");
    attempt["state"] = state;
    std::fs::write(paths.purchases(), serde_json::to_vec_pretty(&file).expect("the record is JSON")).expect("write the purchase record");
}

/// The usage records the app wrote, newest first.
pub fn records(state: &AppState) -> Vec<testing::UsageRecord> {
    state.usage.as_ref().expect("a usage store").recent(50, None, None).expect("read the usage records")
}

/// One purchase attempt as the interface receives it, including its state tag.
pub async fn start_purchase(state: &AppState, opener: &dyn Opener, purchase: Purchase) -> serde_json::Value {
    serde_json::to_value(testing::start_purchase(state, opener, purchase).await.expect("the purchase starts")).expect("an attempt view")
}

/// The attempt id of a view, as the interface receives it.
pub fn attempt_id(view: &serde_json::Value) -> String {
    view["id"].as_str().expect("the attempt id").to_owned()
}

/// The checkout session id of a view that has one.
pub fn session_id(view: &serde_json::Value) -> String {
    view["session_id"].as_str().expect("the checkout session id").to_owned()
}

/// Starts a purchase, lets the person pay on the hosted page, and reads the confirmation.
pub async fn buy(state: &AppState, sim: &Sim, opener: &dyn Opener, purchase: Purchase) -> (String, String) {
    let started = start_purchase(state, opener, purchase).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    sim.control().pay(&session).await.expect("the person pays");
    let confirmed = testing::advance_purchase(state, opener, &attempt, false).await.expect("the paid attempt is read");
    assert_eq!(serde_json::to_value(&confirmed).expect("a view")["state"], "confirmed", "the payment confirmed the attempt");
    (attempt, session)
}

/// Tops the account up and lets the balance reach the app's entitlement view.
pub async fn top_up(state: &AppState, sim: &Sim, opener: &dyn Opener, cents: i64) -> (String, String) {
    let bought = buy(state, sim, opener, Purchase::TopUp { amount_cents: cents }).await;
    state.account.refresh_entitlements(state).await;
    bought
}

/// Buys a pass and reports its server-side end from the entitlement view.
pub async fn buy_pass(state: &AppState, sim: &Sim, opener: &dyn Opener, plan_key: &str) -> i64 {
    buy(state, sim, opener, Purchase::TimePass { plan: plan_key.to_owned() }).await;
    state.account.refresh_entitlements(state).await;
    expires_at(state)
}

/// The active pass's server-side end, from the last fetched entitlements.
pub fn expires_at(state: &AppState) -> i64 {
    match state.account.entitlements().time_pass {
        testing::TimePassState::Active { expires_at } => expires_at,
        other => panic!("the pass is not active: {other:?}"),
    }
}

/// Every invariant the sim checks; a scenario asserts this is empty at the end.
pub fn assert_clean(sim: &Sim) {
    let violations = sim.check_invariants();
    assert!(violations.is_empty(), "the sim reports invariant violations: {violations:?}");
}

// --- The sim's own arithmetic, for asserting what it charged -------------------------------

/// One component's cost in integer micro-dollars: `ceil(tokens * rate / 1e6)`.
pub fn token_micro(tokens: u64, rate_micro_per_mtok: i64) -> i64 {
    if tokens == 0 || rate_micro_per_mtok <= 0 {
        return 0;
    }
    i64::try_from((i128::from(tokens) * i128::from(rate_micro_per_mtok) + 999_999) / 1_000_000).unwrap_or(i64::MAX)
}

/// The design's per-request price: `ceil(cost / (1 - margin))`.
pub fn price_micro(cost_micro: i64, margin_bp: u16) -> i64 {
    if cost_micro <= 0 {
        return 0;
    }
    let denominator = 10_000i128 - i128::from(margin_bp.min(9_999));
    i64::try_from((i128::from(cost_micro) * 10_000 + denominator - 1) / denominator).unwrap_or(i64::MAX)
}

/// The request body's length as the app's gateway driver sends it for a one-message turn
/// without tools. The sim's reservation estimate reads this length.
pub fn plain_body_len(model: &str, prompt: &str) -> usize {
    let body = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": APP_MAX_TOKENS,
        "stream": true,
    });
    serde_json::to_string(&body).expect("the body is JSON").len()
}

/// The maximum upstream cost the sim estimates for a plain turn (3 bytes per token, the
/// model's cap).
pub fn estimate_micro(model: &SimModel, prompt: &str) -> i64 {
    let tokens = (plain_body_len(&model.public_id, prompt) as u64).div_ceil(3);
    let cap = u64::from(APP_MAX_TOKENS).min(model.max_output_tokens);
    token_micro(tokens, model.prompt_rate_micro_per_mtok).saturating_add(token_micro(cap, model.completion_rate_micro_per_mtok))
}

/// The upstream cost of the answer the sim actually generates for a plain turn: 4 completion
/// tokens, and a prompt counted at 4 bytes per token.
pub fn actual_cost_micro(model: &SimModel, prompt: &str) -> i64 {
    let tokens = (plain_body_len(&model.public_id, prompt) as u64).div_ceil(4);
    token_micro(tokens, model.prompt_rate_micro_per_mtok).saturating_add(token_micro(4, model.completion_rate_micro_per_mtok))
}

/// Adds calendar months in UTC, clamped to the target month's last day, as the sim's pass
/// arithmetic does (OQ-3).
pub fn add_months(unix: i64, months: u32) -> i64 {
    let days = unix.div_euclid(86_400);
    let seconds = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let total = year * 12 + (month - 1) + i64::from(months);
    let new_year = total.div_euclid(12);
    let new_month = total.rem_euclid(12) + 1;
    let new_day = day.min(days_in_month(new_year, new_month));
    days_from_civil(new_year, new_month, new_day) * 86_400 + seconds
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 30,
    }
}

/// A local runtime stub answering one chat with the two-line NDJSON the local route reads.
pub fn local_chat_reply() -> Reply {
    Reply::stream(
        "application/x-ndjson",
        &["{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n\
           {\"message\":{\"role\":\"assistant\",\"content\":\"!\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":3}\n"],
    )
}

/// A local runtime stub that lists one installed model.
pub fn local_tags_reply() -> Reply {
    Reply::json(200, LOCAL_TAGS)
}

/// An answer that parses as both a time-pass read and a credit read, for a scripted gateway
/// that answers the app's post-answer entitlement refresh.
pub fn refresh_reply() -> Reply {
    Reply::json(200, r#"{"data":{"active":false,"server_time":1700000000,"total_credits":20.0,"total_usage":0.0}}"#)
}

/// Starts a stub local runtime with the replies in order.
pub async fn local_runtime(replies: Vec<Reply>) -> Stub {
    Stub::start(replies).await
}
