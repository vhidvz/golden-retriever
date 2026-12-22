//! The tool loop: one request round at a time, the model's tool calls run in `index` order,
//! and every round's answer is appended to the conversation until an answer asks for no tool
//! or the last round forbids them (D-018).
//!
//! The loop is read-only in scope: it runs only the tools in its registry, never an action
//! tool. Every tool failure becomes a short JSON error message for the model, never a crash
//! (SC-44). Dropping the turn's future drops the running tool with it, so a stop sends no
//! further request.

use crate::events::{FailureCode, ModelEvent};
use crate::local::LocalError;
use crate::tools::{ToolError, ToolRegistry, ToolSpec, cut_result, error_result, validate_arguments};
use buddy_account::MicroUsd;
use gateway_models::{
    ChatEvent, ChatMessage, ChatRequest, FinishReason, FunctionDefinition, GatewayError, ModelGateway, ToolCall, ToolChoice, ToolDefinition,
};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// What one turn may spend on tools. `max_calls` caps the whole turn, not one round.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Rounds that may ask for tools; one more request follows with tools forbidden.
    pub max_rounds: u32,
    /// Tool executions allowed in the whole turn. Calls beyond it are not run.
    pub max_calls: u32,
    /// How long one tool call may take.
    pub per_call: Duration,
    /// The most bytes one tool result may send back to the model.
    pub max_result_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_rounds: 4, max_calls: 8, per_call: Duration::from_secs(5), max_result_bytes: 8192 }
    }
}

/// One request round, as a driver needs it.
pub struct RoundRequest<'a> {
    pub messages: &'a [ChatMessage],
    pub tools: &'a [ToolSpec],
    pub choice: ToolChoice,
}

/// What one request round returned.
#[derive(Clone, Debug)]
pub struct RoundOutcome {
    /// The text the round streamed, assembled.
    pub text: String,
    /// Complete tool calls in `index` order; empty when the answer asked for none.
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    /// The effective generation id: the `X-Generation-Id` header when present, otherwise the
    /// first chunk's `id`. The app records it to settle the round's cost (D-017).
    pub generation_id: Option<String>,
    /// The model that actually answered: the last non-empty chunk `model`, which a fallback
    /// may have changed from the requested one.
    pub served_model: Option<String>,
}

/// Why a round failed, as either route reports it. Both map to the one interface vocabulary.
#[derive(Debug)]
pub enum RoundError {
    Gateway(GatewayError),
    Local(LocalError),
    /// The app's local spending ceiling refused this round before any request was sent (D-068).
    Ceiling,
}

impl RoundError {
    pub fn failure_code(&self) -> FailureCode {
        match self {
            RoundError::Gateway(error) => FailureCode::from(error),
            RoundError::Local(error) => FailureCode::from(error),
            RoundError::Ceiling => FailureCode::SpendingCeiling,
        }
    }

    /// For a credit refusal: the reservation the balance did not cover, in integer
    /// micro-dollars. `None` for every other failure.
    pub fn required_micro_usd(&self) -> Option<i64> {
        match self {
            RoundError::Gateway(error) => error.required_micro_usd,
            RoundError::Local(_) | RoundError::Ceiling => None,
        }
    }
}

impl From<GatewayError> for RoundError {
    fn from(error: GatewayError) -> Self {
        RoundError::Gateway(error)
    }
}

impl From<LocalError> for RoundError {
    fn from(error: LocalError) -> Self {
        RoundError::Local(error)
    }
}

impl fmt::Display for RoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RoundError::Gateway(error) => error.fmt(formatter),
            RoundError::Local(error) => error.fmt(formatter),
            RoundError::Ceiling => formatter.write_str("refused by the local spending ceiling"),
        }
    }
}

/// One route's way of sending a round: the model gateway, the local runtime.
pub trait RoundDriver: Send {
    fn round<'a>(
        &'a mut self,
        req: RoundRequest<'a>,
        round: u32,
        on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>>;

    /// What the driver last identified: `(generation_id, served_model)`. It is valid after
    /// a round returns, including a round that failed, was cut or was stopped, so an app can
    /// still record a request it must settle later (D-017). A driver with no identifier
    /// answers `(None, None)`.
    fn last_identification(&self) -> (Option<String>, Option<String>) {
        (None, None)
    }

    /// Whether the most recent round's request was accepted for processing: the route
    /// answered with a 2xx, whatever its body then did. A request refused before processing
    /// (SRV-8) is not accepted, and a failure before any answer leaves it false. It stays
    /// valid after a stopped or cut round, which may still be billed.
    fn last_accepted(&self) -> bool {
        false
    }
}

/// How one turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnOutcome {
    /// Requests sent, 1 to `max_rounds + 1`.
    pub rounds: u32,
    pub finish_reason: Option<String>,
}

/// Runs a whole turn: rounds, tools, and the final answer. Returns how many request rounds
/// were sent, or the round's error. A tool failure never ends the turn.
pub async fn run_turn(
    driver: &mut dyn RoundDriver,
    registry: &ToolRegistry,
    limits: &Limits,
    messages: Vec<ChatMessage>,
    on_event: &(dyn Fn(ModelEvent) + Send + Sync),
) -> Result<TurnOutcome, RoundError> {
    let tools = registry.specs();
    let mut messages = messages;
    let mut executed: u32 = 0;
    let mut round: u32 = 0;
    loop {
        // The last allowed request forbids tools, so the person always gets an answer.
        let final_round = round >= limits.max_rounds;
        let choice = if final_round || registry.is_empty() { ToolChoice::None } else { ToolChoice::Auto };
        let outcome = driver.round(RoundRequest { messages: &messages, tools: &tools, choice }, round, on_event).await?;

        if outcome.tool_calls.is_empty() || final_round {
            return Ok(TurnOutcome { rounds: round + 1, finish_reason: outcome.finish_reason });
        }

        // The assistant message keeps its text and its calls; one tool message per call ties
        // the result back by id, in the order the driver returned the calls.
        messages.push(ChatMessage {
            role: "assistant".into(),
            content: outcome.text,
            tool_calls: outcome.tool_calls.clone(),
            tool_call_id: None,
            images: Vec::new(),
        });
        for call in &outcome.tool_calls {
            let content = if executed >= limits.max_calls {
                // Not executed, but answered: the conversation must stay valid.
                error_result("limit_exceeded", None)
            } else {
                let (content, ran) = run_call(call, registry, limits, on_event).await;
                executed += u32::from(ran);
                content
            };
            messages.push(ChatMessage {
                role: "tool".into(),
                content,
                tool_calls: Vec::new(),
                tool_call_id: Some(call.id.clone()),
                images: Vec::new(),
            });
        }
        round += 1;
    }
}

/// Runs one tool call and turns its outcome into the tool message's content. `bool` says
/// whether a handler was reached, which is what the turn's call cap counts.
async fn run_call(call: &ToolCall, registry: &ToolRegistry, limits: &Limits, on_event: &(dyn Fn(ModelEvent) + Send + Sync)) -> (String, bool) {
    let Some(handler) = registry.handler(&call.function.name) else {
        return (error_result("unknown_tool", None), false);
    };
    let spec = handler.spec();
    let args = match validate_arguments(&spec, &call.function.arguments) {
        Ok(args) => args,
        Err(detail) => return (error_result("invalid_arguments", Some(&detail)), false),
    };
    // Consent is not a tool execution: the per-call timeout starts only after it is granted,
    // so a person taking their time is never mistaken for a hung server. The turn's own
    // cancellation still drops this future while it waits.
    if let Err(error) = handler.approve(&args).await {
        return (tool_error_content(error), true);
    }
    match tokio::time::timeout(limits.per_call, handler.call(&args)).await {
        Err(_) => (error_result("timeout", None), true),
        Ok(Err(error)) => (tool_error_content(error), true),
        Ok(Ok(result)) => {
            on_event(ModelEvent::ToolUsed { name: spec.name.to_string() });
            (cut_result(result, limits.max_result_bytes), true)
        }
    }
}

/// The model-facing content for a handler error: one short code and, where the contract
/// allows it, a short detail. Shared by the consent step and the call itself.
fn tool_error_content(error: ToolError) -> String {
    match error {
        ToolError::UnknownTool => error_result("unknown_tool", None),
        ToolError::InvalidArguments(detail) => error_result("invalid_arguments", Some(&detail)),
        ToolError::Timeout => error_result("timeout", None),
        ToolError::Failed(detail) => error_result("failed", Some(&detail)),
    }
}

/// The model gateway's [`RoundDriver`]: one streamed chat round, with the turn's tools.
///
/// The gateway is held in an `Arc` rather than borrowed so a caller can keep one driver
/// alive across the rounds of a turn and replace the gateway between them (a session
/// refresh rebuilds the client with a fresh token), while a stopped round still leaves its
/// last identification and acceptance behind (D-017).
pub struct GatewayDriver {
    pub gateway: Arc<ModelGateway>,
    pub model: String,
    pub max_tokens: u32,
    /// What the current or last round identified. It survives a failed round so the app can
    /// record the generation id of a stopped or cut request (D-017).
    identification: (Option<String>, Option<String>),
    /// Whether the current or last round's request was accepted (a 2xx). It survives a
    /// failed or stopped round for the same reason.
    accepted: bool,
}

impl GatewayDriver {
    pub fn new(gateway: Arc<ModelGateway>, model: String, max_tokens: u32) -> Self {
        GatewayDriver { gateway, model, max_tokens, identification: (None, None), accepted: false }
    }
}

impl RoundDriver for GatewayDriver {
    fn round<'a>(
        &'a mut self,
        req: RoundRequest<'a>,
        round: u32,
        on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
        let gateway = Arc::clone(&self.gateway);
        let model = self.model.clone();
        let max_tokens = self.max_tokens;
        Box::pin(async move {
            let tools: Vec<ToolDefinition> = req
                .tools
                .iter()
                .map(|spec| ToolDefinition {
                    r#type: "function".to_owned(),
                    function: FunctionDefinition {
                        name: spec.name.to_string(),
                        description: Some(spec.description.to_string()),
                        parameters: spec.parameters.clone(),
                    },
                })
                .collect();
            // A turn without tools sends neither key, so a plain answer keeps its shape.
            let has_tools = !tools.is_empty();
            let request = ChatRequest {
                model,
                messages: req.messages.to_vec(),
                max_tokens: Some(max_tokens),
                temperature: None,
                tools: has_tools.then_some(tools),
                tool_choice: has_tools.then_some(req.choice),
            };
            let mut text = String::new();
            // Every round starts unidentified and unaccepted: a stopped second round must
            // never inherit the first round's generation id or acceptance.
            self.identification = (None, None);
            self.accepted = false;
            // The effective id, the served model and the acceptance are written to the
            // driver as the stream reports them, not after it ends: a round that is stopped
            // or dropped mid-answer must still leave them behind (D-017).
            let identification = &mut self.identification;
            let accepted = &mut self.accepted;
            let result = gateway
                .chat_stream(&request, |event| match event {
                    ChatEvent::Started { generation_id } => {
                        // `Started` is emitted only after a 2xx response, so the request
                        // was accepted for processing whatever its body does next (SRV-8).
                        *accepted = true;
                        if generation_id.is_some() {
                            identification.0 = generation_id;
                        }
                    }
                    ChatEvent::Identified { generation_id, model } => {
                        if generation_id.is_some() {
                            identification.0 = generation_id;
                        }
                        if model.is_some() {
                            identification.1 = model;
                        }
                    }
                    ChatEvent::Delta { text: delta } => {
                        text.push_str(&delta);
                        on_event(ModelEvent::Delta { text: delta });
                    }
                    ChatEvent::Usage { usage } => on_event(ModelEvent::Usage {
                        prompt_tokens: usage.prompt_tokens,
                        completion_tokens: usage.completion_tokens,
                        cost_micro_usd: usage.cost.and_then(MicroUsd::from_usd).map(|cost| cost.0),
                        round,
                    }),
                })
                .await;
            let outcome = result.map_err(RoundError::Gateway)?;
            // A completed round reports the effective generation id and the last non-empty
            // served model (a fallback may have changed it); keep those for the app.
            self.identification = (outcome.generation_id.clone(), outcome.served_model.clone());
            self.accepted = true;
            Ok(RoundOutcome {
                text,
                tool_calls: outcome.tool_calls,
                finish_reason: outcome.finish_reason.map(finish_reason_text),
                generation_id: outcome.generation_id,
                served_model: outcome.served_model,
            })
        })
    }

    fn last_identification(&self) -> (Option<String>, Option<String>) {
        self.identification.clone()
    }

    fn last_accepted(&self) -> bool {
        self.accepted
    }
}

fn finish_reason_text(reason: FinishReason) -> String {
    match reason {
        FinishReason::Stop => "stop".to_owned(),
        FinishReason::Length => "length".to_owned(),
        FinishReason::ToolCalls => "tool_calls".to_owned(),
        FinishReason::ContentFilter => "content_filter".to_owned(),
        FinishReason::Other(other) => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{CUT_MARKER, ToolHandler};
    use serde_json::{Map, Value, json};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    type CallFuture = Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send>>;

    /// Collects the events a turn sends, so tests can assert on the whole sequence.
    fn collector() -> (Arc<Mutex<Vec<ModelEvent>>>, impl Fn(ModelEvent) + Send + Sync) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        (events, move |event| sink.lock().unwrap_or_else(|poison| poison.into_inner()).push(event))
    }

    fn user(text: &str) -> Vec<ChatMessage> {
        vec![ChatMessage { role: "user".into(), content: text.into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }]
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            r#type: "function".into(),
            function: gateway_models::FunctionCall { name: name.into(), arguments: arguments.into() },
        }
    }

    fn round(text: &str, calls: Vec<ToolCall>) -> RoundOutcome {
        RoundOutcome { text: text.into(), tool_calls: calls, finish_reason: Some("stop".into()), generation_id: None, served_model: None }
    }

    fn tool_call_round(calls: Vec<ToolCall>) -> RoundOutcome {
        RoundOutcome { text: String::new(), tool_calls: calls, finish_reason: Some("tool_calls".into()), generation_id: None, served_model: None }
    }

    fn spec(name: &'static str, parameters: Value) -> ToolSpec {
        ToolSpec { name: name.into(), description: "a test tool".into(), parameters }
    }

    /// A handler whose behavior is a closure, recording every argument map it received.
    struct FnHandler {
        spec: ToolSpec,
        calls: Mutex<Vec<Map<String, Value>>>,
        behavior: Box<dyn Fn() -> CallFuture + Send + Sync>,
    }

    impl FnHandler {
        fn new(spec: ToolSpec, behavior: impl Fn() -> CallFuture + Send + Sync + 'static) -> Arc<FnHandler> {
            Arc::new(FnHandler { spec, calls: Mutex::new(Vec::new()), behavior: Box::new(behavior) })
        }

        fn calls(&self) -> Vec<Map<String, Value>> {
            self.calls.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
        }
    }

    impl ToolHandler for FnHandler {
        fn spec(&self) -> ToolSpec {
            self.spec.clone()
        }

        fn call<'a>(&'a self, args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
            self.calls.lock().unwrap_or_else(|poison| poison.into_inner()).push(args.clone());
            (self.behavior)()
        }
    }

    fn as_handler(handler: &Arc<FnHandler>) -> Arc<dyn ToolHandler> {
        Arc::clone(handler) as Arc<dyn ToolHandler>
    }

    /// A handler that enters its call, then waits forever; it counts its own drop so a test
    /// can tell an inline call from a detached task.
    struct DropGuard(Arc<AtomicUsize>);

    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn blocking_handler(spec: ToolSpec) -> (Arc<FnHandler>, Arc<Notify>, Arc<AtomicUsize>) {
        let entered = Arc::new(Notify::new());
        let dropped = Arc::new(AtomicUsize::new(0));
        let handler = {
            let entered = Arc::clone(&entered);
            let dropped = Arc::clone(&dropped);
            FnHandler::new(spec, move || {
                let entered = Arc::clone(&entered);
                let dropped = Arc::clone(&dropped);
                Box::pin(async move {
                    let _guard = DropGuard(dropped);
                    entered.notify_one();
                    std::future::pending::<Result<String, ToolError>>().await
                })
            })
        };
        (handler, entered, dropped)
    }

    struct SeenRound {
        round: u32,
        choice: ToolChoice,
        tools: Vec<ToolSpec>,
        messages: Vec<ChatMessage>,
    }

    /// A driver that replays one scripted outcome per request and records what it was sent.
    struct FakeDriver {
        script: VecDeque<RoundOutcome>,
        seen: Vec<SeenRound>,
    }

    impl FakeDriver {
        fn new(script: Vec<RoundOutcome>) -> FakeDriver {
            FakeDriver { script: script.into(), seen: Vec::new() }
        }

        fn rounds(&self) -> usize {
            self.seen.len()
        }
    }

    impl RoundDriver for FakeDriver {
        fn round<'a>(
            &'a mut self,
            req: RoundRequest<'a>,
            round: u32,
            on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
        ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
            self.seen.push(SeenRound { round, choice: req.choice.clone(), tools: req.tools.to_vec(), messages: req.messages.to_vec() });
            let outcome = self.script.pop_front().unwrap_or_else(round_outcome_stop);
            Box::pin(async move {
                if !outcome.text.is_empty() {
                    on_event(ModelEvent::Delta { text: outcome.text.clone() });
                }
                Ok(outcome)
            })
        }
    }

    fn round_outcome_stop() -> RoundOutcome {
        RoundOutcome { text: "done".into(), tool_calls: Vec::new(), finish_reason: Some("stop".into()), generation_id: None, served_model: None }
    }

    /// The contents of the `role: "tool"` messages of one recorded request, in order.
    fn tool_contents(seen: &SeenRound) -> Vec<String> {
        seen.messages.iter().filter(|message| message.role == "tool").map(|message| message.content.clone()).collect()
    }

    /// The `tool_call_id`s of the `role: "tool"` messages of one recorded request, in order.
    fn tool_ids(seen: &SeenRound) -> Vec<String> {
        seen.messages.iter().filter_map(|message| message.tool_call_id.clone()).collect()
    }

    #[tokio::test]
    async fn a_turn_without_tool_calls_is_one_round() {
        let (events, on_event) = collector();
        let mut driver = FakeDriver::new(vec![round("woof", Vec::new())]);

        let outcome = run_turn(&mut driver, &ToolRegistry::default(), &Limits::default(), user("hi"), &on_event).await.unwrap();

        assert_eq!(outcome, TurnOutcome { rounds: 1, finish_reason: Some("stop".into()) });
        assert_eq!(driver.rounds(), 1, "no tools, one request");
        assert!(driver.seen[0].tools.is_empty());
        assert_eq!(driver.seen[0].messages.len(), 1, "the conversation was sent unchanged");
        assert_eq!(driver.seen[0].round, 0);
        assert_eq!(*events.lock().unwrap(), [ModelEvent::Delta { text: "woof".into() }]);
    }

    #[tokio::test]
    async fn a_tool_call_runs_and_its_result_goes_back_with_its_id() {
        let tool = FnHandler::new(spec("buddy_state", json!({"type": "object"})), || Box::pin(async { Ok("Rex".to_owned()) }));
        let registry = ToolRegistry::new(vec![as_handler(&tool)]);
        let requested = call("call_abc123", "buddy_state", "{}");
        let mut driver = FakeDriver::new(vec![round("Let me check.", vec![requested.clone()]), round("He is fine.", Vec::new())]);
        let (events, on_event) = collector();

        let outcome = run_turn(&mut driver, &registry, &Limits::default(), user("hi"), &on_event).await.unwrap();

        assert_eq!(outcome, TurnOutcome { rounds: 2, finish_reason: Some("stop".into()) });
        assert_eq!(tool.calls().len(), 1);
        assert!(tool.calls()[0].is_empty(), "the arguments reached the tool as the model sent them");

        // The second request carries the conversation: the assistant message with its call,
        // then one tool message with the result and the call's id (SC-40).
        let second = &driver.seen[1];
        assert_eq!(second.messages.len(), 3);
        let assistant = &second.messages[1];
        assert_eq!(assistant.role, "assistant");
        assert_eq!(assistant.content, "Let me check.", "the assistant message keeps its text");
        assert_eq!(assistant.tool_calls, vec![requested]);
        let result = &second.messages[2];
        assert_eq!(result.role, "tool");
        assert_eq!(result.tool_call_id.as_deref(), Some("call_abc123"));
        assert_eq!(result.content, "Rex");
        assert_eq!(second.choice, ToolChoice::Auto);
        assert_eq!(second.tools, vec![spec("buddy_state", json!({"type": "object"}))], "the tools are offered on every round");

        assert_eq!(
            *events.lock().unwrap(),
            [
                ModelEvent::Delta { text: "Let me check.".into() },
                ModelEvent::ToolUsed { name: "buddy_state".into() },
                ModelEvent::Delta { text: "He is fine.".into() },
            ]
        );
    }

    #[tokio::test]
    async fn calls_run_in_index_order() {
        let tool = FnHandler::new(spec("step", json!({"type": "object", "properties": {"n": {"type": "integer"}}})), || {
            Box::pin(async { Ok("ok".to_owned()) })
        });
        let calls: Vec<ToolCall> = (0..3).map(|index| call(&format!("call_{index}"), "step", &format!("{{\"n\":{index}}}"))).collect();
        let mut driver = FakeDriver::new(vec![tool_call_round(calls), round("done", Vec::new())]);
        let (_, on_event) = collector();

        run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("hi"), &on_event).await.unwrap();

        let order: Vec<i64> = tool.calls().iter().map(|args| args["n"].as_i64().unwrap()).collect();
        assert_eq!(order, [0, 1, 2], "tools run in the order the driver returned the calls");
        assert_eq!(tool_ids(&driver.seen[1]), ["call_0", "call_1", "call_2"], "and their messages keep that order");
    }

    #[tokio::test]
    async fn after_four_tool_rounds_the_last_round_forbids_tools() {
        let tool = FnHandler::new(spec("tool", json!({"type": "object"})), || Box::pin(async { Ok("again".to_owned()) }));
        let script: Vec<RoundOutcome> = (0..5).map(|index| tool_call_round(vec![call(&format!("call_{index}"), "tool", "{}")])).collect();
        let mut driver = FakeDriver::new(script);
        let (_, on_event) = collector();

        let outcome = run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("hi"), &on_event).await.unwrap();

        assert_eq!(driver.rounds(), 5, "four tool rounds and one last request, never a sixth (SC-43)");
        assert_eq!(outcome.rounds, 5);
        let choices: Vec<&ToolChoice> = driver.seen.iter().map(|seen| &seen.choice).collect();
        assert_eq!(
            choices,
            [&ToolChoice::Auto, &ToolChoice::Auto, &ToolChoice::Auto, &ToolChoice::Auto, &ToolChoice::None],
            "the last round forbids tools so the person always gets an answer"
        );
        assert_eq!(tool.calls().len(), 4, "the forbidden round's call is not run");
    }

    #[tokio::test]
    async fn unknown_tools_bad_json_and_missing_keys_become_error_results() {
        let parameters = json!({
            "type": "object",
            "properties": {"q": {"type": "string"}, "count": {"type": "integer"}},
            "required": ["q"]
        });
        let tool = FnHandler::new(spec("buddy_state", parameters), || Box::pin(async { Ok("ok".to_owned()) }));
        let calls = vec![
            call("c_unknown", "no_such_tool", "{}"),
            call("c_bad_json", "buddy_state", "{not json"),
            call("c_missing", "buddy_state", "{\"count\": 2}"),
            call("c_wrong_type", "buddy_state", "{\"q\": 5}"),
            call("c_ok", "buddy_state", "{\"q\": \"salam\", \"count\": 2, \"extra\": true}"),
        ];
        let mut driver = FakeDriver::new(vec![tool_call_round(calls), round("done", Vec::new())]);
        let (events, on_event) = collector();

        run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("hi"), &on_event).await.unwrap();

        let contents = tool_contents(&driver.seen[1]);
        assert_eq!(contents.len(), 5);
        assert_eq!(contents[0], r#"{"error":"unknown_tool"}"#);
        for (index, expected) in [(1, "JSON"), (2, "q"), (3, "q")] {
            let error: Value = serde_json::from_str(&contents[index]).unwrap();
            assert_eq!(error["error"], "invalid_arguments", "call {index}: {}", contents[index]);
            let detail = error["detail"].as_str().expect("a short detail");
            assert!(detail.contains(expected), "call {index} detail names the problem: {detail}");
        }
        assert_eq!(contents[4], "ok", "a valid call still runs; extra keys are allowed");

        assert_eq!(tool.calls().len(), 1, "unknown and invalid calls never reach the tool");
        let used: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                ModelEvent::ToolUsed { name } => Some(name.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(used, ["buddy_state"], "only the executed call reports a tool use");
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_consent_is_not_cut_by_the_per_call_timeout() {
        struct NeedsConsent;
        impl ToolHandler for NeedsConsent {
            fn spec(&self) -> ToolSpec {
                spec("gated", json!({"type": "object"}))
            }
            fn approve<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok(())
                })
            }
            fn call<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
                Box::pin(async { Ok("ran".to_owned()) })
            }
        }
        let limits = Limits { per_call: Duration::from_millis(10), ..Limits::default() };
        let mut driver = FakeDriver::new(vec![tool_call_round(vec![call("c_gated", "gated", "{}")]), round("done", Vec::new())]);
        let (_, on_event) = collector();
        let registry = ToolRegistry::new(vec![Arc::new(NeedsConsent) as Arc<dyn ToolHandler>]);
        run_turn(&mut driver, &registry, &limits, user("hi"), &on_event).await.unwrap();
        assert_eq!(tool_contents(&driver.seen[1])[0], "ran", "the person's answer is not a hung tool call");
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_tool_times_out_after_five_seconds() {
        let tool = FnHandler::new(spec("slow", json!({"type": "object"})), || {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(6)).await;
                Ok("too late".to_owned())
            })
        });
        let mut driver = FakeDriver::new(vec![tool_call_round(vec![call("c_slow", "slow", "{}")]), round("done", Vec::new())]);
        let (events, on_event) = collector();
        let started = tokio::time::Instant::now();

        run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("hi"), &on_event).await.unwrap();

        let elapsed = started.elapsed();
        assert_eq!(tool_contents(&driver.seen[1])[0], r#"{"error":"timeout"}"#);
        assert!(elapsed >= Duration::from_secs(5), "the tool ran for its full limit: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(6), "and was cut at five seconds, not six: {elapsed:?}");
        assert!(
            !events.lock().unwrap().iter().any(|event| matches!(event, ModelEvent::ToolUsed { .. })),
            "a timed-out call produced no result to report"
        );
    }

    #[tokio::test]
    async fn results_over_8_kib_are_cut_on_a_character_boundary() {
        let full = "سگِ من ".repeat(1_000);
        assert!(full.len() > Limits::default().max_result_bytes, "the fixture exceeds the limit");
        let tool = {
            let full = full.clone();
            FnHandler::new(spec("big", json!({"type": "object"})), move || {
                let full = full.clone();
                Box::pin(async move { Ok(full) })
            })
        };
        let mut driver = FakeDriver::new(vec![tool_call_round(vec![call("c_big", "big", "{}")]), round("done", Vec::new())]);
        let (_, on_event) = collector();

        run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("hi"), &on_event).await.unwrap();

        let content = tool_contents(&driver.seen[1])[0].clone();
        assert!(content.ends_with("[cut]"), "a cut result is marked");
        assert!(content.len() <= 8192, "the result fits the budget: {} bytes", content.len());
        let kept = content.strip_suffix(CUT_MARKER).expect("the marker is exactly the suffix");
        assert!(full.starts_with(kept), "the kept prefix never splits a character");
        assert!(kept.len() <= 8192 - CUT_MARKER.len());
        assert!(kept.len() > 8192 - CUT_MARKER.len() - 12, "the cut is as late as a character boundary allows: {} bytes", kept.len());
    }

    #[tokio::test]
    async fn persian_arguments_reach_the_tool_unchanged() {
        let arguments = r#"{"q":"میخواهم كتاب را بخوانم","other":"ميخواهم کتاب"}"#;
        let tool = FnHandler::new(spec("echo", json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]})), || {
            Box::pin(async { Ok("ok".to_owned()) })
        });
        let mut driver = FakeDriver::new(vec![tool_call_round(vec![call("c_fa", "echo", arguments)]), round("done", Vec::new())]);
        let (_, on_event) = collector();

        run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &Limits::default(), user("سلام"), &on_event).await.unwrap();

        let received = &tool.calls()[0];
        assert_eq!(received["q"].as_str(), Some("میخواهم كتاب را بخوانم"), "Arabic yeh and kaf arrive byte for byte");
        assert_eq!(received["other"].as_str(), Some("ميخواهم کتاب"), "Persian yeh and kaf arrive byte for byte");
        assert_eq!(driver.seen[1].messages[1].tool_calls[0].function.arguments, arguments, "the assistant message echoes the arguments unchanged");
    }

    #[tokio::test]
    async fn stop_during_a_tool_sends_no_further_round() {
        let (tool, entered, dropped) = blocking_handler(spec("block", json!({"type": "object"})));
        let registry = ToolRegistry::new(vec![as_handler(&tool)]);
        let mut driver = FakeDriver::new(vec![tool_call_round(vec![call("c_block", "block", "{}")]), round("never sent", Vec::new())]);
        let (_, on_event) = collector();
        let limits = Limits::default();
        let mut turn = Box::pin(run_turn(&mut driver, &registry, &limits, user("hi"), &on_event));

        tokio::select! {
            () = entered.notified() => {}
            outcome = &mut turn => panic!("the turn ended before the tool was stopped: {outcome:?}"),
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 0, "the tool is still running");
        drop(turn);
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(25)).await;

        assert_eq!(dropped.load(Ordering::SeqCst), 1, "the tool future was dropped with the turn, not detached");
        assert_eq!(driver.rounds(), 1, "a stop during a tool sends no further round");
    }

    #[tokio::test]
    async fn calls_beyond_the_turn_limit_are_not_executed_and_return_an_error() {
        let tool = FnHandler::new(spec("count", json!({"type": "object"})), || Box::pin(async { Ok("ran".to_owned()) }));
        let mut driver = FakeDriver::new(vec![
            tool_call_round(vec![call("c_0", "count", "{}"), call("c_1", "count", "{}")]),
            tool_call_round(vec![call("c_2", "count", "{}"), call("c_3", "count", "{}")]),
            round("done", Vec::new()),
        ]);
        let limits = Limits { max_calls: 3, ..Limits::default() };
        let (events, on_event) = collector();

        let outcome = run_turn(&mut driver, &ToolRegistry::new(vec![as_handler(&tool)]), &limits, user("hi"), &on_event).await.unwrap();

        assert_eq!(outcome.rounds, 3);
        assert_eq!(tool.calls().len(), 3, "the turn cap holds across rounds");
        assert_eq!(
            tool_contents(&driver.seen[2]),
            ["ran", "ran", "ran", r#"{"error":"limit_exceeded"}"#],
            "a call beyond the cap is still answered, so the conversation stays valid"
        );
        assert_eq!(tool_ids(&driver.seen[2]), ["c_0", "c_1", "c_2", "c_3"]);
        let used = events.lock().unwrap().iter().filter(|event| matches!(event, ModelEvent::ToolUsed { .. })).count();
        assert_eq!(used, 3, "ToolUsed is emitted only for executed calls");
    }
}
