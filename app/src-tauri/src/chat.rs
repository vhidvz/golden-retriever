//! One chat turn, outside the Tauri glue: every route, and the usage record each request
//! leaves behind.
//!
//! D-017: one usage record per request round, begun before the request is sent and closed
//! with how the turn ended. A store that cannot be opened, or that refuses to begin, is a
//! warning and nothing more: his chat never waits on accounting, and the local route never
//! consults an account, a gateway or a balance.

use crate::AppState;
use crate::log::{info, warning};
use buddy_account::MicroUsd;
use buddy_ai::{AccessInputs, Availability, Blocker, FailureCode, GatewayState, LocalError, LocalState, ModelEvent, Route, availability};
use buddy_usage::{NewRecord, Observed, RequestState, UsageRoute};
use gateway_models::{ChatEvent, ChatMessage, ChatRequest, FinishReason};
use std::sync::Arc;
use tokio::sync::Notify;

/// The round of a turn this version sends. A tool turn becomes several rounds in T1.8.
const ROUND: u32 = 0;

/// One request round of a chat turn.
pub struct ChatTurn {
    pub request_id: String,
    pub route: Route,
    pub model: String,
    pub messages: Vec<ChatMessage>,
}

/// How one round ended, before it is written to the usage store.
struct TurnEnd {
    state: RequestState,
    finish_reason: Option<String>,
}

/// What the stream reported for the interface, converted to integer micro-dollars once.
struct ReportedUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    cost_micro_usd: Option<i64>,
}

/// Runs one turn and records it. The record is begun before any request leaves the app; the
/// turn is closed with how it ended, including a stop pressed before the gateway answered.
pub async fn run_turn(state: &AppState, turn: ChatTurn, send: &(dyn Fn(ModelEvent) + Send + Sync), cancel: Arc<Notify>) {
    let record = begin(state, &turn);
    let work = stream_turn(state, &turn, send, record.as_deref());
    let answered = tokio::select! {
        biased;
        () = cancel.notified() => {
            close(state, record.as_deref(), RequestState::Stopped, None);
            send(ModelEvent::Failed { code: FailureCode::Cancelled });
            false
        }
        end = work => {
            close(state, record.as_deref(), end.state, end.finish_reason.as_deref());
            end.state == RequestState::Completed
        }
    };
    // The balance changed on the server; show the new one. This runs after the record is
    // closed and the stop branch has ended, so a Stop arriving now can neither rewrite a
    // finished answer nor send `Cancelled` after `Finished`.
    if answered && turn.route == Route::Metered {
        state.account.refresh_entitlements(state).await;
    }
}

/// Writes the round's record before the request is sent. A store that is absent or refuses
/// the record costs a warning, never the chat.
fn begin(state: &AppState, turn: &ChatTurn) -> Option<String> {
    let Some(usage) = state.usage.as_ref() else {
        warning!("usage store unavailable; this answer will not be recorded");
        return None;
    };
    let record = NewRecord {
        request_id: turn.request_id.clone(),
        round: ROUND,
        route: usage_route(turn.route),
        requested_model: turn.model.clone(),
        started_at: crate::life::now() as i64,
    };
    match usage.begin(record) {
        Ok(id) => Some(id),
        Err(e) => {
            warning!("could not begin a usage record: {e}");
            None
        }
    }
}

/// Merges one observation into the round's record; a failure is a warning only.
fn observe(state: &AppState, record: Option<&str>, observed: Observed) {
    let (Some(usage), Some(id)) = (state.usage.as_ref(), record) else { return };
    if let Err(e) = usage.observe(id, &observed) {
        warning!("could not record a usage observation: {e}");
    }
}

/// Closes the round's record; a second close changes nothing, and a failure is a warning only.
fn close(state: &AppState, record: Option<&str>, end: RequestState, finish_reason: Option<&str>) {
    let (Some(usage), Some(id)) = (state.usage.as_ref(), record) else { return };
    if let Err(e) = usage.close(id, end, finish_reason, crate::life::now() as i64) {
        warning!("could not close a usage record: {e}");
    }
}

fn usage_route(route: Route) -> UsageRoute {
    match route {
        Route::Local => UsageRoute::Local,
        Route::TimePass => UsageRoute::TimePass,
        Route::Metered => UsageRoute::Metered,
    }
}

async fn stream_turn(state: &AppState, turn: &ChatTurn, send: &(dyn Fn(ModelEvent) + Send + Sync), record: Option<&str>) -> TurnEnd {
    if turn.route == Route::Local {
        return stream_local(state, turn, send, record).await;
    }
    stream_remote(state, turn, send, record).await
}

async fn stream_local(state: &AppState, turn: &ChatTurn, send: &(dyn Fn(ModelEvent) + Send + Sync), record: Option<&str>) -> TurnEnd {
    let mut finish_reason = None;
    let result = state
        .ai
        .local
        .chat_stream(&turn.model, &turn.messages, |event| {
            match &event {
                // A local answer reports tokens and no cost: nobody was charged.
                ModelEvent::Usage { prompt_tokens, completion_tokens, .. } => observe(
                    state,
                    record,
                    Observed { prompt_tokens: Some(*prompt_tokens), completion_tokens: Some(*completion_tokens), ..Observed::default() },
                ),
                ModelEvent::Finished { reason } => finish_reason = Some(reason.clone()),
                _ => {}
            }
            send(event);
        })
        .await;
    match result {
        Ok(()) => TurnEnd { state: RequestState::Completed, finish_reason },
        Err(e) => {
            info!("local answer failed: {e}");
            let code = FailureCode::from(&e);
            send(ModelEvent::Failed { code });
            let end = match e {
                LocalError::Interrupted(_) | LocalError::Timeout => RequestState::Interrupted,
                _ => RequestState::Failed,
            };
            TurnEnd { state: end, finish_reason: None }
        }
    }
}

async fn stream_remote(state: &AppState, turn: &ChatTurn, send: &(dyn Fn(ModelEvent) + Send + Sync), record: Option<&str>) -> TurnEnd {
    let connections = state.connections();
    let Some(gateway) = connections.model_gateway.clone() else {
        send(ModelEvent::Failed { code: FailureCode::GatewayNotConfigured });
        return TurnEnd { state: RequestState::Failed, finish_reason: None };
    };
    // A remembered "unreachable" is stale by the time someone presses Send: try again.
    let entitlements = state.account.entitlements();
    let inputs = AccessInputs {
        local: LocalState::NotRunning,
        gateway: GatewayState::Configured,
        signed_in: state.session.is_some(),
        entitlements: &entitlements,
        monotonic_now: state.mono(),
    };
    if let Availability::Blocked(blocker) = availability(turn.route, &inputs) {
        send(ModelEvent::Failed { code: blocked_code(blocker) });
        return TurnEnd { state: RequestState::Failed, finish_reason: None };
    }

    send(ModelEvent::Started { route: turn.route, model: turn.model.clone() });
    let request = ChatRequest {
        model: turn.model.clone(),
        messages: turn.messages.clone(),
        max_tokens: Some(1024),
        temperature: None,
        tools: None,
        tool_choice: None,
    };
    let mut reported: Option<ReportedUsage> = None;
    let outcome = gateway
        .chat_stream(&request, |event| {
            match event {
                // The gateway accepted the request for processing. This, not the interface's
                // own `Started`, is what makes the record "accepted".
                ChatEvent::Started { generation_id } => {
                    observe(state, record, Observed { accepted: true, generation_id, ..Observed::default() });
                }
                ChatEvent::Identified { generation_id, model } => {
                    observe(state, record, Observed { generation_id, served_model: model, ..Observed::default() });
                }
                ChatEvent::Usage { usage } => {
                    // The one conversion from the gateway's decimal dollars to micro-dollars.
                    let cost = usage.cost.and_then(MicroUsd::from_usd).map(|c| c.0);
                    observe(
                        state,
                        record,
                        Observed {
                            prompt_tokens: Some(usage.prompt_tokens),
                            completion_tokens: Some(usage.completion_tokens),
                            reported_cost_micro: cost,
                            ..Observed::default()
                        },
                    );
                    reported =
                        Some(ReportedUsage { prompt_tokens: usage.prompt_tokens, completion_tokens: usage.completion_tokens, cost_micro_usd: cost });
                }
                ChatEvent::Delta { text } => send(ModelEvent::Delta { text }),
            }
        })
        .await;

    match outcome {
        Ok(outcome) => {
            // The served model can change mid-stream (a fallback); the outcome holds the last
            // one, which is the model that actually answered.
            observe(
                state,
                record,
                Observed {
                    generation_id: outcome.generation_id,
                    served_model: outcome.served_model,
                    prompt_tokens: outcome.usage.as_ref().map(|usage| usage.prompt_tokens),
                    completion_tokens: outcome.usage.as_ref().map(|usage| usage.completion_tokens),
                    ..Observed::default()
                },
            );
            if let Some(usage) = reported {
                send(ModelEvent::Usage {
                    prompt_tokens: usage.prompt_tokens,
                    completion_tokens: usage.completion_tokens,
                    cost_micro_usd: usage.cost_micro_usd,
                    round: ROUND,
                });
            }
            let reason = match outcome.finish_reason {
                Some(FinishReason::Length) => "length",
                Some(FinishReason::ContentFilter) => "content_filter",
                _ => "stop",
            };
            send(ModelEvent::Finished { reason: reason.into() });
            TurnEnd { state: RequestState::Completed, finish_reason: Some(reason.into()) }
        }
        Err(e) => {
            warning!("remote answer failed: {:?} {:?} {}", e.kind, e.status, e.detail);
            let code = FailureCode::from(&e);
            send(ModelEvent::Failed { code });
            let end = match code {
                FailureCode::Interrupted | FailureCode::Timeout => RequestState::Interrupted,
                _ => RequestState::Failed,
            };
            TurnEnd { state: end, finish_reason: None }
        }
    }
}

fn blocked_code(blocker: Blocker) -> FailureCode {
    match blocker {
        Blocker::LocalRuntimeNotRunning => FailureCode::LocalRuntimeNotRunning,
        Blocker::GatewayNotConfigured | Blocker::GatewayInvalid => FailureCode::GatewayNotConfigured,
        Blocker::GatewayUnreachable => FailureCode::GatewayUnreachable,
        Blocker::NotSignedIn => FailureCode::NotSignedIn,
        Blocker::TimePassRequired => FailureCode::TimePassRequired,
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
    use tokio::io::AsyncReadExt;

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
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None }],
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
                    ModelEvent::Failed { code } => Some(code),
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
        state.usage.as_ref().expect("a usage store").recent(10, None).unwrap()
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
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
            events.all().contains(&ModelEvent::Usage { prompt_tokens: 11, completion_tokens: 7, cost_micro_usd: Some(350), round: ROUND }),
            "the interface still sees the reported usage"
        );
        assert_eq!(events.all().last(), Some(&ModelEvent::Finished { reason: "stop".into() }));
        let started = events.all().iter().filter(|event| matches!(event, ModelEvent::Started { .. })).count();
        assert_eq!(started, 1, "the interface sees one Started per turn");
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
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
        assert_eq!(record.settlement, Settlement::Pending, "a generation id lets the cost be checked later");
        assert!(record.accepted);
        assert_eq!(record.generation_id.as_deref(), Some("gen-stop"));
        assert_eq!(record.reported_cost_micro, None);
        assert!(record.ended_at.is_some());
        let deltas = events.deltas();
        assert!(deltas.len() >= 3 && deltas[..3] == ["one", "two", "three"], "{deltas:?}");
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Cancelled }));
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
        let events = Events::default();

        drive(&state, turn("req-3", Route::Metered, "asked-model"), &events, Arc::new(Notify::new())).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Interrupted);
        assert_eq!(record.settlement, Settlement::Pending, "the generation id keeps the cost checkable");
        assert_eq!(events.deltas(), ["Hello", " wor"], "the caller keeps the partial answer");
        // Ruling R4: "keeps its text" is the caller's part; the usage record has no text.
        let stored = serde_json::to_string(record).unwrap();
        assert!(!stored.contains("Hello") && !stored.contains(" wor"), "no text in the usage record: {stored}");
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Interrupted }));
    }

    #[tokio::test]
    async fn a_refused_request_is_recorded_as_failed_and_not_charged() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let body = r#"{"error":{"code":402,"message":"Insufficient credits","metadata":{"reason":"insufficient_credits"}}}"#;
        let stub = Stub::start(vec![Reply::json(402, body)]).await;
        gateway_settings(&paths, &stub.base);
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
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
    }

    #[tokio::test]
    async fn a_stop_before_the_gateway_answers_still_closes_the_record() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let cancel = Arc::new(Notify::new());
        let base = silent_gateway(Arc::clone(&cancel)).await;
        gateway_settings(&paths, &base);
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
        let events = Events::default();

        drive(&state, turn("req-5", Route::Metered, "asked-model"), &events, cancel).await;

        let records = records(&state);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.request_state, RequestState::Stopped, "the stop is recorded even before an answer");
        assert!(!record.accepted);
        assert_eq!(record.settlement, Settlement::NotApplicable);
        assert_eq!(events.all().last(), Some(&ModelEvent::Failed { code: FailureCode::Cancelled }));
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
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
        let state = AppState::with_ai(paths, None, Ai::with_local_url(&stub.base)).unwrap();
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(&local.base)).unwrap();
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
        let state = AppState::with_ai(paths, Some(session()), Ai::with_local_url(DEAD_LOCAL)).unwrap();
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
        let state = AppState::with_ai(paths, None, Ai::with_local_url(DEAD_LOCAL)).unwrap();
        let now = 2_000_000_000_i64;
        let day = 86_400_i64;
        let store = state.usage.as_ref().expect("a usage store");
        let open = store
            .begin(NewRecord {
                request_id: "open-1".into(),
                round: ROUND,
                route: UsageRoute::Local,
                requested_model: "m".into(),
                started_at: now - 10,
            })
            .unwrap();
        let old = store
            .begin(NewRecord {
                request_id: "old-1".into(),
                round: ROUND,
                route: UsageRoute::Local,
                requested_model: "m".into(),
                started_at: now - 401 * day,
            })
            .unwrap();
        store.close(&old, RequestState::Completed, None, now - 401 * day + 10).unwrap();

        state.startup_maintenance(now);

        let records = state.usage.as_ref().unwrap().recent(10, None).unwrap();
        let kept = records.iter().find(|record| record.id == open).expect("the open record survives");
        assert_eq!(kept.request_state, RequestState::Abandoned);
        assert_eq!(kept.settlement, Settlement::NotApplicable);
        assert!(records.iter().all(|record| record.id != old), "a settled record older than 400 days is pruned");
        assert_eq!(records.len(), 1);
    }
}
