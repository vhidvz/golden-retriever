//! The local runtime client against a scripted runtime on a loopback socket.

use buddy_ai::local::LocalDriver;
use buddy_ai::tools::{ToolError, ToolHandler, ToolRegistry, ToolSpec};
use buddy_ai::turn::{RoundDriver, RoundRequest, TurnOutcome};
use buddy_ai::{Limits, LocalError, LocalRuntime, ModelEvent, RoundError, Route, run_turn, to_local_messages};
use gateway_models::{ChatMessage, FunctionCall, ToolCall, ToolChoice};
use http_stub::{Reply, Stub};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn hello() -> Vec<ChatMessage> {
    vec![ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }]
}

/// Collects the events of one round, so a test can assert everything the driver emitted.
fn collector() -> (Arc<Mutex<Vec<ModelEvent>>>, impl Fn(ModelEvent) + Send + Sync) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    (events, move |event| sink.lock().unwrap_or_else(|poison| poison.into_inner()).push(event))
}

fn captured(events: &Arc<Mutex<Vec<ModelEvent>>>) -> Vec<ModelEvent> {
    events.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
}

/// A tool that always answers with the same text.
struct FixedHandler {
    spec: ToolSpec,
    result: String,
}

impl FixedHandler {
    fn handler(name: &'static str, result: &str) -> Arc<dyn ToolHandler> {
        Arc::new(FixedHandler {
            spec: ToolSpec { name: name.into(), description: "a test tool".into(), parameters: json!({"type": "object"}) },
            result: result.to_owned(),
        })
    }
}

impl ToolHandler for FixedHandler {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn call<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
        let result = self.result.clone();
        Box::pin(async move { Ok(result) })
    }
}

fn state_tools() -> Vec<ToolSpec> {
    vec![ToolSpec { name: "buddy_state".into(), description: "his state".into(), parameters: json!({"type": "object"}) }]
}

const SHOW_TOOLS: &str = r#"{"capabilities":["completion","tools"]}"#;

#[tokio::test]
async fn a_model_can_be_pulled_and_deleted_through_the_runtime_api() {
    let stub = Stub::start(vec![Reply::json(200, r#"{"status":"success"}"#), Reply::json(200, r#"{"status":"success"}"#)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    rt.pull_model("  gemma4:e4b ").await.unwrap();
    rt.delete_model("gemma4:e4b").await.unwrap();
    let requests = stub.requests();
    assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("POST", "/api/pull"));
    assert_eq!(serde_json::from_slice::<Value>(&requests[0].body).unwrap(), json!({"model": "gemma4:e4b", "stream": false}));
    assert_eq!((requests[1].method.as_str(), requests[1].path.as_str()), ("DELETE", "/api/delete"));
    assert_eq!(serde_json::from_slice::<Value>(&requests[1].body).unwrap(), json!({"model": "gemma4:e4b"}));
    assert_eq!(rt.pull_model("   ").await.unwrap_err(), LocalError::Protocol("invalid model name".into()));
}

#[tokio::test]
async fn lists_models_and_marks_cloud_entries_remote() {
    let tags = r#"{"models":[
        {"name":"gemma4:e4b","size":6600000000,"details":{"family":"gemma","parameter_size":"8.0B","quantization_level":"Q4_K_M"}},
        {"name":"gpt-oss:120b-cloud","remote_host":"https://ollama.com:443","remote_model":"gpt-oss:120b"},
        {"name":"gemma4:cloud"}
    ]}"#;
    let stub = Stub::start(vec![Reply::json(200, r#"{"version":"0.40.21"}"#), Reply::json(200, tags)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    assert_eq!(rt.version().await.unwrap(), "0.40.21");
    let models = rt.models().await.unwrap();
    let remote: Vec<(&str, bool)> = models.iter().map(|m| (m.name.as_str(), m.remote)).collect();
    assert_eq!(remote, vec![("gemma4:e4b", false), ("gpt-oss:120b-cloud", true), ("gemma4:cloud", true)]);
    assert_eq!(models[0].parameter_size.as_deref(), Some("8.0B"));
}

#[tokio::test]
async fn streams_a_chat_with_token_counts_and_no_cost() {
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Wo\"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"con",
        "tent\":\"of\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":3}\n",
    ];
    let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut events = Vec::new();
    rt.chat_stream("gemma4:e4b", &hello(), |e| events.push(e)).await.unwrap();
    assert_eq!(events[0], ModelEvent::Started { route: Route::Local, model: "gemma4:e4b".into() });
    assert_eq!(events[1], ModelEvent::Delta { text: "Wo".into() });
    assert_eq!(events[2], ModelEvent::Delta { text: "of".into() });
    assert_eq!(events[3], ModelEvent::Usage { prompt_tokens: 12, completion_tokens: 3, cost_micro_usd: None, round: 0 });
    assert_eq!(events[4], ModelEvent::Finished { reason: "stop".into() });
    let body: serde_json::Value = serde_json::from_slice(&stub.requests()[0].body).unwrap();
    assert_eq!(body["options"]["num_ctx"], 8192);
    assert_eq!(body["stream"], true);
}

#[tokio::test]
async fn missing_models_errors_and_cut_streams_are_distinguished() {
    let stub = Stub::start(vec![
        Reply::json(404, r#"{"error":"model \"nope\" not found, try pulling it first"}"#),
        Reply::stream("application/x-ndjson", &["{\"error\":\"out of memory\"}\n"]),
        Reply::stream("application/x-ndjson", &["{\"message\":{\"content\":\"half\"},\"done\":false}\n"]),
    ])
    .await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    assert_eq!(rt.chat_stream("nope", &hello(), |_| {}).await.unwrap_err(), LocalError::ModelMissing("nope".into()));
    assert!(matches!(rt.chat_stream("m", &hello(), |_| {}).await.unwrap_err(), LocalError::Runtime(m) if m.contains("out of memory")));
    let mut events = Vec::new();
    let err = rt.chat_stream("m", &hello(), |e| events.push(e)).await.unwrap_err();
    assert!(matches!(err, LocalError::Interrupted(_)));
    assert!(events.contains(&ModelEvent::Delta { text: "half".into() }));
}

#[tokio::test]
async fn a_stopped_runtime_reads_as_not_running_and_silence_times_out() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let rt = LocalRuntime::new(&format!("http://127.0.0.1:{port}")).unwrap();
    assert!(matches!(rt.version().await.unwrap_err(), LocalError::NotRunning(_)));

    let slow = Reply::stream("application/x-ndjson", &["{\"message\":{\"content\":\"a\"},\"done\":false}\n", "{\"done\":true}\n"])
        .paused(Duration::from_millis(1500));
    let stub = Stub::start(vec![slow]).await;
    let mut rt = LocalRuntime::new(&stub.base).unwrap();
    rt.idle_timeout = Duration::from_millis(300);
    assert_eq!(rt.chat_stream("m", &hello(), |_| {}).await.unwrap_err(), LocalError::Timeout);
}

#[tokio::test]
async fn a_local_tool_call_gets_a_synthesized_id_and_its_result_goes_back_by_name() {
    let first = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"buddy_state\",\"arguments\":{\"q\":\"state\"}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":9,\"eval_count\":2}\n",
    ];
    let second = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"He is fine.\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":20,\"eval_count\":4}\n",
    ];
    let stub = Stub::start(vec![
        Reply::json(200, SHOW_TOOLS),
        Reply::stream("application/x-ndjson", &first),
        Reply::stream("application/x-ndjson", &second),
    ])
    .await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let conversation = hello();

    let (events, on_event) = collector();
    let first_round = driver.round(RoundRequest { messages: &conversation, tools: &tools, choice: ToolChoice::Auto }, 0, &on_event).await.unwrap();

    assert_eq!(first_round.tool_calls.len(), 1);
    assert_eq!(first_round.tool_calls[0].id, "local-1", "the runtime sends no id; the driver synthesizes one");
    assert_eq!(first_round.tool_calls[0].r#type, "function");
    assert_eq!(first_round.tool_calls[0].function.name, "buddy_state");
    assert_eq!(first_round.tool_calls[0].function.arguments, r#"{"q":"state"}"#, "the object arguments become JSON text");
    assert_eq!(first_round.finish_reason.as_deref(), Some("stop"));
    assert_eq!(first_round.generation_id, None, "a local answer has no generation id");
    assert_eq!(first_round.served_model.as_deref(), Some("gemma4:e4b"));
    assert_eq!(
        captured(&events),
        [ModelEvent::Usage { prompt_tokens: 9, completion_tokens: 2, cost_micro_usd: None, round: 0 }],
        "the driver forwards usage with its round and emits no start/finish events"
    );

    let mut with_result = conversation.clone();
    with_result.push(ChatMessage {
        role: "assistant".into(),
        content: first_round.text.clone(),
        tool_calls: first_round.tool_calls.clone(),
        tool_call_id: None,

        images: Vec::new(),
    });
    with_result.push(ChatMessage {
        role: "tool".into(),
        content: "Rex".into(),
        tool_calls: Vec::new(),
        tool_call_id: Some("local-1".into()),
        images: Vec::new(),
    });

    let (second_events, second_on_event) = collector();
    let second_round =
        driver.round(RoundRequest { messages: &with_result, tools: &tools, choice: ToolChoice::Auto }, 1, &second_on_event).await.unwrap();
    assert_eq!(second_round.text, "He is fine.", "the final answer streams");
    assert_eq!(
        captured(&second_events),
        [
            ModelEvent::Delta { text: "He is fine.".into() },
            ModelEvent::Usage { prompt_tokens: 20, completion_tokens: 4, cost_micro_usd: None, round: 1 },
        ]
    );

    let requests = stub.requests();
    assert_eq!(requests.len(), 3, "model details once, then two chat rounds");
    assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("POST", "/api/show"));
    assert_eq!(serde_json::from_slice::<Value>(&requests[0].body).unwrap(), json!({"model": "gemma4:e4b"}));
    let first_body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(first_body["tools"][0]["type"], "function");
    assert_eq!(first_body["tools"][0]["function"]["name"], "buddy_state");
    assert_eq!(first_body["tools"][0]["function"]["parameters"], json!({"type": "object"}));

    let second_body: Value = serde_json::from_slice(&requests[2].body).unwrap();
    let assistant = &second_body["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["content"], "");
    assert_eq!(assistant["tool_calls"][0]["function"]["name"], "buddy_state");
    assert_eq!(assistant["tool_calls"][0]["function"]["arguments"], json!({"q": "state"}), "the arguments go back as an object");
    assert!(assistant["tool_calls"][0].get("id").is_none(), "the local shape carries no id");
    assert_eq!(second_body["messages"][2], json!({"role": "tool", "tool_name": "buddy_state", "content": "Rex"}));
}

#[tokio::test]
async fn a_local_turn_runs_the_tool_and_returns_its_answer() {
    let first = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"buddy_state\",\"arguments\":{\"q\":\"state\"}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let second = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Rex is fine.\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![
        Reply::json(200, SHOW_TOOLS),
        Reply::stream("application/x-ndjson", &first),
        Reply::stream("application/x-ndjson", &second),
    ])
    .await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let registry = ToolRegistry::new(vec![FixedHandler::handler("buddy_state", "Rex")]);
    let (events, on_event) = collector();

    let outcome = run_turn(&mut driver, &registry, &Limits::default(), hello(), &on_event).await.unwrap();

    assert_eq!(outcome, TurnOutcome { rounds: 2, finish_reason: Some("stop".into()) });
    let requests = stub.requests();
    assert_eq!(requests.len(), 3, "details, the tool-call round, the answer round");
    let body: Value = serde_json::from_slice(&requests[2].body).unwrap();
    assert_eq!(body["messages"][1]["tool_calls"][0]["function"]["name"], "buddy_state");
    assert_eq!(
        body["messages"][2],
        json!({"role": "tool", "tool_name": "buddy_state", "content": "Rex"}),
        "the loop's tool message reaches the runtime by the synthesized call's name"
    );
    let text: String = captured(&events)
        .into_iter()
        .filter_map(|event| match event {
            ModelEvent::Delta { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Rex is fine.");
}

#[tokio::test]
async fn a_forbidden_tool_choice_sends_no_tools_and_does_not_ask_for_details() {
    let answer = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &answer)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::None }, 0, &noop).await.unwrap();

    assert_eq!(outcome.text, "woof");
    assert_eq!(driver.last_identification(), (None, Some("gemma4:e4b".into())), "a local round identifies its model and has no generation id");
    assert!(driver.last_accepted(), "the runtime answered the round");
    let requests = stub.requests();
    assert_eq!(requests.len(), 1, "a round that forbids tools sends only the chat, with no details call");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(body.get("tools").is_none());
}

#[tokio::test]
async fn tool_calls_in_any_line_of_the_stream_are_collected() {
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Let me check. \",\"tool_calls\":[{\"function\":{\"name\":\"first\",\"arguments\":{\"n\":1}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"And again.\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"second\",\"arguments\":{}}}]},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::json(200, SHOW_TOOLS), Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 0, &noop).await.unwrap();

    let names: Vec<&str> = outcome.tool_calls.iter().map(|call| call.function.name.as_str()).collect();
    assert_eq!(names, ["first", "second"], "a call on an earlier line and one on the done line are both collected");
    let ids: Vec<&str> = outcome.tool_calls.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(ids, ["local-1", "local-2"]);
    assert_eq!(outcome.text, "Let me check. And again.", "text deltas keep streaming between calls");
}

#[tokio::test]
async fn a_model_without_the_tools_capability_chats_without_tools() {
    let answer = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub =
        Stub::start(vec![Reply::json(200, r#"{"capabilities":["completion","vision"]}"#), Reply::stream("application/x-ndjson", &answer)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let registry = ToolRegistry::new(vec![FixedHandler::handler("buddy_state", "Rex")]);
    let (events, on_event) = collector();

    let outcome = run_turn(&mut driver, &registry, &Limits::default(), hello(), &on_event).await.unwrap();

    assert_eq!(outcome, TurnOutcome { rounds: 1, finish_reason: Some("stop".into()) });
    let requests = stub.requests();
    assert_eq!(requests.len(), 2, "details, then one chat");
    let body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert!(body.get("tools").is_none(), "a model without the capability is sent no tools");
    assert_eq!(body["messages"][0]["content"], "hi");
    let text: String = captured(&events)
        .into_iter()
        .filter_map(|event| match event {
            ModelEvent::Delta { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(text, "woof");
}

#[tokio::test]
async fn unknown_capabilities_mean_no_tools() {
    let answer = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    // The details response has no capabilities field at all.
    let missing = Stub::start(vec![Reply::json(200, r#"{"details":{"family":"gemma"}}"#), Reply::stream("application/x-ndjson", &answer)]).await;
    let rt = LocalRuntime::new(&missing.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 0, &noop).await.unwrap();
    assert_eq!(outcome.text, "woof", "the chat still answers");
    let body: Value = serde_json::from_slice(&missing.requests()[1].body).unwrap();
    assert!(body.get("tools").is_none(), "missing capabilities mean no tools");

    // The details call itself fails.
    let failing = Stub::start(vec![Reply::json(500, r#"{"error":"cannot show the model"}"#), Reply::stream("application/x-ndjson", &answer)]).await;
    let rt = LocalRuntime::new(&failing.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 0, &noop).await.unwrap();
    assert_eq!(outcome.text, "woof", "a failed details call does not stop the answer");
    let body: Value = serde_json::from_slice(&failing.requests()[1].body).unwrap();
    assert!(body.get("tools").is_none(), "a failed details call means no tools");
}

#[tokio::test]
async fn ids_are_numbered_across_rounds_and_details_are_fetched_once() {
    let first = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"one\",\"arguments\":{}}},{\"function\":{\"name\":\"two\",\"arguments\":{}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n",
    ];
    let second = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"name\":\"three\",\"arguments\":{}}}]},\"done\":true}\n",
    ];
    let stub = Stub::start(vec![
        Reply::json(200, SHOW_TOOLS),
        Reply::stream("application/x-ndjson", &first),
        Reply::stream("application/x-ndjson", &second),
    ])
    .await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let first_round = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 0, &noop).await.unwrap();
    let ids: Vec<&str> = first_round.tool_calls.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(ids, ["local-1", "local-2"]);

    let second_round = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 1, &noop).await.unwrap();
    assert_eq!(second_round.tool_calls[0].id, "local-3", "numbering continues across rounds");

    let requests = stub.requests();
    let paths: Vec<&str> = requests.iter().map(|request| request.path.as_str()).collect();
    assert_eq!(paths, ["/api/show", "/api/chat", "/api/chat"], "the capabilities are fetched once per driver");
}

#[tokio::test]
async fn a_malformed_tool_call_does_not_fail_chat_stream() {
    // A runtime can emit a structured call even when no tools were offered. The legacy path
    // never read tool calls, so this must not change its outcome.
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Hi\",\"tool_calls\":[{\"function\":{\"arguments\":{\"n\":1}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut events = Vec::new();

    rt.chat_stream("gemma4:e4b", &hello(), |event| events.push(event)).await.expect("a plain local chat still finishes");

    assert!(events.contains(&ModelEvent::Delta { text: "Hi".into() }));
    assert_eq!(events.last(), Some(&ModelEvent::Finished { reason: "stop".into() }));
}

#[tokio::test]
async fn a_malformed_tool_call_is_a_protocol_error_for_the_driver() {
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"function\":{\"arguments\":{\"n\":1}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::json(200, SHOW_TOOLS), Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let error = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::Auto }, 0, &noop).await.unwrap_err();

    assert!(
        matches!(&error, RoundError::Local(LocalError::Protocol(message)) if message.contains("name")),
        "the driver still rejects a nameless call: {error:?}"
    );
}

#[tokio::test]
async fn a_tool_call_emitted_when_none_were_offered_is_ignored() {
    // The runtime can emit a structured call even though the request sent no tools (choice
    // None here, as on a turn's final round). It must not be executed or returned.
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Hi\",\"tool_calls\":[{\"function\":{\"name\":\"buddy_state\",\"arguments\":{}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\" there\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::None }, 0, &noop).await.unwrap();

    assert_eq!(outcome.text, "Hi there", "the answer still streams");
    assert!(outcome.tool_calls.is_empty(), "an unprompted call is not handed to the loop");
    let body: Value = serde_json::from_slice(&stub.requests()[0].body).unwrap();
    assert!(body.get("tools").is_none(), "and no tools were sent");
    assert!(driver.last_accepted(), "the runtime answered the round");
}

#[tokio::test]
async fn a_malformed_tool_call_when_none_were_offered_does_not_fail_the_chat() {
    // The same line with no name: the lenient path (the pre-T1.7 behaviour for a plain local
    // chat) ignores it instead of failing an answer that never offered tools.
    let lines = [
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Hi\",\"tool_calls\":[{\"function\":{\"arguments\":{\"n\":1}}}]},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\"}\n",
    ];
    let stub = Stub::start(vec![Reply::stream("application/x-ndjson", &lines)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let mut driver = LocalDriver::new(&rt, "gemma4:e4b".into());
    let tools = state_tools();
    let noop = |_: ModelEvent| {};

    let outcome = driver.round(RoundRequest { messages: &hello(), tools: &tools, choice: ToolChoice::None }, 0, &noop).await.unwrap();

    assert_eq!(outcome.text, "Hi", "the chat still answers");
    assert!(outcome.tool_calls.is_empty(), "the malformed call is ignored");
}

#[test]
fn conversion_uses_an_empty_object_for_invalid_arguments_and_keeps_unknown_names_empty() {
    let messages = vec![
        ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() },
        ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            tool_calls: vec![
                ToolCall {
                    id: "local-1".into(),
                    r#type: "function".into(),
                    function: FunctionCall { name: "state".into(), arguments: r#"{"ok":true}"#.into() },
                },
                ToolCall {
                    id: "local-2".into(),
                    r#type: "function".into(),
                    function: FunctionCall { name: "state".into(), arguments: "{not json".into() },
                },
            ],
            tool_call_id: None,
            images: Vec::new(),
        },
        ChatMessage { role: "tool".into(), content: "fine".into(), tool_calls: Vec::new(), tool_call_id: Some("local-1".into()), images: Vec::new() },
        ChatMessage { role: "tool".into(), content: "who".into(), tool_calls: Vec::new(), tool_call_id: Some("absent".into()), images: Vec::new() },
    ];

    let local = to_local_messages(&messages);

    assert_eq!(local[0], json!({"role": "user", "content": "hi"}));
    assert_eq!(local[1]["role"], "assistant");
    assert_eq!(local[1]["content"], "");
    assert_eq!(local[1]["tool_calls"][0], json!({"function": {"name": "state", "arguments": {"ok": true}}}));
    assert_eq!(local[1]["tool_calls"][1]["function"]["arguments"], json!({}), "invalid JSON text becomes an empty object");
    assert_eq!(local[2], json!({"role": "tool", "tool_name": "state", "content": "fine"}), "the result's name is found by its call id");
    assert_eq!(local[3], json!({"role": "tool", "tool_name": "", "content": "who"}), "an unknown id leaves the name empty");
}

#[test]
fn local_messages_carry_inline_images_only_when_present() {
    let messages = vec![
        ChatMessage { role: "user".into(), content: "look".into(), tool_calls: Vec::new(), tool_call_id: None, images: vec!["AAAA".into()] },
        ChatMessage { role: "user".into(), content: "plain".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() },
    ];
    let local = to_local_messages(&messages);
    assert_eq!(local[0], json!({"role": "user", "content": "look", "images": ["AAAA"]}));
    assert_eq!(local[1], json!({"role": "user", "content": "plain"}), "no images key when empty");
}

#[tokio::test]
async fn transcribe_posts_a_wav_multipart_and_returns_the_text() {
    let stub = Stub::start(vec![Reply::json(200, "  سلام دنیا \n")]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    let wav = b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec();
    let text = rt.transcribe("gemma4:e2b", wav.clone()).await.unwrap();
    assert_eq!(text, "سلام دنیا", "the transcript is trimmed");
    let request = &stub.requests()[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/v1/audio/transcriptions");
    let body = request.body_text();
    assert!(body.contains("name=\"model\"") && body.contains("gemma4:e2b"));
    assert!(body.contains("name=\"file\"") && body.contains("filename=\"audio.wav\""));
    assert!(body.contains("name=\"response_format\"") && body.contains("text"));
    assert!(request.body.windows(wav.len()).any(|window| window == wav.as_slice()), "the WAV bytes travel unchanged");
}

#[tokio::test]
async fn transcribe_reports_a_missing_model_and_a_stopped_runtime() {
    let stub = Stub::start(vec![Reply::json(404, r#"{"error":"model not found"}"#)]).await;
    let rt = LocalRuntime::new(&stub.base).unwrap();
    assert_eq!(rt.transcribe("nope", b"RIFF".to_vec()).await.unwrap_err(), LocalError::ModelMissing("nope".into()));
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let rt = LocalRuntime::new(&format!("http://127.0.0.1:{port}")).unwrap();
    assert!(matches!(rt.transcribe("m", b"RIFF".to_vec()).await.unwrap_err(), LocalError::NotRunning(_)));
}
