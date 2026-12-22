//! Other applications' MCP tools, as the model's registry sees them.
//!
//! A tool is offered when the person allowed it or chose Ask; Deny is never offered. The
//! description and schema are the server's own words, passed to the model as untrusted data. A
//! call runs through the same `buddy-ai` tool loop as `buddy_state`, so the D-018 caps apply
//! unchanged (T9.3).
//!
//! Three live checks guard every call, because a turn snapshots the registry when it starts:
//! the host is asked again whether the tool is still permitted (a revocation during the turn
//! wins); an Ask tool, and every destructive or unannotated tool, waits for the person's
//! approval of the shown arguments before the server is called (FR-MCP-3); and the server's
//! cancellation generation is watched so a disabled server or a revoked tool stops an
//! in-flight call or a waiting approval.

use crate::log::warning;
use buddy_ai::{ToolError, ToolHandler, ToolSpec};
use buddy_mcp::{McpClient, Permission, ServerConfig, StepUpRequest, ToolInfo};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::watch;

/// Records an outcome for the Connected apps page; never the arguments or the output.
pub type Recorder = Arc<dyn Fn(&str, &str, &'static str) + Send + Sync>;

/// The live permission of one tool, asked of the host rather than the turn's snapshot, so a
/// revocation reaches a running turn.
pub type PermissionOf = Arc<dyn Fn(&str, &str) -> Permission + Send + Sync>;

/// What the person is shown before one approval-gated call runs: the server, the tool, its
/// own description (untrusted data), the arguments the model is about to send, and whether
/// the server marked it destructive.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalAsk {
    pub server: String,
    pub tool: String,
    pub description: Option<String>,
    pub arguments: Value,
    pub destructive: bool,
}

/// Asks the person and resolves true only on an explicit approval. The host installs it.
pub type Approver = Arc<dyn Fn(ApprovalAsk) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Carries a tool call's scope upgrade challenge back to the host for the next Connect.
pub type StepUp = Arc<dyn Fn(&str, StepUpRequest) + Send + Sync>;

/// What an offered tool borrows from the host: the live permission, the approval channel, the
/// server's cancellation generation, and the call log.
#[derive(Clone)]
pub struct Live {
    pub permission: PermissionOf,
    pub approver: Option<Approver>,
    pub cancel: watch::Receiver<u64>,
    pub recorder: Option<Recorder>,
    pub step_up: Option<StepUp>,
}

/// One tool of one server.
pub struct McpTool {
    server: String,
    tool: ToolInfo,
    client: Arc<McpClient>,
    live: Live,
}

impl McpTool {
    pub fn new(server: &str, tool: ToolInfo, client: Arc<McpClient>, live: Live) -> McpTool {
        McpTool { server: server.to_string(), tool, client, live }
    }

    fn permission(&self) -> Permission {
        (self.live.permission)(&self.server, &self.tool.name)
    }

    fn record(&self, outcome: &'static str) {
        if let Some(recorder) = &self.live.recorder {
            recorder(&self.server, &self.tool.name, outcome);
        }
    }
}

/// The model's function name; the providers accept only their own character set.
fn wire_name(server: &str, tool: &str) -> String {
    buddy_mcp::tools::wire_name(server, tool)
}

impl ToolHandler for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: wire_name(&self.server, &self.tool.name).into(),
            description: self.tool.description.clone().unwrap_or_else(|| format!("A tool from the {} server.", self.server)).into(),
            parameters: self.tool.input_schema.clone(),
        }
    }

    fn approve<'a>(&'a self, args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let permission = self.permission();
            if permission == Permission::Deny {
                self.record("blocked");
                return Err(ToolError::Failed("denied".into()));
            }
            // Ask always asks. An Allowed tool still confirms every call when the server
            // marked it destructive or left the annotations off; annotations never grant.
            if permission == Permission::Ask || self.tool.destructive {
                let Some(approver) = &self.live.approver else {
                    // No page can ask: fail closed rather than run an unapproved call.
                    self.record("blocked");
                    return Err(ToolError::Failed("denied".into()));
                };
                let ask = ApprovalAsk {
                    server: self.server.clone(),
                    tool: self.tool.name.clone(),
                    description: self.tool.description.clone(),
                    arguments: Value::Object(args.clone()),
                    destructive: self.tool.destructive,
                };
                let mut cancel = self.live.cancel.clone();
                let generation = *cancel.borrow();
                let result = tokio::select! {
                    biased;
                    _ = cancel.wait_for(|current| *current != generation) => Err(ToolError::Failed("cancelled".into())),
                    allowed = approver(ask) => if allowed { Ok(()) } else { Err(ToolError::Failed("denied".into())) },
                };
                if let Err(error) = &result {
                    let outcome = match error {
                        ToolError::Failed(code) if code == "cancelled" && self.permission() == Permission::Deny => "blocked",
                        ToolError::Failed(code) if code == "cancelled" => "stopped",
                        _ => "denied",
                    };
                    self.record(outcome);
                }
                return result;
            }
            Ok(())
        })
    }

    fn call<'a>(&'a self, args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            if self.permission() == Permission::Deny {
                self.record("blocked");
                return Err(ToolError::Failed("denied".into()));
            }
            // The guard records a hang: the tool loop cuts the future at D-018's per-call
            // timeout, and without this line that cut would leave no trace in the call log.
            let mut pending = Pending { recorder: self.live.recorder.as_ref(), server: &self.server, tool: &self.tool.name, done: false };
            let mut cancel = self.live.cancel.clone();
            let generation = *cancel.borrow();
            let call = self.client.call_tool(&self.tool.name, args.clone());
            let result = tokio::select! {
                biased;
                _ = cancel.wait_for(|current| *current != generation) => Err(ToolError::Failed("cancelled".into())),
                result = call => match result {
                    Ok(call) if call.is_error => Err(ToolError::Failed(call.text)),
                    Ok(call) => Ok(call.text),
                    Err(failure) => {
                        // The server's own words stay in the log; the model gets a short shape of
                        // the failure. `timeout` keeps its own variant for the loop.
                        warning!("MCP {} {}: {}: {}", self.server, self.tool.name, failure.code, failure.detail);
                        if failure.code == "timeout" { Err(ToolError::Timeout) } else { Err(ToolError::Failed(failure.code.to_string())) }
                    }
                },
            };
            if let Some(request) = self.client.take_step_up()
                && let Some(step_up) = &self.live.step_up
            {
                step_up(&self.server, request);
            }
            pending.done = true;
            if let Some(recorder) = &self.live.recorder {
                let outcome = match &result {
                    Ok(_) => "done",
                    Err(ToolError::Timeout) => "timed out",
                    Err(ToolError::Failed(code)) if code == "cancelled" && self.permission() == Permission::Deny => "blocked",
                    Err(ToolError::Failed(code)) if code == "cancelled" => "stopped",
                    Err(ToolError::Failed(code)) if code == "unreachable" => "unreachable",
                    Err(ToolError::Failed(code)) if code == "unauthorized" => "unauthorized",
                    Err(_) => "failed",
                };
                recorder(&self.server, &self.tool.name, outcome);
            }
            result
        })
    }
}

/// Records `timed out` if the call is dropped before it answers, so a hung server is visible in
/// the call log; the final outcome is recorded once when the call settles.
struct Pending<'a> {
    recorder: Option<&'a Recorder>,
    server: &'a str,
    tool: &'a str,
    done: bool,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.done
            && let Some(recorder) = self.recorder
        {
            recorder(self.server, self.tool, "timed out");
        }
    }
}

/// The handlers a server contributes: tools whose permission is **Allow** or **Ask**. An Ask
/// tool is offered and waits for the person's approval of each call (with its arguments)
/// before the server sees it; `Deny` is final and the tool is not offered. A tool whose wire
/// name another one already took is not offered, so the model always calls one tool.
pub fn allowed_tools(server: &ServerConfig, client: Arc<McpClient>, tools: &[ToolInfo], live: Live) -> Vec<Arc<dyn ToolHandler>> {
    let mut wire_names = BTreeSet::new();
    let mut offered: Vec<Arc<dyn ToolHandler>> = Vec::new();
    for tool in tools {
        if !matches!(server.tools.get(&tool.name), Some(Permission::Allow | Permission::Ask)) {
            continue;
        }
        let name = wire_name(&server.name, &tool.name);
        if !wire_names.insert(name.clone()) {
            warning!("MCP {}: two tools share the model name {name}; the second is not offered", server.name);
            continue;
        }
        offered.push(Arc::new(McpTool::new(&server.name, tool.clone(), Arc::clone(&client), live.clone())) as Arc<dyn ToolHandler>);
    }
    offered
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_ai::{Limits, RoundDriver, RoundError, RoundOutcome, run_turn};
    use gateway_models::ChatMessage;
    use gateway_models::{FunctionCall, ToolCall};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn fixture() -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("crates")
            .join("buddy-mcp")
            .join("tests")
            .join("fixtures")
            .join("mcp-server.mjs");
        path.to_string_lossy().into_owned()
    }

    async fn client() -> Arc<McpClient> {
        Arc::new(McpClient::connect_stdio("test", "node", &[fixture(), "modern".into()], &BTreeMap::new()).await.expect("the test server"))
    }

    fn server(permissions: &[(&str, Permission)]) -> ServerConfig {
        let mut tools = BTreeMap::new();
        for (name, permission) in permissions {
            tools.insert((*name).to_string(), *permission);
        }
        ServerConfig {
            name: "test".into(),
            enabled: true,
            transport: buddy_mcp::Transport::Stdio { command: "node".into(), args: vec![fixture(), "modern".into()], env: BTreeMap::new() },
            tools,
        }
    }

    /// A live view whose permission never changes; the sender is returned so the cancellation
    /// generation stays open, as the host keeps it for a connected server.
    fn live(permission: Permission) -> (Live, watch::Sender<u64>) {
        let (sender, receiver) = watch::channel(0u64);
        (Live { permission: Arc::new(move |_, _| permission), approver: None, cancel: receiver, recorder: None, step_up: None }, sender)
    }

    /// One scripted turn: the first round asks for `call`, the second answers.
    struct Script {
        call: Option<ToolCall>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl RoundDriver for Script {
        fn round<'a>(
            &'a mut self,
            request: buddy_ai::RoundRequest<'a>,
            _round: u32,
            _on_event: &'a (dyn Fn(buddy_ai::ModelEvent) + Send + Sync),
        ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
            let seen = Arc::clone(&self.seen);
            let tool_messages: Vec<String> =
                request.messages.iter().filter(|message| message.role == "tool").map(|message| message.content.clone()).collect();
            let call = self.call.take();
            Box::pin(async move {
                seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).extend(tool_messages);
                Ok(RoundOutcome {
                    text: if call.is_some() { String::new() } else { "done".into() },
                    tool_calls: call.into_iter().collect(),
                    finish_reason: None,
                    generation_id: None,
                    served_model: None,
                })
            })
        }
    }

    async fn run_turn_with(call: ToolCall, registry: buddy_ai::ToolRegistry) -> (Vec<String>, Vec<buddy_ai::ModelEvent>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut driver = Script { call: Some(call), seen: Arc::clone(&seen) };
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let on_event = move |event| sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(event);
        run_turn(
            &mut driver,
            &registry,
            &Limits::default(),
            vec![ChatMessage { role: "user".into(), content: "go".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }],
            &on_event,
        )
        .await
        .expect("the scripted turn");
        let seen = seen.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let events = events.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        (seen, events)
    }

    fn call(server: &str, tool: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: "call-1".into(),
            function: FunctionCall { name: wire_name(server, tool), arguments: arguments.to_string() },
            r#type: "function".into(),
        }
    }

    #[tokio::test]
    async fn an_mcp_tool_joins_the_registry_with_the_caps() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (live, _signal) = live(Permission::Allow);
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Allow)]), Arc::clone(&client), &tools, live));
        let specs = registry.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "mcp_test_echo", "the model sees a provider-safe name");

        let (seen, events) = run_turn_with(call("test", "echo", json!({ "text": "hi" })), registry).await;
        assert_eq!(seen, ["echo: hi"], "the tool message the model receives");
        assert!(events.iter().any(|event| matches!(event, buddy_ai::ModelEvent::ToolUsed { name } if name == "mcp_test_echo")));
    }

    #[tokio::test]
    async fn a_denied_tool_is_never_sent() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (live, _signal) = live(Permission::Allow);
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Deny)]), Arc::clone(&client), &tools, live));
        assert!(registry.specs().is_empty(), "a denied tool is not offered");

        let (seen, _) = run_turn_with(call("test", "echo", json!({ "text": "hi" })), registry).await;
        assert!(seen.len() == 1 && seen[0].contains("unknown_tool"), "the model hears the tool is unknown: {seen:?}");
    }

    #[tokio::test]
    async fn a_tool_revoked_mid_turn_is_not_called() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        // The registry was built while the tool was allowed; the host now says no.
        let (live, _signal) = live(Permission::Deny);
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Allow)]), Arc::clone(&client), &tools, live));
        let (seen, _) = run_turn_with(call("test", "echo", json!({ "text": "hi" })), registry).await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("denied"), "the model hears the tool is no longer allowed: {seen:?}");
    }

    #[tokio::test]
    async fn an_oversized_result_is_truncated_with_a_marker() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (live, _signal) = live(Permission::Allow);
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("big", Permission::Allow)]), Arc::clone(&client), &tools, live));
        let (seen, _) = run_turn_with(call("test", "big", json!({})), registry).await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].ends_with("\n[cut]"), "the result is marked: {:?}", seen[0].chars().rev().take(20).collect::<String>());
        assert!(seen[0].len() <= Limits::default().max_result_bytes + "\n[cut]".len());
    }

    #[tokio::test]
    async fn a_cancelled_approval_stops_waiting() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (sender, receiver) = watch::channel(0u64);
        let approver: Approver = Arc::new(|_| Box::pin(std::future::pending()));
        let live = Live { permission: Arc::new(|_, _| Permission::Ask), approver: Some(approver), cancel: receiver, recorder: None, step_up: None };
        let handlers = allowed_tools(&server(&[("echo", Permission::Ask)]), Arc::clone(&client), &tools, live);
        let handler = Arc::clone(&handlers[0]);
        let args2 = {
            let mut args = Map::new();
            args.insert("text".into(), Value::String("hi".into()));
            args
        };
        let waiting = tokio::spawn(async move { handler.approve(&args2).await });
        tokio::task::yield_now().await;
        sender.send_modify(|generation| *generation += 1);
        let error = waiting.await.unwrap().expect_err("the server is stopped");
        assert!(matches!(error, ToolError::Failed(code) if code == "cancelled"));
    }

    #[tokio::test]
    async fn an_ask_tool_is_offered_to_the_model() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (live, _signal) = live(Permission::Ask);
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Ask)]), Arc::clone(&client), &tools, live));
        assert_eq!(registry.specs().len(), 1, "Ask is offered; only Deny is withheld");
        assert_eq!(registry.specs()[0].name, "mcp_test_echo");
    }

    #[tokio::test]
    async fn an_ask_tool_without_a_way_to_ask_fails_closed() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let (live, _signal) = live(Permission::Ask);
        let handlers = allowed_tools(&server(&[("echo", Permission::Ask)]), Arc::clone(&client), &tools, live);
        let mut args = Map::new();
        args.insert("text".into(), Value::String("hi".into()));
        let error = handlers[0].approve(&args).await.expect_err("no approver means no call");
        assert!(matches!(error, ToolError::Failed(code) if code == "denied"));
    }
}
