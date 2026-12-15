//! Other applications' MCP tools, as the model's registry sees them.
//!
//! A tool is offered only when the person allowed it; the description and schema are the
//! server's own words, passed to the model as untrusted data. A call runs through the same
//! `buddy-ai` tool loop as `buddy_state`, so the D-018 caps apply unchanged (T9.3).

use crate::log::warning;
use buddy_ai::{ToolError, ToolHandler, ToolSpec};
use buddy_mcp::{McpClient, Permission, ServerConfig, ToolInfo};
use serde_json::{Map, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Records an outcome for the Connected apps page; never the arguments or the output.
pub type Recorder = Arc<dyn Fn(&str, &str, &'static str) + Send + Sync>;

/// One tool of one server.
pub struct McpTool {
    server: String,
    tool: ToolInfo,
    client: Arc<McpClient>,
    recorder: Option<Recorder>,
}

impl McpTool {
    pub fn new(server: &str, tool: ToolInfo, client: Arc<McpClient>, recorder: Option<Recorder>) -> McpTool {
        McpTool { server: server.to_string(), tool, client, recorder }
    }

    pub fn namespaced(&self) -> String {
        buddy_mcp::tools::namespaced(&self.server, &self.tool.name)
    }
}

impl ToolHandler for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.namespaced().into(),
            description: self.tool.description.clone().unwrap_or_else(|| format!("A tool from the {} server.", self.server)).into(),
            parameters: self.tool.input_schema.clone(),
        }
    }

    fn call<'a>(&'a self, args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let result = match self.client.call_tool(&self.tool.name, args.clone()).await {
                Ok(call) if call.is_error => Err(ToolError::Failed(call.text)),
                Ok(call) => Ok(call.text),
                Err(failure) => {
                    // The server's own words stay in the log; the model gets a short shape of
                    // the failure. `timeout` keeps its own variant for the loop.
                    warning!("MCP {} {}: {}: {}", self.server, self.tool.name, failure.code, failure.detail);
                    if failure.code == "timeout" { Err(ToolError::Timeout) } else { Err(ToolError::Failed(failure.code.to_string())) }
                }
            };
            if let Some(recorder) = &self.recorder {
                let outcome = match &result {
                    Ok(_) => "done",
                    Err(ToolError::Timeout) => "timed out",
                    Err(_) => "failed",
                };
                recorder(&self.server, &self.tool.name, outcome);
            }
            result
        })
    }
}

/// The handlers a server contributes: only tools whose permission is **Allow**. `Ask` waits
/// for the approval sheet (T9.4) and `Deny` is final; neither is offered to the model.
pub fn allowed_tools(server: &ServerConfig, client: Arc<McpClient>, tools: &[ToolInfo], recorder: Option<Recorder>) -> Vec<Arc<dyn ToolHandler>> {
    tools
        .iter()
        .filter(|tool| server.tools.get(&tool.name) == Some(&Permission::Allow))
        .map(|tool| Arc::new(McpTool::new(&server.name, tool.clone(), Arc::clone(&client), recorder.clone())) as Arc<dyn ToolHandler>)
        .collect()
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
            vec![ChatMessage { role: "user".into(), content: "go".into(), tool_calls: Vec::new(), tool_call_id: None }],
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
            function: FunctionCall { name: buddy_mcp::tools::namespaced(server, tool), arguments: arguments.to_string() },
            r#type: "function".into(),
        }
    }

    #[tokio::test]
    async fn an_mcp_tool_joins_the_registry_with_the_caps() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Allow)]), Arc::clone(&client), &tools, None));
        let specs = registry.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "test.echo");

        let (seen, events) = run_turn_with(call("test", "echo", json!({ "text": "hi" })), registry).await;
        assert_eq!(seen, ["echo: hi"], "the tool message the model receives");
        assert!(events.iter().any(|event| matches!(event, buddy_ai::ModelEvent::ToolUsed { name } if name == "test.echo")));
    }

    #[tokio::test]
    async fn a_denied_tool_is_never_sent() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("echo", Permission::Deny)]), Arc::clone(&client), &tools, None));
        assert!(registry.specs().is_empty(), "a denied tool is not offered");

        let (seen, _) = run_turn_with(call("test", "echo", json!({ "text": "hi" })), registry).await;
        assert!(seen.len() == 1 && seen[0].contains("unknown_tool"), "the model hears the tool is unknown: {seen:?}");
    }

    #[tokio::test]
    async fn an_oversized_result_is_truncated_with_a_marker() {
        let client = client().await;
        let tools = client.list_tools().await.expect("the tools");
        let registry = buddy_ai::ToolRegistry::new(allowed_tools(&server(&[("big", Permission::Allow)]), Arc::clone(&client), &tools, None));
        let (seen, _) = run_turn_with(call("test", "big", json!({})), registry).await;
        assert_eq!(seen.len(), 1);
        assert!(seen[0].ends_with("\n[cut]"), "the result is marked: {:?}", seen[0].chars().rev().take(20).collect::<String>());
        assert!(seen[0].len() <= Limits::default().max_result_bytes + "\n[cut]".len());
    }
}
