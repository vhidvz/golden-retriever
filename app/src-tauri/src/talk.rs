//! The conversation command: what he understood, and — only when a model route is usable and
//! the words were not something he could act on — the model's answer.
//!
//! The core always hears first: a cue makes him perform, praise and corrections train within
//! the window, "remember that …" stores a memory. Only a question or plain talk reaches the
//! model, with the visible transcript (capped at the same 8,000 characters the chat commands
//! use, the oldest lines dropped first). The answer is the panel's, never his voice; the
//! conversation lives only in the page and is never stored.

use crate::AppState;
use crate::chat::{self, ChatTurn};
use crate::error::CmdError;
use crate::log::warning;
use crate::mind::{self, HearOutcome};
use crate::models::{self, MAX_PROMPT_CHARS};
use crate::ports::{AppOpener, Opener};
use crate::skills::{Policy, SkillResult};
use buddy_ai::{ModelEvent, Route};
use buddy_core::language::Heard;
use gateway_models::ChatMessage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};

/// One line of the visible conversation, as the page holds it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatLine {
    /// "person" or "panel"; anything else is read as the person.
    pub from: String,
    pub text: String,
}

/// What came of a request for the computer.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TaskOutcome {
    Ran { result: SkillResult },
    Waiting { proposal: String },
    Denied,
}

/// What the core understood, the model's answer when one was asked for, and what a spoken
/// request did.
#[derive(Clone, Debug, Serialize)]
pub struct TalkOutcome {
    pub heard: HearOutcome,
    pub answer: Option<String>,
    pub task: Option<TaskOutcome>,
}

/// The three sentences his own vocabulary turns into a skill and its argument.
fn task_request(heard: &Heard) -> Option<(&'static str, Value)> {
    let Heard::Task { skill: Some(skill), argument: Some(argument), .. } = heard else { return None };
    match skill.as_str() {
        "open_app" => Some(("open_app", json!({ "name": argument }))),
        "find_files" => Some(("find_files", json!({ "query": argument }))),
        "make_note" => Some(("make_note", json!({ "text": argument }))),
        _ => None,
    }
}

/// Runs a spoken request, or turns it into a proposal card when the policy asks first.
fn run_task(state: &AppState, heard: &Heard, opener: &dyn Opener) -> Option<TaskOutcome> {
    let (skill, arguments) = task_request(heard)?;
    let permissions = state.life.permissions();
    Some(match permissions.policy(skill) {
        Policy::Deny => TaskOutcome::Denied,
        Policy::Allow => match state.skills.run_approved(skill, &arguments, &permissions, opener) {
            Ok(result) => {
                state.life.journal_skill(skill, result.ok);
                TaskOutcome::Ran { result }
            }
            Err(failure) => TaskOutcome::Ran {
                result: SkillResult {
                    skill: skill.to_string(),
                    ok: false,
                    code: failure.code.to_string(),
                    data: Value::Null,
                    detail: failure.detail,
                    can_undo: false,
                },
            },
        },
        Policy::Ask => {
            let proposal = state.life.notice_propose(skill, &arguments);
            TaskOutcome::Waiting { proposal }
        }
    })
}

fn task_message(outcome: &TaskOutcome) -> &'static str {
    match outcome {
        TaskOutcome::Ran { result } if result.ok => "task_done",
        TaskOutcome::Ran { .. } => "task_failed",
        TaskOutcome::Waiting { .. } => "task_waiting",
        TaskOutcome::Denied => "task_denied",
    }
}

fn label(from: &str) -> &'static str {
    if from == "panel" { "panel" } else { "person" }
}

/// The prompt for one model turn: the visible transcript, then what was just said, capped at
/// the chat limit. The oldest lines go first; a single line longer than the cap is shortened.
pub(crate) fn build_prompt(text: &str, history: &[ChatLine]) -> String {
    let mut lines = vec![format!("person: {}", text.trim())];
    let mut used = lines[0].chars().count();
    // Walk the history newest first and keep what still fits; the oldest is what falls off.
    for line in history.iter().rev() {
        let formatted = format!("{}: {}", label(&line.from), line.text.trim());
        let extra = formatted.chars().count() + 1; // the newline that joins it
        if used + extra > MAX_PROMPT_CHARS {
            break;
        }
        used += extra;
        lines.push(formatted);
    }
    lines.reverse();
    let prompt = lines.join("\n");
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        // A newest line longer than the whole cap: keep what fits.
        return prompt.chars().take(MAX_PROMPT_CHARS).collect();
    }
    prompt
}

/// The core part of a turn: what he understood, and what came of it.
fn hear(state: &AppState, text: &str) -> HearOutcome {
    mind::outcome_for(state, mind::understand_text(state, text))
}

/// Anything the core could act on stays with the core; only a question or plain talk seeks a
/// model. A cue in particular must never also be sent to the model.
fn asks_the_model(heard: &Heard) -> bool {
    matches!(heard, Heard::Unknown | Heard::Chat)
}

/// Runs one model turn, relaying its events to the page and gathering the answer. A refused
/// or stopped turn still returns whatever text arrived, so the partial stays on screen.
async fn ask(
    state: &AppState,
    plan: Route,
    model: &str,
    prompt: String,
    tools: bool,
    request_id: &str,
    send: &(dyn Fn(ModelEvent) + Send + Sync),
) -> Option<String> {
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() {
        return None;
    }
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }];
    let cancel = state.ai.begin_request(request_id);
    let turn = ChatTurn { request_id: request_id.to_owned(), route: plan, model: model.to_owned(), messages, tools };
    let answer = Mutex::new(String::new());
    let forward = |event: ModelEvent| {
        if let ModelEvent::Delta { text } = &event {
            answer.lock().unwrap_or_else(|p| p.into_inner()).push_str(text);
        }
        send(event);
    };
    chat::run_turn(state, turn, &forward, cancel).await;
    state.ai.end_request(request_id);
    let text = answer.into_inner().unwrap_or_else(|p| p.into_inner());
    (!text.trim().is_empty()).then_some(text)
}

/// The command's body, apart from the Tauri handle and channel so tests can drive it directly.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn talk_in(
    state: &AppState,
    text: &str,
    history: Vec<ChatLine>,
    route: Option<String>,
    model: Option<String>,
    request_id: &str,
    send: &(dyn Fn(ModelEvent) + Send + Sync),
    opener: &dyn Opener,
) -> Result<TalkOutcome, CmdError> {
    let text = text.trim();
    if text.is_empty() {
        // Nothing to hear: the chat commands refuse an empty prompt, and so does this one.
        return Err(CmdError::new("invalid_request"));
    }
    let mut heard = hear(state, text);
    let task = run_task(state, &heard.heard, opener);
    if let Some(outcome) = &task {
        heard.message = task_message(outcome).to_string();
    }
    let answer = match (route.as_deref(), model.as_deref()) {
        (Some(route), Some(model)) if asks_the_model(&heard.heard) => match models::plan_for(state, route, model) {
            Ok((plan, tools)) => {
                let prompt = build_prompt(text, &history);
                Some(ask(state, plan, model, prompt, tools, request_id, send).await)
            }
            Err(error) => {
                // A route or model that vanished is not worth failing the words for: the
                // understanding still stands and the page shows that no answer came.
                warning!("talk could not use the chosen model: {}", error.code);
                None
            }
        },
        _ => None,
    };
    Ok(TalkOutcome { heard, answer: answer.flatten(), task })
}

#[tauri::command]
pub async fn talk(
    app: AppHandle,
    text: String,
    history: Vec<ChatLine>,
    route: Option<String>,
    model: Option<String>,
    request_id: String,
    on_event: Channel<ModelEvent>,
) -> Result<TalkOutcome, CmdError> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let opener = AppOpener::new(app.clone());
    let send = |event: ModelEvent| {
        let _ = on_event.send(event);
    };
    talk_in(&state, &text, history, route, model, &request_id, &send, &opener).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::{SystemClock, TestOpener};
    use buddy_ai::ModelEvent;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-talk-{}", uuid::Uuid::new_v4()));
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

    fn state(dir: &TempDir, local_url: &str) -> Arc<AppState> {
        Arc::new(AppState::with_ai(dir.paths(), None, Ai::with_local_url(local_url), Arc::new(SystemClock::new())).unwrap())
    }

    /// The events the command sends to the page, collected for assertions.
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
    }

    /// One reply that satisfies both the version and the tags read: `refresh` asks for them
    /// concurrently, and the stub answers connections in order, so the two must be
    /// interchangeable.
    fn runtime_listing() -> Reply {
        Reply::json(200, r#"{"version":"0.5.0","models":[{"name":"gemma4:e4b"}]}"#)
    }

    /// The model's capabilities, without tools, so the round offers no registry.
    fn capabilities() -> Reply {
        Reply::json(200, r#"{"capabilities":["completion"]}"#)
    }

    /// One local answer, streamed in two parts, as the runtime sends it.
    fn answer() -> Reply {
        Reply::stream(
            "application/x-ndjson",
            &["{\"message\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"done\":false}\n\
               {\"message\":{\"role\":\"assistant\",\"content\":\"lo\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":2}\n"],
        )
    }

    /// A local runtime that lists one model, then answers `/api/show` and `/api/chat`.
    async fn local_runtime() -> Stub {
        Stub::start(vec![runtime_listing(), runtime_listing(), capabilities(), answer()]).await
    }

    fn chat_bodies(stub: &Stub) -> Vec<String> {
        stub.requests().into_iter().filter(|request| request.path.ends_with("/api/chat")).map(|request| request.body_text()).collect()
    }

    #[tokio::test]
    async fn a_cue_with_no_route_acts_and_never_calls_the_model() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "sit", Vec::new(), None, None, "req-cue", &send, &TestOpener::new()).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Cue("sit".into()));
        assert_eq!(outcome.heard.trick.as_deref(), Some("sit"));
        assert!(outcome.heard.strength.is_some());
        assert!(matches!(outcome.heard.message.as_str(), "obeyed" | "puzzled"));
        assert_eq!(outcome.answer, None, "a cue needs no model");
        assert!(stub.requests().is_empty(), "no model request at all: {:?}", stub.requests());
    }

    #[tokio::test]
    async fn a_remember_line_stores_the_memory_and_needs_no_model() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome =
            talk_in(&state, "remember that I prefer working late.", Vec::new(), None, None, "req-memory", &send, &TestOpener::new()).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Remember("I prefer working late.".into()));
        let memory = outcome.heard.memory.expect("the stored memory");
        assert_eq!(memory.text, "I prefer working late.");
        assert_eq!(memory.source, "told");
        assert_eq!(outcome.heard.message, "remembered");
        assert_eq!(outcome.answer, None);
        assert!(stub.requests().is_empty());
        assert_eq!(state.life.memories().unwrap().len(), 1, "stored once, through the seam");
    }

    #[tokio::test]
    async fn a_spoken_note_waits_for_an_answer_by_default() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "make a note that the build is broken", Vec::new(), None, None, "req-note-wait", &send, &TestOpener::new())
            .await
            .unwrap();

        let TaskOutcome::Waiting { proposal } = outcome.task.expect("a proposal") else { panic!("expected waiting") };
        assert!(state.life.notice_proposal(&proposal).is_some(), "the card holds the request");
        assert_eq!(outcome.heard.message, "task_waiting");
        assert!(!state.paths.data_dir.join("notes.md").exists(), "nothing ran");
        assert!(stub.requests().is_empty(), "no model was asked");
    }

    #[tokio::test]
    async fn a_spoken_note_runs_when_the_policy_allows_it() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let mut permissions = state.life.permissions();
        permissions.set_policy("make_note", Policy::Allow).unwrap();
        state.life.save_permissions(&permissions).unwrap();
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome =
            talk_in(&state, "make a note that the build is broken", Vec::new(), None, None, "req-note-run", &send, &TestOpener::new()).await.unwrap();

        match outcome.task {
            Some(TaskOutcome::Ran { result }) => {
                assert!(result.ok);
                assert_eq!(result.code, "noted");
            }
            other => panic!("expected a run, got {other:?}"),
        }
        assert_eq!(outcome.heard.message, "task_done");
        let notes = std::fs::read_to_string(state.paths.data_dir.join("notes.md")).unwrap();
        assert!(notes.contains("the build is broken"));
        assert!(stub.requests().is_empty());
    }

    #[tokio::test]
    async fn a_denied_skill_declines_and_runs_nothing() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let mut permissions = state.life.permissions();
        permissions.set_policy("make_note", Policy::Deny).unwrap();
        state.life.save_permissions(&permissions).unwrap();
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "make a note that the build is broken", Vec::new(), None, None, "req-note-deny", &send, &TestOpener::new())
            .await
            .unwrap();

        assert!(matches!(outcome.task, Some(TaskOutcome::Denied)));
        assert_eq!(outcome.heard.message, "task_denied");
        assert!(!state.paths.data_dir.join("notes.md").exists(), "a deny is final");
    }

    #[tokio::test]
    async fn a_spoken_find_runs_by_default_and_reports_no_folders() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "Find my tax report 2025", Vec::new(), None, None, "req-find", &send, &TestOpener::new()).await.unwrap();

        match outcome.task {
            Some(TaskOutcome::Ran { result }) => {
                assert!(!result.ok);
                assert_eq!(result.code, "no_folders");
            }
            other => panic!("expected a run, got {other:?}"),
        }
        assert_eq!(outcome.heard.message, "task_failed");
    }

    #[test]
    fn an_unresolved_task_stays_a_look() {
        let task = Heard::Task { request: "open something".into(), skill: None, argument: None };
        assert!(task_request(&task).is_none());
    }

    #[tokio::test]
    async fn a_question_with_a_route_returns_the_model_answer_and_streams_it() {
        let dir = TempDir::new();
        let stub = local_runtime().await;
        let state = state(&dir, &stub.base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(
            &state,
            "What's the weather like?",
            Vec::new(),
            Some("local".into()),
            Some("gemma4:e4b".into()),
            "req-ask",
            &send,
            &TestOpener::new(),
        )
        .await
        .unwrap();

        assert_eq!(outcome.heard.heard, Heard::Unknown);
        assert_eq!(outcome.answer.as_deref(), Some("Hello"));
        assert_eq!(events.deltas(), ["Hel", "lo"], "the streaming reaches the page");
        assert!(events.all().iter().any(|event| matches!(event, ModelEvent::Finished { .. })));
        let bodies = chat_bodies(&stub);
        assert_eq!(bodies.len(), 1);
        let body: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("What's the weather like?"), "the person's words reach the model");
    }

    #[test]
    fn the_transcript_is_capped_at_8000_and_drops_the_oldest() {
        let old = ChatLine { from: "person".into(), text: "old ".repeat(1_200) };
        let recent = ChatLine { from: "panel".into(), text: "recent ".repeat(600) };
        let prompt = build_prompt("what now?", &[old, recent]);
        assert!(prompt.chars().count() <= MAX_PROMPT_CHARS);
        assert!(prompt.ends_with("person: what now?"));
        assert!(prompt.contains("recent"), "the newer line stays");
        assert!(!prompt.contains("old old"), "the oldest line is dropped first");
    }

    #[test]
    fn a_single_line_longer_than_the_cap_is_shortened() {
        let long = "x".repeat(MAX_PROMPT_CHARS + 500);
        let prompt = build_prompt(&long, &[]);
        assert_eq!(prompt.chars().count(), MAX_PROMPT_CHARS);
    }

    #[tokio::test]
    async fn a_question_uses_the_visible_transcript_within_the_cap() {
        let dir = TempDir::new();
        let stub = local_runtime().await;
        let state = state(&dir, &stub.base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);
        let history = vec![ChatLine { from: "panel".into(), text: "an earlier answer".into() }];

        talk_in(&state, "and now?", history, Some("local".into()), Some("gemma4:e4b".into()), "req-history", &send, &TestOpener::new())
            .await
            .unwrap();

        let bodies = chat_bodies(&stub);
        let value: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        let prompt = value["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("panel: an earlier answer"));
        assert!(prompt.ends_with("person: and now?"));
        assert!(prompt.chars().count() <= MAX_PROMPT_CHARS);
    }

    #[tokio::test]
    async fn a_cue_is_not_also_sent_to_the_model() {
        let dir = TempDir::new();
        let stub = local_runtime().await;
        let state = state(&dir, &stub.base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "sit", Vec::new(), Some("local".into()), Some("gemma4:e4b".into()), "req-cue-route", &send, &TestOpener::new())
            .await
            .unwrap();

        assert_eq!(outcome.answer, None);
        assert!(chat_bodies(&stub).is_empty(), "the cue never also reaches the model");
        assert!(!stub.requests().iter().any(|request| request.path.ends_with("/api/chat")));
    }

    #[tokio::test]
    async fn an_unusable_route_still_reports_the_understanding() {
        let dir = TempDir::new();
        let stub = Stub::start(Vec::new()).await;
        let state = state(&dir, &stub.base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome =
            talk_in(&state, "What's the weather like?", Vec::new(), Some("local".into()), Some("absent".into()), "req-x", &send, &TestOpener::new())
                .await
                .unwrap();

        assert_eq!(outcome.heard.heard, Heard::Unknown);
        assert_eq!(outcome.answer, None, "no model, but the words still count");
        assert!(stub.requests().is_empty(), "an unknown model is refused before any request");
    }

    #[tokio::test]
    async fn empty_words_are_refused_and_never_reach_the_model() {
        let dir = TempDir::new();
        let stub = local_runtime().await;
        let state = state(&dir, &stub.base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);

        let error = talk_in(&state, "   ", Vec::new(), Some("local".into()), Some("gemma4:e4b".into()), "req-empty", &send, &TestOpener::new())
            .await
            .unwrap_err();

        assert_eq!(error.code, "invalid_request");
        assert!(chat_bodies(&stub).is_empty(), "an empty prompt runs no model turn");
    }
}
