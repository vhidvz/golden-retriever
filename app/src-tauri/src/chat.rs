//! One chat turn, outside the Tauri glue: the tool loop, every route, and the usage record
//! each request round leaves behind.
//!
//! D-017: one usage record per request round, begun before the request is sent and closed
//! with how the round ended. `RecordingDriver` wraps the route's round driver, so the loop
//! itself stays free of accounting. A store that cannot be opened, or that refuses a write,
//! is a warning and nothing more: his chat never waits on accounting, and the local route
//! never consults an account, a gateway or a balance.

use crate::AppState;
use crate::identity::RefreshOutcome;
use crate::log::warning;
use crate::settings::Setup;
use buddy_ai::{
    AccessInputs, Availability, Blocker, FailureCode, GatewayDriver, GatewayState, Limits, LocalDriver, LocalState, ModelEvent, RoundDriver,
    RoundError, RoundOutcome, RoundRequest, Route, ToolRegistry, availability,
};
use buddy_usage::{NewRecord, Observed, RequestState, UsageRoute};
use gateway_models::{ChatMessage, ErrorKind, ModelGateway};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// The most tokens one request round may answer.
const MAX_TOKENS: u32 = 1024;

/// One request round of a chat turn.
pub struct ChatTurn {
    pub request_id: String,
    pub route: Route,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// Whether this model may be offered the read-only tools (D-018). A model without them
    /// chats with an empty registry.
    pub tools: bool,
}

/// Runs one turn through the tool loop and records each request round. The interface hears
/// one `Started` per turn, the round's own events, and one `Finished` or `Failed` at the
/// end. A stop drops the whole turn, so no further round is sent and the in-flight round's
/// row closes as `Stopped`.
pub async fn run_turn(state: &AppState, turn: ChatTurn, send: &(dyn Fn(ModelEvent) + Send + Sync), cancel: Arc<Notify>) {
    let connections = state.connections();
    let mut gateway = connections.model_gateway.clone();
    if turn.route != Route::Local {
        if gateway.is_none() {
            send(ModelEvent::Failed { code: FailureCode::GatewayNotConfigured, required_micro_usd: None });
            return;
        }
        // SC-62: the last refresh could not reach the identity service, possibly before a
        // stored session could even be resumed. Pressing Send is the "retry later": ask the
        // service again before saying the route is blocked.
        if state.identity.sign_in_unreachable() {
            match state.identity.refresh_after(state, None).await {
                RefreshOutcome::Refreshed => gateway = state.connections().model_gateway.clone(),
                RefreshOutcome::Unreachable => {
                    send(ModelEvent::Failed { code: FailureCode::SignInUnreachable, required_micro_usd: None });
                    return;
                }
                RefreshOutcome::SignedOut => {
                    send(ModelEvent::Failed { code: FailureCode::NotSignedIn, required_micro_usd: None });
                    return;
                }
                RefreshOutcome::NotConfigured => {
                    send(ModelEvent::Failed { code: FailureCode::IdentityNotConfigured, required_micro_usd: None });
                    return;
                }
                RefreshOutcome::Invalid => {
                    send(ModelEvent::Failed { code: FailureCode::IdentityInvalid, required_micro_usd: None });
                    return;
                }
                // A developer session is never behind this flag; never invent a refresh.
                RefreshOutcome::Developer => {
                    send(ModelEvent::Failed { code: FailureCode::Unauthorized, required_micro_usd: None });
                    return;
                }
            }
        }
        // A remembered "unreachable" is stale by the time someone presses Send: try again.
        let entitlements = state.account.entitlements();
        let inputs = AccessInputs {
            local: LocalState::NotRunning,
            gateway: GatewayState::Configured,
            sign_in: state.sign_in_state(),
            entitlements: &entitlements,
            monotonic_now: state.mono(),
        };
        if let Availability::Blocked(blocker) = availability(turn.route, &inputs) {
            send(ModelEvent::Failed { code: blocked_code(blocker), required_micro_usd: None });
            return;
        }
    }
    // One start per turn, whichever route carries it; the round drivers never send one.
    send(ModelEvent::Started { route: turn.route, model: turn.model.clone() });

    let registry = if turn.tools { crate::tools::registry(state) } else { ToolRegistry::default() };
    let local_runtime = state.ai.local();
    let inner: Box<dyn RoundDriver + '_> = if turn.route == Route::Local {
        Box::new(LocalDriver::new(&local_runtime, turn.model.clone()))
    } else {
        match gateway {
            Some(gateway) => Box::new(RemoteDriver::new(state, gateway, turn.model.clone(), MAX_TOKENS)),
            // The check above already refused this; kept so a changed order cannot panic.
            None => {
                send(ModelEvent::Failed { code: FailureCode::GatewayNotConfigured, required_micro_usd: None });
                return;
            }
        }
    };

    let recorder = Arc::new(Recorder::new(state, &turn));
    let mut driver = RecordingDriver { inner, recorder: Arc::clone(&recorder) };
    let limits = Limits::default();
    let mut work = Box::pin(buddy_ai::run_turn(&mut driver, &registry, &limits, turn.messages, send));

    let mut answered = false;
    let result = tokio::select! {
        biased;
        () = cancel.notified() => None,
        result = &mut work => Some(result),
    };
    match result {
        None => {
            // The stop drops the turn before its round can return, so ask the driver what
            // the in-flight round identified: a request that named its generation stays
            // pending for the cost check instead of being called free.
            drop(work);
            let (generation_id, served_model) = driver.last_identification();
            recorder.observe(Observed { accepted: recorder.remote() && driver.last_accepted(), generation_id, served_model, ..Observed::default() });
            recorder.finish(RequestState::Stopped, None);
            send(ModelEvent::Failed { code: FailureCode::Cancelled, required_micro_usd: None });
        }
        Some(Ok(outcome)) => {
            answered = true;
            send(ModelEvent::Finished { reason: outcome.finish_reason.unwrap_or_else(|| "stop".into()) });
        }
        Some(Err(error)) => {
            warning!("model turn failed: {error}");
            let mut code = error.failure_code();
            // SC-51/52/62: a 401 outlived the driver's one refresh. Say why the session could
            // not be renewed: it ended (a refusal), the identity service could not be
            // reached, or the sign-in settings cannot renew it at all.
            if code == FailureCode::Unauthorized {
                if !state.signed_in() {
                    code = FailureCode::NotSignedIn;
                } else if state.identity.sign_in_unreachable() {
                    code = FailureCode::SignInUnreachable;
                } else {
                    match state.connections().identity {
                        Setup::NotConfigured => code = FailureCode::IdentityNotConfigured,
                        Setup::Invalid { .. } => code = FailureCode::IdentityInvalid,
                        Setup::Configured => {}
                    }
                }
            }
            // SC-66: a 404 says the model is gone. Refresh the remote list once for the whole
            // turn, before the interface hears the failure, so the page's re-read of the
            // overview already shows the model removed; a turn with several rounds still
            // refreshes once. The refresh is remote-only and bounded: it never reads the local
            // runtime and cannot hold the failure for long.
            if code == FailureCode::ModelGone {
                crate::models::refresh_remote_after_model_gone(state).await;
            }
            // SC-22: a credit refusal carries the reservation it needed, so the interface can
            // say how much the model needs rather than only that it is short.
            send(ModelEvent::Failed { code, required_micro_usd: error.required_micro_usd() });
        }
    }
    // The balance changed on the server; show the new one. This runs after the last record
    // is closed and the select has ended, so a Stop arriving now can neither rewrite a
    // finished answer nor send `Cancelled` after `Finished`.
    if answered && turn.route == Route::Metered {
        state.account.refresh_entitlements(state).await;
    }
}

/// The remote route's round driver: the model gateway with the session's access token.
///
/// SC-51: a request refused with 401 before any stream is retried once after a refresh. The
/// refused request was refused before processing, so the gateway never meters it, and the
/// retry is the same logical round: the usage recorder sees one row, not two.
struct RemoteDriver<'a> {
    state: &'a AppState,
    /// One gateway driver kept across the turn's rounds, so a stopped round still leaves its
    /// identification and acceptance behind (D-017). A refresh replaces its gateway.
    inner: GatewayDriver,
}

impl<'a> RemoteDriver<'a> {
    fn new(state: &'a AppState, gateway: Arc<ModelGateway>, model: String, max_tokens: u32) -> RemoteDriver<'a> {
        RemoteDriver { state, inner: GatewayDriver::new(gateway, model, max_tokens) }
    }
}

impl RoundDriver for RemoteDriver<'_> {
    fn round<'a>(
        &'a mut self,
        req: RoundRequest<'a>,
        round: u32,
        on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
        Box::pin(async move {
            let messages = req.messages;
            let tools = req.tools;
            let choice = req.choice;
            let mut refreshed = false;
            loop {
                // The token the request presents; a refresh that loses the race to another
                // request must not rotate it again (RFC 9700, section 4.14).
                let presented = self.state.session();
                let attempt = self.inner.round(RoundRequest { messages, tools, choice: choice.clone() }, round, on_event).await;
                match attempt {
                    // A 401 is a refusal before the stream started: no answer was metered.
                    Err(RoundError::Gateway(error)) if error.kind == ErrorKind::Unauthorized && !refreshed && !self.inner.last_accepted() => {
                        refreshed = true;
                        match self.state.identity.refresh_after(self.state, presented.as_ref().map(|session| &session.token)).await {
                            RefreshOutcome::Refreshed => {
                                // The refreshed settings rebuilt the client with the new token.
                                if let Some(gateway) = self.state.connections().model_gateway.clone() {
                                    self.inner.gateway = gateway;
                                }
                            }
                            // Every other outcome leaves the session as it was; the caller
                            // maps the refusal from the identity state and the failure code.
                            _ => return Err(RoundError::Gateway(error)),
                        }
                    }
                    other => return other,
                }
            }
        })
    }

    fn last_identification(&self) -> (Option<String>, Option<String>) {
        self.inner.last_identification()
    }

    fn last_accepted(&self) -> bool {
        self.inner.last_accepted()
    }
}

/// Wraps one route's round driver and records the round as it runs: a row is begun before
/// the request goes out, updated as events arrive, and closed with how the round ended.
struct RecordingDriver<'a> {
    inner: Box<dyn RoundDriver + 'a>,
    recorder: Arc<Recorder<'a>>,
}

impl RecordingDriver<'_> {
    /// Refuses a metered round that would cross the person's local ceiling (D-068) before its
    /// usage row is begun or any request is sent. Checked for every round, so a tool turn's
    /// larger later prompts cannot overshoot a ceiling that allowed the first round.
    fn ceiling_refusal(&self, req: &RoundRequest<'_>) -> Option<RoundError> {
        let recorder = &self.recorder;
        if recorder.route != UsageRoute::Metered {
            return None;
        }
        let mut chars = 0usize;
        for message in req.messages {
            chars = chars.saturating_add(message.content.chars().count());
            chars = chars.saturating_add(message.images.len().saturating_mul(2048));
            for call in &message.tool_calls {
                chars = chars.saturating_add(call.function.name.chars().count());
                chars = chars.saturating_add(call.function.arguments.chars().count());
                chars = chars.saturating_add(16);
            }
        }
        if !req.tools.is_empty() {
            chars = chars.saturating_add(3_000);
        }
        crate::spending::enforce_metered_chars(recorder.state, &recorder.requested_model, chars).err().map(|_| RoundError::Ceiling)
    }
}

impl RoundDriver for RecordingDriver<'_> {
    fn round<'a>(
        &'a mut self,
        req: RoundRequest<'a>,
        round: u32,
        on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
        let refusal = self.ceiling_refusal(&req);
        Box::pin(async move {
            if let Some(error) = refusal {
                return Err(error);
            }
            let recorder = Arc::clone(&self.recorder);
            recorder.begin(round);
            let forward = |event: ModelEvent| {
                recorder.observe_event(&event);
                on_event(event);
            };
            match self.inner.round(req, round, &forward).await {
                Ok(outcome) => {
                    // A finished round proves the gateway accepted the request; its outcome
                    // carries the effective generation id and the model that answered.
                    let (identified_generation, identified_model) = self.inner.last_identification();
                    recorder.observe(Observed {
                        accepted: recorder.remote() && self.inner.last_accepted(),
                        generation_id: outcome.generation_id.clone().or(identified_generation),
                        served_model: outcome.served_model.clone().or(identified_model),
                        ..Observed::default()
                    });
                    recorder.finish(RequestState::Completed, outcome.finish_reason.as_deref());
                    Ok(outcome)
                }
                Err(error) => {
                    // A failed, cut or stopped round may still have identified itself and been
                    // accepted (a 2xx): the generation id lets the store keep it pending for
                    // the cost check, and acceptance keeps an unpriced 2xx from being called
                    // free (D-017, SRV-8, SC-25/SC-26).
                    let (identified_generation, identified_model) = self.inner.last_identification();
                    recorder.observe(Observed {
                        accepted: recorder.remote() && self.inner.last_accepted(),
                        generation_id: identified_generation,
                        served_model: identified_model,
                        ..Observed::default()
                    });
                    // T1.4's mapping: a cut or timed-out answer is interrupted, anything else
                    // failed.
                    let end = match error.failure_code() {
                        FailureCode::Interrupted | FailureCode::Timeout => RequestState::Interrupted,
                        _ => RequestState::Failed,
                    };
                    recorder.finish(end, None);
                    Err(error)
                }
            }
        })
    }

    /// The wrapper adds no identification of its own; the route's driver owns it.
    fn last_identification(&self) -> (Option<String>, Option<String>) {
        self.inner.last_identification()
    }

    /// The route's driver decides whether the round was accepted (a 2xx); the wrapper only
    /// forwards it.
    fn last_accepted(&self) -> bool {
        self.inner.last_accepted()
    }
}

/// The usage row of the round in flight. A store that is absent or fails costs a warning,
/// never the chat; no prompt and no answer text is ever given to it (NFR-PRIV-1).
struct Recorder<'a> {
    state: &'a AppState,
    request_id: String,
    route: UsageRoute,
    requested_model: String,
    open: Mutex<Option<String>>,
}

impl<'a> Recorder<'a> {
    fn new(state: &'a AppState, turn: &ChatTurn) -> Recorder<'a> {
        Recorder {
            state,
            request_id: turn.request_id.clone(),
            route: usage_route(turn.route),
            requested_model: turn.model.clone(),
            open: Mutex::new(None),
        }
    }

    /// A local answer is never accepted by a gateway and never settles a cost.
    fn remote(&self) -> bool {
        self.route != UsageRoute::Local
    }

    fn open(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.open.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Writes the round's record before the request is sent. An absent store, or one that
    /// refuses the record, costs a warning and nothing more.
    fn begin(&self, round: u32) {
        let Some(usage) = self.state.usage.as_ref() else {
            warning!("usage store unavailable; this answer will not be recorded");
            return;
        };
        let record = NewRecord {
            request_id: self.request_id.clone(),
            round,
            route: self.route,
            requested_model: self.requested_model.clone(),
            started_at: self.state.now_unix(),
        };
        match usage.begin(record) {
            Ok(id) => *self.open() = Some(id),
            Err(e) => warning!("could not begin a usage record: {e}"),
        }
    }

    /// What the round's events make known. A delta or a usage frame proves the model
    /// answered, which is the acceptance a remote record keeps; the text itself never
    /// reaches the store.
    fn observe_event(&self, event: &ModelEvent) {
        match event {
            ModelEvent::Delta { .. } => self.observe(Observed { accepted: self.remote(), ..Observed::default() }),
            ModelEvent::Usage { prompt_tokens, completion_tokens, cost_micro_usd, .. } => self.observe(Observed {
                accepted: self.remote(),
                prompt_tokens: Some(*prompt_tokens),
                completion_tokens: Some(*completion_tokens),
                // A negative figure is a sentinel, not a charge: keep it unknown, as the
                // reconciler refuses a negative server cost.
                reported_cost_micro: cost_micro_usd.filter(|cost| *cost >= 0),
                ..Observed::default()
            }),
            _ => {}
        }
    }

    /// Merges one observation into the round's record; a failure is a warning only.
    fn observe(&self, observed: Observed) {
        let Some(usage) = self.state.usage.as_ref() else { return };
        let open = self.open();
        let Some(id) = open.as_deref() else { return };
        if let Err(e) = usage.observe(id, &observed) {
            warning!("could not record a usage observation: {e}");
        }
    }

    /// Closes the round's record; a second close changes nothing, and a failure is a warning
    /// only. A stop calls this for the row in flight.
    fn finish(&self, state: RequestState, finish_reason: Option<&str>) {
        let Some(usage) = self.state.usage.as_ref() else { return };
        let Some(id) = self.open().take() else { return };
        if let Err(e) = usage.close(&id, state, finish_reason, self.state.now_unix()) {
            warning!("could not close a usage record: {e}");
        }
    }
}

fn usage_route(route: Route) -> UsageRoute {
    match route {
        Route::Local => UsageRoute::Local,
        Route::TimePass => UsageRoute::TimePass,
        Route::Metered => UsageRoute::Metered,
    }
}

fn blocked_code(blocker: Blocker) -> FailureCode {
    match blocker {
        Blocker::LocalRuntimeNotRunning => FailureCode::LocalRuntimeNotRunning,
        Blocker::GatewayNotConfigured | Blocker::GatewayInvalid => FailureCode::GatewayNotConfigured,
        Blocker::GatewayUnreachable => FailureCode::GatewayUnreachable,
        Blocker::NotSignedIn => FailureCode::NotSignedIn,
        Blocker::SignInUnreachable => FailureCode::SignInUnreachable,
        Blocker::TimePassRequired => FailureCode::TimePassRequired,
        Blocker::AllowanceExhausted => FailureCode::AllowanceExhausted,
        Blocker::CreditsRequired => FailureCode::CreditsRequired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use buddy_account::{AccountSession, SecretToken};
    use buddy_ai::FailureCode;
    use buddy_core::Store;
    use buddy_usage::{NewRecord, RequestState, Settlement, UsageRecord, UsageRoute};
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A loopback address nothing listens on, for routes a test does not use.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-chat-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            // The settings file is explicit, so no test can ever read BUDDY_GATEWAYS_FILE.
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session() -> AccountSession {
        AccountSession { account_id: "acct-test".into(), token: SecretToken::new("test-token").unwrap() }
    }

    /// Points the app's model gateway at a loopback stub through its settings file.
    fn gateway_settings(paths: &Paths, base_url: &str) {
        let text = format!(r#"{{ "model_gateway": {{ "base_url": "{base_url}", "contract": "v1" }} }}"#);
        std::fs::write(paths.settings_file(), text).unwrap();
    }

    fn turn(request_id: &str, route: Route, model: &str) -> ChatTurn {
        ChatTurn {
            request_id: request_id.into(),
            route,
            model: model.into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }],
            tools: false,
        }
    }

    /// The events `run_turn` sends to the interface, collected for assertions.
    #[derive(Clone, Default)]
    struct Events(Arc<Mutex<Vec<ModelEvent>>>);

    impl Events {
        fn send(&self, event: ModelEvent) {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).push(event);
        }

        fn all(&self) -> Vec<ModelEvent> {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }

        fn deltas(&self) -> Vec<String> {
            self.all()
                .into_iter()
                .filter_map(|event| match event {
                    ModelEvent::Delta { text } => Some(text),
                    _ => None,
                })
                .collect()
        }

        fn delta_count(&self) -> usize {
            self.deltas().len()
        }

        fn finished(&self) -> bool {
            self.all().iter().any(|event| matches!(event, ModelEvent::Finished { .. }))
        }

        fn failed_codes(&self) -> Vec<FailureCode> {
            self.all()
                .into_iter()
                .filter_map(|event| match event {
                    ModelEvent::Failed { code, .. } => Some(code),
                    _ => None,
                })
                .collect()
        }
    }

    /// Runs one turn to its end, failing the test instead of hanging if it never ends.
    async fn drive(state: &AppState, turn: ChatTurn, events: &Events, cancel: Arc<Notify>) {
        let send = |event: ModelEvent| events.send(event);
        tokio::time::timeout(Duration::from_secs(10), run_turn(state, turn, &send, cancel)).await.expect("the turn should have finished");
    }

    fn records(state: &AppState) -> Vec<UsageRecord> {
        state.usage.as_ref().expect("a usage store").recent(10, None, None).unwrap()
    }

    /// A loopback local runtime answering `/api/version` and `/api/tags`. It records every
    /// path it is asked for, so a test can prove a path never reads the local runtime.
    async fn local_runtime(asked: Arc<Mutex<Vec<String>>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let mut request = [0u8; 4096];
                let n = socket.read(&mut request).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&request[..n]).into_owned();
                let path = text.lines().next().and_then(|line| line.split_whitespace().nth(1)).unwrap_or_default().to_owned();
                asked.lock().unwrap_or_else(|p| p.into_inner()).push(path.clone());
                let body = if path.ends_with("/api/version") { r#"{"version":"0.5.0"}"# } else { r#"{"models":[{"name":"gemma4:e4b"}]}"# };
                let reply =
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        base
    }

    /// A loopback gateway that accepts a request and never answers it; the connection stays
    /// open until the test ends. It notifies `cancel` once the request has been sent.
    async fn silent_gateway(cancel: Arc<Notify>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                cancel.notify_one();
                // Hold the connection without answering: only the stop can end the turn.
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        base
    }

    #[tokio::test]
    async fn a_completed_remote_answer_is_recorded_with_the_served_model() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let chunks = [
            "data: {\"id\":\"gen-from-body\",\"model\":\"served-model\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18,\"cost\":0.00035}}\n\n",
            "data: [DONE]\n\n",
        ];
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-1", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1, "one record per request round");
        let record = &records[0];
        assert_eq!(record.request_id, "req-1");
        assert_eq!(record.round, 0);
        assert_eq!(record.route, UsageRoute::Metered);
        assert_eq!(record.requested_model, "asked-model");
        assert_eq!(record.served_model.as_deref(), Some("served-model"), "the model that answered");
        assert_eq!(record.generation_id.as_deref(), Some("gen-from-body"));
        assert!(record.accepted);
        assert_eq!(record.prompt_tokens, Some(11));
        assert_eq!(record.completion_tokens, Some(7));
        assert_eq!(record.reported_cost_micro, Some(350), "0.00035 USD, converted once to micro-dollars");
        assert_eq!(record.request_state, RequestState::Completed);
        assert_eq!(record.settlement, Settlement::Reported);
        assert_eq!(record.finish_reason.as_deref(), Some("stop"));

        assert_eq!(events.deltas(), ["Hello", " world"]);
        assert!(
            events.all().contains(&ModelEvent::Usage { prompt_tokens: 11, completion_tokens: 7, cost_micro_usd: Some(350), round: 0 }),
            "the interface still sees the reported usage"
        );
        assert_eq!(events.all().last(), Some(&ModelEvent::Finished { reason: "stop".into() }));
        let started = events.all().iter().filter(|event| matches!(event, ModelEvent::Started { .. })).count();
        assert_eq!(started, 1, "the interface sees one Started per turn");
    }

    #[tokio::test]
    async fn a_turn_records_one_usage_row_per_round() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // Round 0: text, one whole tool call, its finish and accounting frames.
        let first = [
            "data: {\"id\":\"gen-1\",\"choices\":[{\"delta\":{\"content\":\"Let me check.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc123\",\"type\":\"function\",\
             \"function\":{\"name\":\"buddy_state\",\"arguments\":\"{}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8,\"cost\":0.00012}}\n\n",
            "data: [DONE]\n\n",
        ];
        // Round 1: the answer after the tool result.
        let second = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"He is fine.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4,\"total_tokens\":13,\"cost\":0.0002}}\n\n",
            "data: [DONE]\n\n",
        ];
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &first), Reply::stream("text/event-stream", &second)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();
        let mut tool_turn = turn("req-tools", Route::Metered, "asked-model");
        tool_turn.tools = true;

        drive(&state, tool_turn, &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 2, "one row per request round, the tool round included");
        let tool_round = records.iter().find(|record| record.round == 0).expect("the tool round's row");
        let answer_round = records.iter().find(|record| record.round == 1).expect("the answer round's row");
        for record in [tool_round, answer_round] {
            assert_eq!(record.request_id, "req-tools");
            assert_eq!(record.requested_model, "asked-model");
            assert_eq!(record.request_state, RequestState::Completed);
            assert_eq!(record.settlement, Settlement::Reported, "both rounds reported their cost");
        }
        assert_eq!((tool_round.prompt_tokens, tool_round.completion_tokens), (Some(5), Some(3)));
        assert_eq!(tool_round.reported_cost_micro, Some(120));
        assert_eq!((answer_round.prompt_tokens, answer_round.completion_tokens), (Some(9), Some(4)));
        assert_eq!(answer_round.reported_cost_micro, Some(200));
        assert_eq!(
            stub.requests().iter().filter(|request| request.path.contains("chat/completions")).count(),
            2,
            "one chat request per round, no retry"
        );
        assert!(
            events.all().iter().any(|event| matches!(event, ModelEvent::ToolUsed { name } if name == "buddy_state")),
            "the interface learns the tool ran: {:?}",
            events.all()
        );
        assert!(events.finished());
    }

    #[tokio::test]
    async fn a_tool_turn_is_checked_again_every_round_against_the_spending_ceiling() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let first = [
            "data: {\"id\":\"gen-1\",\"choices\":[{\"delta\":{\"content\":\"Let me check.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc123\",\"type\":\"function\",\
             \"function\":{\"name\":\"buddy_state\",\"arguments\":\"{}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8,\"cost\":0.00012}}\n\n",
            "data: [DONE]\n\n",
        ];
        let second = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"He is fine.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4,\"total_tokens\":13,\"cost\":0.0002}}\n\n",
            "data: [DONE]\n\n",
        ];
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &first), Reply::stream("text/event-stream", &second)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        crate::models::seed_remote_models_for_test(&state, &[("asked-model", gateway_models::AccessClass::Metered, Some(1.5), Some(6.0))]);
        // The first round's estimate is 7790 micro-dollars; the second round carries the tool
        // output and crosses 7800.
        state
            .life
            .set_spending_ceiling(&crate::spending::SpendingCeiling { period: crate::spending::SpendingPeriod::Weekly, limit_micro: Some(7_800) })
            .unwrap();
        let events = Events::default();
        let mut tool_turn = turn("req-tools-ceiling", Route::Metered, "asked-model");
        tool_turn.tools = true;

        drive(&state, tool_turn, &events, Arc::new(Notify::new())).await;

        assert_eq!(stub.requests().iter().filter(|request| request.path.contains("chat/completions")).count(), 1, "only the first round is sent");
        let records = records(&state);
        assert_eq!(records.len(), 1, "the refused second round begins no usage row");
        assert_eq!(records[0].round, 0);
        assert_eq!(records[0].request_state, RequestState::Completed);
        assert_eq!(events.failed_codes(), [FailureCode::SpendingCeiling]);
        assert!(!events.finished(), "the turn ends with the ceiling refusal");
    }

    #[tokio::test]
    async fn a_stopped_answer_is_recorded_as_stopped_and_pending() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let chunks = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"one\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"two\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"three\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"four\"}}]}\n\n",
        ];
        let reply = Reply::stream("text/event-stream", &chunks).header("X-Generation-Id", "gen-stop").paused(Duration::from_millis(60));
        let stub = Stub::start(vec![reply]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();
        let cancel = Arc::new(Notify::new());
        let notify = Arc::clone(&cancel);
        let send = |event: ModelEvent| {
            let is_delta = matches!(event, ModelEvent::Delta { .. });
            events.send(event);
            if is_delta && events.delta_count() == 3 {
                notify.notify_one();
            }
        };
        tokio::time::timeout(Duration::from_secs(10), run_turn(&state, turn("req-2", Route::Metered, "asked-model"), &send, cancel))
            .await
            .expect("the turn should have finished");

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Stopped);
        assert_eq!(record.settlement, Settlement::Pending, "the identified generation id lets the cost be checked later");
        assert!(record.accepted);
        assert_eq!(record.generation_id.as_deref(), Some("gen-stop"), "the round's identification survives the stop");
        assert_eq!(record.reported_cost_micro, None);
        assert!(record.ended_at.is_some());
        let deltas = events.deltas();
        assert!(deltas.len() >= 3 && deltas[..3] == ["one", "two", "three"], "{deltas:?}");
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Cancelled, required_micro_usd: None }));
    }

    #[tokio::test]
    async fn a_cut_answer_is_recorded_as_interrupted_and_keeps_its_text() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let chunks = [
            "data: {\"id\":\"gen-cut\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" wor\"}}]}\n\n",
        ];
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks).truncated()]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-3", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Interrupted);
        assert_eq!(record.settlement, Settlement::Pending, "the identified generation id keeps the cost checkable");
        assert!(record.accepted, "the id proves the gateway answered");
        assert_eq!(record.generation_id.as_deref(), Some("gen-cut"));
        assert_eq!(events.deltas(), ["Hello", " wor"], "the caller keeps the partial answer");
        // Ruling R4: "keeps its text" is the caller's part; the usage record has no text.
        let stored = serde_json::to_string(record).unwrap();
        assert!(!stored.contains("Hello") && !stored.contains(" wor"), "no text in the usage record: {stored}");
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Interrupted, required_micro_usd: None }));
    }

    #[tokio::test]
    async fn a_cut_answer_without_a_generation_id_is_accepted_but_unpriced() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // A 2xx response that never names a generation and is cut before any content: the
        // request was accepted for processing, so the cost is unknown, not "not charged"
        // (SRV-8; only a refusal before processing is not applicable).
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &[]).truncated()]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-no-id", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Interrupted);
        assert!(record.accepted, "a 2xx answer was accepted even without a generation id");
        assert_eq!(record.generation_id, None);
        assert_eq!(record.settlement, Settlement::Unavailable, "unknown cost, never claimed free");
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Interrupted, required_micro_usd: None }));
    }

    #[tokio::test]
    async fn a_failed_round_that_identified_itself_keeps_its_generation_id() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // The gateway answered and named the generation, then the body was cut before any
        // content arrived: no delta, but the id is still known and must be recorded.
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &[]).header("X-Generation-Id", "gen-failed").truncated()]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-failed", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Interrupted);
        assert!(record.accepted, "the identified generation id proves the gateway accepted the request");
        assert_eq!(record.generation_id.as_deref(), Some("gen-failed"));
        assert_eq!(record.settlement, Settlement::Pending, "an identified round with no figure is checked later");
        assert_eq!(record.reported_cost_micro, None);
        assert!(record.ended_at.is_some());
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Interrupted, required_micro_usd: None }));
    }

    #[tokio::test]
    async fn a_refused_request_is_recorded_as_failed_and_not_charged() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let body =
            r#"{"error":{"code":402,"message":"Insufficient credits","metadata":{"reason":"insufficient_credits","required_micro_usd":12340001}}}"#;
        let stub = Stub::start(vec![Reply::json(402, body)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-4", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Failed);
        assert_eq!(record.settlement, Settlement::NotApplicable, "a request refused before processing costs nothing");
        assert!(!record.accepted, "the gateway never accepted the request");
        assert_eq!(record.generation_id, None);
        assert_eq!(record.prompt_tokens, None);
        assert_eq!(record.completion_tokens, None);
        assert_eq!(record.reported_cost_micro, None);
        assert!(events.deltas().is_empty());
        assert_eq!(events.failed_codes(), [FailureCode::CreditsRequired]);
        assert_eq!(
            events.all().last(),
            Some(&ModelEvent::Failed { code: FailureCode::CreditsRequired, required_micro_usd: Some(12_340_001) }),
            "SC-22: the refusal carries the reservation the balance did not cover"
        );
    }

    /// SC-66 (contract, model gateway §10): a route whose service is switched off answers
    /// 404. The turn fails as `ModelGone`, and the list is refreshed exactly once for the
    /// whole turn — not once per round and not once per event — before the interface hears
    /// the failure, so its re-read of the overview cannot show the stale list. The cache is
    /// seeded first, so the gone model really is there before the turn.
    #[tokio::test]
    async fn a_404_on_chat_means_the_model_is_gone_and_the_list_refreshes() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let not_found = r#"{"error":{"code":404,"message":"not_found"}}"#;
        let before = r#"{"data":[{"id":"vanished-model","name":"Vanishing","access":"metered"},{"id":"still-offered","name":"Still Offered","access":"metered"}]}"#;
        let after = r#"{"data":[{"id":"still-offered","name":"Still Offered","access":"metered"}]}"#;
        let stub = Stub::start(vec![Reply::json(200, before), Reply::json(404, not_found), Reply::json(200, after)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        // Seed the cache through the app's own refresh, so the model is in the list first.
        crate::models::refresh(&state).await;
        assert!(state.ai.cached_remote_models().iter().any(|model| model.id == "vanished-model"), "the seed list holds the model the chat will lose");
        let seeded = stub.requests().len();
        let events = Events::default();

        drive(&state, turn("req-gone", Route::Metered, "vanished-model"), &events, Arc::new(Notify::new())).await;

        assert_eq!(events.failed_codes(), [FailureCode::ModelGone]);
        assert_eq!(
            events.all().last(),
            Some(&ModelEvent::Failed { code: FailureCode::ModelGone, required_micro_usd: None }),
            "a gone model carries no credit amount"
        );
        let requests = stub.requests();
        let turn_requests = &requests[seeded..];
        let chats = turn_requests.iter().filter(|request| request.path.contains("chat/completions")).count();
        let lists = turn_requests.iter().filter(|request| request.path == "/models").count();
        assert_eq!(chats, 1, "one chat request: {turn_requests:?}");
        assert_eq!(lists, 1, "the model list is refreshed exactly once per failed turn: {turn_requests:?}");
        // The refresh is what the next overview reads: the gone model is not in the list.
        let listed = state.ai.cached_remote_models();
        assert!(listed.iter().any(|model| model.id == "still-offered"), "{listed:?}");
        assert!(!listed.iter().any(|model| model.id == "vanished-model"), "SC-66: the refreshed list no longer shows the gone model");
    }

    /// SC-66 on the failure path: the chat's refresh reads only the remote catalogue. A
    /// failing remote read keeps the previous remote list (it never clears it), the local
    /// list is neither read nor changed, and the person still gets the failure event.
    #[tokio::test]
    async fn a_failing_list_refresh_after_a_gone_model_keeps_the_previous_lists() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let listed = r#"{"data":[{"id":"vanished-model","name":"Vanishing","access":"metered"},{"id":"still-offered","name":"Still Offered","access":"metered"}]}"#;
        let not_found = r#"{"error":{"code":404,"message":"not_found"}}"#;
        let failing = r#"{"error":{"code":500,"message":"internal"}}"#;
        let stub = Stub::start(vec![Reply::json(200, listed), Reply::json(404, not_found), Reply::json(500, failing)]).await;
        gateway_settings(&paths, &stub.base);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let local = local_runtime(Arc::clone(&asked)).await;
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(&local), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        // Seed both lists through the app's own refresh.
        crate::models::refresh(&state).await;
        let local_reads = asked.lock().unwrap_or_else(|p| p.into_inner()).len();
        assert_eq!(local_reads, 2, "the seed read the runtime's version and tags");
        assert!(state.ai.cached_local_models().iter().any(|model| model.name == "gemma4:e4b"), "the seed local list is not empty");
        assert!(state.ai.cached_remote_models().iter().any(|model| model.id == "vanished-model"), "the seed remote list holds the model");
        let seeded = stub.requests().len();
        let events = Events::default();

        drive(&state, turn("req-gone-fails", Route::Metered, "vanished-model"), &events, Arc::new(Notify::new())).await;

        assert_eq!(events.failed_codes(), [FailureCode::ModelGone], "the failure reaches the interface even when the list refresh fails");
        let requests = stub.requests();
        let turn_requests = &requests[seeded..];
        let chats = turn_requests.iter().filter(|request| request.path.contains("chat/completions")).count();
        let lists = turn_requests.iter().filter(|request| request.path == "/models").count();
        assert_eq!(chats, 1, "one chat request: {turn_requests:?}");
        assert_eq!(lists, 1, "the refresh is attempted exactly once even when it fails: {turn_requests:?}");
        let reads_now = asked.lock().unwrap_or_else(|p| p.into_inner()).len();
        assert_eq!(reads_now, local_reads, "the chat's refresh never reads the local runtime");
        let local_models = state.ai.cached_local_models();
        assert!(local_models.iter().any(|model| model.name == "gemma4:e4b"), "the local list is untouched: {local_models:?}");
        let remote = state.ai.cached_remote_models();
        assert!(remote.iter().any(|model| model.id == "vanished-model"), "a failed remote read keeps the previous list: {remote:?}");
        assert!(remote.iter().any(|model| model.id == "still-offered"), "the whole previous list survives: {remote:?}");
        // A failed catalogue read marks the gateway unreachable, so the paid routes stop
        // offering the stale list instead of reading as reachable.
        let overview = serde_json::to_value(crate::models::overview(&state)).unwrap();
        assert_eq!(overview["gateway"]["state"], "unreachable");
        assert_eq!(overview["routes"]["metered"]["blocker"], "gateway_unreachable");
    }

    /// SC-66 timing: the chat's remote refresh is bounded, so a list read that never answers
    /// cannot hold the failure event. The previous list is kept.
    #[tokio::test]
    async fn a_gone_model_failure_arrives_even_when_the_list_refresh_hangs() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let listed = r#"{"data":[{"id":"vanished-model","name":"Vanishing","access":"metered"}]}"#;
        let not_found = r#"{"error":{"code":404,"message":"not_found"}}"#;
        // The body starts and then stalls far past the refresh's bound.
        let hanging = Reply::stream("application/json", &["{\"data\":[", "{\"id\":\"never\"}]}"]).paused(Duration::from_secs(30));
        let stub = Stub::start(vec![Reply::json(200, listed), Reply::json(404, not_found), hanging]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        crate::models::refresh(&state).await;
        let seeded = stub.requests().len();
        let events = Events::default();

        let started = std::time::Instant::now();
        drive(&state, turn("req-gone-hangs", Route::Metered, "vanished-model"), &events, Arc::new(Notify::new())).await;

        assert!(started.elapsed() < Duration::from_secs(1), "the failure is not held by a hanging list read: {:?}", started.elapsed());
        assert_eq!(events.failed_codes(), [FailureCode::ModelGone]);
        let requests = stub.requests();
        let turn_requests = &requests[seeded..];
        assert_eq!(
            turn_requests.iter().filter(|request| request.path == "/models").count(),
            1,
            "the refresh is attempted exactly once, even when it hangs: {turn_requests:?}"
        );
        let remote = state.ai.cached_remote_models();
        assert!(remote.iter().any(|model| model.id == "vanished-model"), "the previous list survives the timeout: {remote:?}");
        let overview = serde_json::to_value(crate::models::overview(&state)).unwrap();
        assert_eq!(overview["gateway"]["state"], "unreachable", "a timed-out list refresh marks the gateway unreachable");
        assert_eq!(overview["routes"]["time_pass"]["blocker"], "gateway_unreachable");
    }

    #[tokio::test]
    async fn a_pass_refusal_with_a_stray_amount_reaches_the_event_without_one() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // A pass refusal must never carry a credit amount, even if the body sends one.
        let body = r#"{"error":{"code":402,"message":"allowance used up","metadata":{"reason":"time_pass_allowance_exhausted","required_micro_usd":999999}}}"#;
        let stub = Stub::start(vec![Reply::json(402, body)]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-pass", Route::TimePass, "cloud-model"), &events, Arc::new(Notify::new())).await;

        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::AllowanceExhausted, required_micro_usd: None }));
        let records = records(&state);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].request_state, RequestState::Failed);
        assert_eq!(records[0].settlement, Settlement::NotApplicable, "a request refused before processing is never charged");
    }

    #[tokio::test]
    async fn a_stop_before_the_gateway_answers_still_closes_the_record() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let cancel = Arc::new(Notify::new());
        let base = silent_gateway(Arc::clone(&cancel)).await;
        gateway_settings(&paths, &base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-5", Route::Metered, "asked-model"), &events, cancel).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Stopped, "the stop is recorded even before an answer");
        assert!(!record.accepted);
        assert_eq!(record.settlement, Settlement::NotApplicable);
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Cancelled, required_micro_usd: None }));
    }

    #[tokio::test]
    async fn a_stop_after_the_answer_cannot_rewrite_a_completed_record() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let chunks = [
            "data: {\"id\":\"gen-late\",\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1,\"cost\":0.0001}}\n\n",
            "data: [DONE]\n\n",
        ];
        // The answer ends at once; the first entitlements lookup is held open, and that is
        // where the late stop lands.
        let held = Reply::stream("application/json", &["{\"data\":", "{\"active\":false}}"]).paused(Duration::from_millis(300));
        let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks), held]).await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();
        let cancel = Arc::new(Notify::new());
        let stop = Arc::clone(&cancel);
        let send = |event: ModelEvent| {
            // The person presses Stop once the answer is finished, while the balance refreshes.
            if matches!(event, ModelEvent::Finished { .. }) {
                stop.notify_one();
            }
            events.send(event);
        };
        tokio::time::timeout(Duration::from_secs(10), run_turn(&state, turn("req-late", Route::Metered, "asked-model"), &send, cancel))
            .await
            .expect("the turn should have finished");

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Completed, "a late stop cannot rewrite the closed record");
        assert_eq!(record.settlement, Settlement::Reported);
        let sent = events.all();
        assert_eq!(sent.last(), Some(&ModelEvent::Finished { reason: "stop".into() }), "no Failed after Finished: {sent:?}");
        assert!(sent.iter().all(|event| !matches!(event, ModelEvent::Failed { .. })), "no Cancelled after Finished: {sent:?}");
    }

    #[tokio::test]
    async fn a_local_answer_is_recorded_locally_and_not_applicable() {
        let dir = TempDir::new();
        // No gateways.json and no session: the local route depends on neither.
        let paths = dir.paths();
        let lines = [
            "{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"content\":\"!\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":3}\n",
        ];
        let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &lines)]).await;
        let state = AppState::with_ai(paths, None, Ai::with_local_url(&stub.base), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-6", Route::Local, "gemma4:e4b"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.route, UsageRoute::Local);
        assert_eq!(record.settlement, Settlement::NotApplicable);
        assert_eq!(record.request_state, RequestState::Completed);
        assert_eq!(record.requested_model, "gemma4:e4b");
        assert_eq!(record.prompt_tokens, Some(5));
        assert_eq!(record.completion_tokens, Some(3));
        assert_eq!(record.reported_cost_micro, None, "a local answer costs nothing");
        assert!(!record.accepted, "no gateway accepted a local request");
        assert_eq!(record.next_check_at, None);
        assert_eq!(events.deltas(), ["woof", "!"]);
        assert_eq!(events.all().last(), Some(&ModelEvent::Finished { reason: "stop".into() }));
        let started = events.all().iter().filter(|event| matches!(event, ModelEvent::Started { .. })).count();
        assert_eq!(started, 1, "the local runtime's Started reaches the interface once");
    }

    #[tokio::test]
    async fn a_broken_usage_store_never_blocks_a_chat() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // The usage store's parent is a file, so it cannot be opened.
        std::fs::write(paths.data_dir.join("usage"), b"not a folder").unwrap();

        let local = Stub::start(vec![Reply::stream(
            "application/x-ndjson",
            &["{\"message\":{\"content\":\"hi\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":2,\"eval_count\":1}\n"],
        )])
        .await;
        let remote = Stub::start(vec![Reply::stream(
            "text/event-stream",
            &["data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"],
        )])
        .await;
        gateway_settings(&paths, &remote.base);
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(&local.base), std::sync::Arc::new(crate::ports::SystemClock::new()))
            .unwrap();
        assert!(state.usage.is_none(), "a store that cannot open is absent, not fatal");

        let local_events = Events::default();
        drive(&state, turn("req-7a", Route::Local, "gemma4:e4b"), &local_events, Arc::new(Notify::new())).await;
        assert!(local_events.finished(), "{:?}", local_events.all());
        assert!(local_events.failed_codes().is_empty());

        let remote_events = Events::default();
        drive(&state, turn("req-7b", Route::Metered, "asked-model"), &remote_events, Arc::new(Notify::new())).await;
        assert!(remote_events.finished(), "{:?}", remote_events.all());
        assert!(remote_events.failed_codes().is_empty());
        assert!(state.usage.is_none());
    }

    #[tokio::test]
    async fn his_journal_no_longer_receives_model_usage() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let database = paths.database();
        let stub = Stub::start(vec![Reply::stream(
            "text/event-stream",
            &["data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"],
        )])
        .await;
        gateway_settings(&paths, &stub.base);
        let state =
            AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let events = Events::default();

        drive(&state, turn("req-8", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;
        assert!(events.finished());

        let store = Store::open(&database).unwrap();
        let journal = store.recent_journal(1_000).unwrap();
        assert!(!journal.is_empty(), "his life journal still records the session");
        let kinds: Vec<String> = journal.iter().map(|entry| entry["kind"].as_str().unwrap_or_default().to_owned()).collect();
        assert!(!kinds.iter().any(|kind| kind == "model_usage"), "the usage store replaces the journal entry: {kinds:?}");
    }

    #[tokio::test]
    async fn startup_maintenance_abandons_open_and_prunes_old_settled_records() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let state = AppState::with_ai(paths, None, Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let now = 2_000_000_000_i64;
        let day = 86_400_i64;
        let store = state.usage.as_ref().expect("a usage store");
        let open = store
            .begin(NewRecord { request_id: "open-1".into(), round: 0, route: UsageRoute::Local, requested_model: "m".into(), started_at: now - 10 })
            .unwrap();
        let old = store
            .begin(NewRecord {
                request_id: "old-1".into(),
                round: 0,
                route: UsageRoute::Local,
                requested_model: "m".into(),
                started_at: now - 401 * day,
            })
            .unwrap();
        store.close(&old, RequestState::Completed, None, now - 401 * day + 10).unwrap();

        state.startup_maintenance(now);

        let records = state.usage.as_ref().unwrap().recent(10, None, None).unwrap();
        let kept = records.iter().find(|record| record.id == open).expect("the open record survives");
        assert_eq!(kept.request_state, RequestState::Abandoned);
        assert_eq!(kept.settlement, Settlement::NotApplicable);
        assert!(records.iter().all(|record| record.id != old), "a settled record older than 400 days is pruned");
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn the_allowance_blocker_keeps_its_own_failure_code() {
        assert_eq!(blocked_code(Blocker::AllowanceExhausted), FailureCode::AllowanceExhausted);
    }
}
