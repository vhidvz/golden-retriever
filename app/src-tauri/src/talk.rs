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
use buddy_ai::{ModelEvent, Route};
use buddy_core::language::Heard;
use gateway_models::ChatMessage;
use serde::{Deserialize, Serialize};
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

/// What the core understood, and the model's answer when one was asked for.
#[derive(Clone, Debug, Serialize)]
pub struct TalkOutcome {
    pub heard: HearOutcome,
    pub answer: Option<String>,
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
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None }];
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
pub(crate) async fn talk_in(
    state: &AppState,
    text: &str,
    history: Vec<ChatLine>,
    route: Option<String>,
    model: Option<String>,
    request_id: &str,
    send: &(dyn Fn(ModelEvent) + Send + Sync),
) -> Result<TalkOutcome, CmdError> {
    let heard = hear(state, text);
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
    Ok(TalkOutcome { heard, answer: answer.flatten() })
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
    let send = |event: ModelEvent| {
        let _ = on_event.send(event);
    };
    talk_in(&state, &text, history, route, model, &request_id, &send).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::SystemClock;
    use buddy_ai::ModelEvent;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A loopback address nothing listens on.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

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

    /// A path-aware local runtime: lists one model, answers `/api/show` without tools, and
    /// streams a two-part answer on `/api/chat`. Every request is recorded.
    #[derive(Clone, Default)]
    struct LocalStub {
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl LocalStub {
        async fn start() -> (String, LocalStub) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let stub = LocalStub::default();
            let seen = Arc::clone(&stub.seen);
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else { return };
                    let (path, body) = read_request(&mut socket).await;
                    seen.lock().unwrap_or_else(|p| p.into_inner()).push((path.clone(), body));
                    let reply = if path.ends_with("/api/version") {
                        json_reply(r#"{"version":"0.5.0"}"#)
                    } else if path.ends_with("/api/tags") {
                        json_reply(r#"{"models":[{"name":"gemma4:e4b"}]}"#)
                    } else if path.ends_with("/api/show") {
                        json_reply(r#"{"capabilities":["completion"]}"#)
                    } else if path.ends_with("/api/chat") {
                        let ndjson = [
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"done\":false}\n",
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"lo\"},\"done\":false}\n",
                            "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":2}\n",
                        ]
                        .concat();
                        stream_reply("application/x-ndjson", &ndjson)
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
            });
            (base, stub)
        }

        fn requests(&self) -> Vec<(String, String)> {
            self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }

        fn paths(&self) -> Vec<String> {
            self.requests().into_iter().map(|(path, _)| path).collect()
        }

        fn chat_bodies(&self) -> Vec<String> {
            self.requests().into_iter().filter(|(path, _)| path.ends_with("/api/chat")).map(|(_, body)| body).collect()
        }
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> (String, String) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                return (String::new(), String::new());
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let path = head.lines().next().and_then(|line| line.split_whitespace().nth(1)).unwrap_or_default().to_owned();
        let length: usize = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0);
        let mut body = buf[header_end..].to_vec();
        while body.len() < length {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        (path, String::from_utf8_lossy(&body).into_owned())
    }

    fn json_reply(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    fn stream_reply(content_type: &str, body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n{body}")
    }

    #[tokio::test]
    async fn a_cue_with_no_route_acts_and_never_calls_the_model() {
        let dir = TempDir::new();
        let (base, stub) = LocalStub::start().await;
        let state = state(&dir, &base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "sit", Vec::new(), None, None, "req-cue", &send).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Cue("sit".into()));
        assert_eq!(outcome.heard.trick.as_deref(), Some("sit"));
        assert!(outcome.heard.strength.is_some());
        assert!(matches!(outcome.heard.message.as_str(), "obeyed" | "puzzled"));
        assert_eq!(outcome.answer, None, "a cue needs no model");
        assert!(stub.paths().is_empty(), "no model request at all: {:?}", stub.paths());
    }

    #[tokio::test]
    async fn a_remember_line_stores_the_memory_and_needs_no_model() {
        let dir = TempDir::new();
        let (base, stub) = LocalStub::start().await;
        let state = state(&dir, &base);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "remember that I prefer working late.", Vec::new(), None, None, "req-memory", &send).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Remember("I prefer working late.".into()));
        let memory = outcome.heard.memory.expect("the stored memory");
        assert_eq!(memory.text, "I prefer working late.");
        assert_eq!(memory.source, "told");
        assert_eq!(outcome.heard.message, "remembered");
        assert_eq!(outcome.answer, None);
        assert!(stub.paths().is_empty());
        assert_eq!(state.life.memories().unwrap().len(), 1, "stored once, through the seam");
    }

    #[tokio::test]
    async fn a_question_with_a_route_returns_the_model_answer_and_streams_it() {
        let dir = TempDir::new();
        let (base, stub) = LocalStub::start().await;
        let state = state(&dir, &base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome =
            talk_in(&state, "What's the weather like?", Vec::new(), Some("local".into()), Some("gemma4:e4b".into()), "req-ask", &send).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Unknown);
        assert_eq!(outcome.answer.as_deref(), Some("Hello"));
        assert_eq!(events.deltas(), ["Hel", "lo"], "the streaming reaches the page");
        assert!(events.all().iter().any(|event| matches!(event, ModelEvent::Finished { .. })));
        assert_eq!(stub.chat_bodies().len(), 1);
        let body: serde_json::Value = serde_json::from_str(&stub.chat_bodies()[0]).unwrap();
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
        let (base, _stub) = LocalStub::start().await;
        let state = state(&dir, &base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);
        let history = vec![ChatLine { from: "panel".into(), text: "an earlier answer".into() }];

        talk_in(&state, "and now?", history, Some("local".into()), Some("gemma4:e4b".into()), "req-history", &send).await.unwrap();

        let body = &_stub.chat_bodies()[0];
        let value: serde_json::Value = serde_json::from_str(body).unwrap();
        let prompt = value["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("panel: an earlier answer"));
        assert!(prompt.ends_with("person: and now?"));
        assert!(prompt.chars().count() <= MAX_PROMPT_CHARS);
    }

    #[tokio::test]
    async fn a_cue_is_not_also_sent_to_the_model() {
        let dir = TempDir::new();
        let (base, stub) = LocalStub::start().await;
        let state = state(&dir, &base);
        crate::models::refresh(&state).await;
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome = talk_in(&state, "sit", Vec::new(), Some("local".into()), Some("gemma4:e4b".into()), "req-cue-route", &send).await.unwrap();

        assert_eq!(outcome.answer, None);
        assert!(stub.chat_bodies().is_empty(), "the cue never also reaches the model");
        assert!(!stub.paths().iter().any(|path| path.ends_with("/api/chat")));
    }

    #[tokio::test]
    async fn an_unusable_route_still_reports_the_understanding() {
        let dir = TempDir::new();
        let state = state(&dir, DEAD_LOCAL);
        let events = Events::default();
        let send = |event| events.send(event);

        let outcome =
            talk_in(&state, "What's the weather like?", Vec::new(), Some("local".into()), Some("absent".into()), "req-x", &send).await.unwrap();

        assert_eq!(outcome.heard.heard, Heard::Unknown);
        assert_eq!(outcome.answer, None, "no model, but the words still count");
    }
}
