//! The tool loop against a scripted gateway: what the second request carries (SC-40).

use buddy_ai::{GatewayDriver, Limits, ModelEvent, RoundDriver, RoundRequest, ToolError, ToolHandler, ToolRegistry, ToolSpec, run_turn};
use gateway_models::{ChatMessage, ModelGateway, ModelGatewayConfig, ToolChoice};
use http_stub::{Reply, Stub};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

struct StateTool;

impl ToolHandler for StateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: "buddy_state".into(), description: "Read his own state".into(), parameters: json!({"type": "object", "properties": {}}) }
    }

    fn call<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
        Box::pin(async { Ok("Rex".to_owned()) })
    }
}

fn user(text: &str) -> ChatMessage {
    ChatMessage { role: "user".into(), content: text.into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }
}

/// The round outcome carries what the app's usage record needs: the effective generation id
/// (the header wins over the body id) and the model that actually answered (SC-28).
#[tokio::test]
async fn a_round_outcome_carries_the_generation_id_and_served_model() {
    let headered = [
        "data: {\"id\":\"gen-body\",\"model\":\"vendor/served\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let plain = [
        "data: {\"id\":\"gen-body-2\",\"model\":\"vendor/other\",\"choices\":[{\"delta\":{\"content\":\"yo\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ];
    let stub = Stub::start(vec![
        Reply::stream("text/event-stream", &headered).header("X-Generation-Id", "gen-header"),
        Reply::stream("text/event-stream", &plain),
    ])
    .await;
    let config = ModelGatewayConfig::new(&format!("{}/api/v1", stub.base), "v1", Some("test-token".into())).unwrap();
    let gateway = ModelGateway::new(config).unwrap();
    let mut driver = GatewayDriver::new(Arc::new(gateway), "vendor/asked".into(), 64);
    let messages = [user("hi")];
    let on_event = |_event: ModelEvent| {};

    let first = driver.round(RoundRequest { messages: &messages, tools: &[], choice: ToolChoice::None }, 0, &on_event).await.unwrap();
    assert_eq!(first.generation_id.as_deref(), Some("gen-header"), "the header id wins over the body id");
    assert_eq!(first.served_model.as_deref(), Some("vendor/served"), "the model that answered");
    assert!(driver.last_accepted(), "a 2xx round was accepted");
    assert_eq!(driver.last_identification(), (Some("gen-header".into()), Some("vendor/served".into())), "the driver keeps what the round identified");

    let second = driver.round(RoundRequest { messages: &messages, tools: &[], choice: ToolChoice::None }, 1, &on_event).await.unwrap();
    assert_eq!(second.generation_id.as_deref(), Some("gen-body-2"), "without the header, the first chunk's id is effective");
    assert_eq!(second.served_model.as_deref(), Some("vendor/other"));
    assert!(driver.last_accepted());
    assert_eq!(driver.last_identification(), (Some("gen-body-2".into()), Some("vendor/other".into())));
}

/// A round that fails after the gateway named it keeps the id: an app records a stopped or
/// cut request with it, so the usage row stays pending for the cost check (D-017).
#[tokio::test]
async fn a_failed_round_keeps_the_identification_it_saw() {
    let chunks = ["data: {\"id\":\"gen-body\",\"model\":\"vendor/served\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"];
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks).header("X-Generation-Id", "gen-header").truncated()]).await;
    let config = ModelGatewayConfig::new(&format!("{}/api/v1", stub.base), "v1", Some("test-token".into())).unwrap();
    let gateway = ModelGateway::new(config).unwrap();
    let mut driver = GatewayDriver::new(Arc::new(gateway), "vendor/asked".into(), 64);
    let messages = [user("hi")];
    let on_event = |_event: ModelEvent| {};

    let result = driver.round(RoundRequest { messages: &messages, tools: &[], choice: ToolChoice::None }, 0, &on_event).await;

    assert!(result.is_err(), "the cut stream is an error");
    assert!(driver.last_accepted(), "the gateway answered with a 2xx before the body was cut");
    assert_eq!(
        driver.last_identification(),
        (Some("gen-header".into()), Some("vendor/served".into())),
        "the header id and served model survive the failed round"
    );
}

/// A new round starts unidentified: a round that never reaches the gateway must not be
/// recorded with the previous round's generation id.
#[tokio::test]
async fn a_new_round_starts_unidentified() {
    let chunks = ["data: {\"id\":\"gen-first\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n", "data: [DONE]\n\n"];
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks), Reply::json(500, r#"{"error":{"code":500,"message":"boom"}}"#)]).await;
    let config = ModelGatewayConfig::new(&format!("{}/api/v1", stub.base), "v1", Some("test-token".into())).unwrap();
    let gateway = ModelGateway::new(config).unwrap();
    let mut driver = GatewayDriver::new(Arc::new(gateway), "vendor/asked".into(), 64);
    let messages = [user("hi")];
    let on_event = |_event: ModelEvent| {};

    driver.round(RoundRequest { messages: &messages, tools: &[], choice: ToolChoice::None }, 0, &on_event).await.unwrap();
    assert_eq!(driver.last_identification(), (Some("gen-first".into()), None));

    let second = driver.round(RoundRequest { messages: &messages, tools: &[], choice: ToolChoice::None }, 1, &on_event).await;
    assert!(second.is_err(), "the gateway refused the second request");
    assert_eq!(driver.last_identification(), (None, None), "no inherited id from the first round");
    assert!(!driver.last_accepted(), "a refused request was not accepted");
}

#[tokio::test]
async fn a_remote_turn_sends_tools_the_assistant_message_and_the_tool_result() {
    // Round 1: text, then one whole tool call, then its finish and accounting frames.
    let first = [
        "data: {\"id\":\"gen-1\",\"choices\":[{\"delta\":{\"content\":\"Let me check.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc123\",\"type\":\"function\",\
         \"function\":{\"name\":\"buddy_state\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3,\"total_tokens\":8,\"cost\":0.00012}}\n\n",
        "data: [DONE]\n\n",
    ];
    // Round 2: the answer after the tool result.
    let second = [
        "data: {\"choices\":[{\"delta\":{\"content\":\"He is fine.\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4,\"total_tokens\":13,\"cost\":0.0002}}\n\n",
        "data: [DONE]\n\n",
    ];
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &first), Reply::stream("text/event-stream", &second)]).await;
    let config = ModelGatewayConfig::new(&format!("{}/api/v1", stub.base), "v1", Some("test-token".into())).unwrap();
    let gateway = ModelGateway::new(config).unwrap();
    let mut driver = GatewayDriver::new(Arc::new(gateway), "vendor/model".into(), 256);
    let registry = ToolRegistry::new(vec![Arc::new(StateTool) as Arc<dyn ToolHandler>]);

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let on_event = move |event| sink.lock().unwrap_or_else(|poison| poison.into_inner()).push(event);

    let outcome = run_turn(&mut driver, &registry, &Limits::default(), vec![user("hi")], &on_event).await.unwrap();

    assert_eq!(outcome.rounds, 2);
    assert_eq!(outcome.finish_reason.as_deref(), Some("stop"));

    let requests = stub.requests();
    assert_eq!(requests.len(), 2, "one request per round, no retry");
    let first_body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let second_body: Value = serde_json::from_slice(&requests[1].body).unwrap();
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "buddy_state",
            "description": "Read his own state",
            "parameters": {"type": "object", "properties": {}}
        }
    }]);

    // The first request offers the tool and the conversation as it stood.
    assert_eq!(first_body["model"], "vendor/model");
    assert_eq!(first_body["stream"], true);
    assert_eq!(first_body["max_tokens"], 256);
    assert_eq!(first_body["tools"], tools, "every remote request carries the tools");
    assert_eq!(first_body["tool_choice"], "auto");
    assert_eq!(first_body["messages"], json!([{"role": "user", "content": "hi"}]));

    // The second carries the tools again, the assistant message with its tool call, and the
    // tool result tied to it by `tool_call_id` (SC-40 at the HTTP level).
    assert_eq!(second_body["tools"], tools);
    assert_eq!(second_body["tool_choice"], "auto");
    assert_eq!(
        second_body["messages"],
        json!([
            {"role": "user", "content": "hi"},
            {
                "role": "assistant",
                "content": "Let me check.",
                "tool_calls": [{
                    "id": "call_abc123",
                    "type": "function",
                    "function": {"name": "buddy_state", "arguments": "{}"}
                }]
            },
            {"role": "tool", "content": "Rex", "tool_call_id": "call_abc123"}
        ])
    );

    // The driver forwards each round's usage with its round number, and reports the tool once.
    assert_eq!(
        *events.lock().unwrap(),
        [
            ModelEvent::Delta { text: "Let me check.".into() },
            ModelEvent::Usage { prompt_tokens: 5, completion_tokens: 3, cost_micro_usd: Some(120), round: 0 },
            ModelEvent::ToolUsed { name: "buddy_state".into() },
            ModelEvent::Delta { text: "He is fine.".into() },
            ModelEvent::Usage { prompt_tokens: 9, completion_tokens: 4, cost_micro_usd: Some(200), round: 1 },
        ]
    );
}
