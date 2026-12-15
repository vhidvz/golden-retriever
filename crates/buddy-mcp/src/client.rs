//! The stdio MCP connection: launch the server, probe its protocol, list and call its tools.
//!
//! The spec's probe is the SDK's `Auto` lifecycle: `server/discover` first, then the legacy
//! `initialize` handshake when the server answers as an older one. A protocol the client does
//! not know is a visible error naming the server, never a silent downgrade (contract §Protocol).

use crate::tools::{ToolCall, ToolInfo};
use rmcp::model::{CallToolRequestParams, ClientConfig, ContentBlock, Implementation, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService};
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::child_process::process_wrap::tokio::CommandWrap;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// How long a connection may take before it reads as a timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The protocol revisions this app speaks, newest first, and the one it falls back to.
const PREFERRED: [ProtocolVersion; 1] = [ProtocolVersion::V_2026_07_28];
const LEGACY: ProtocolVersion = ProtocolVersion::V_2025_11_25;

/// A connection or call failure, as a code the interface words and a log-only detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpFailure {
    pub code: &'static str,
    pub detail: String,
}

impl McpFailure {
    pub fn new(code: &'static str, detail: impl Into<String>) -> McpFailure {
        McpFailure { code, detail: detail.into() }
    }
}

/// One connected stdio server.
pub struct McpClient {
    pub name: String,
    running: RunningService<RoleClient, ClientConfig>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("McpClient").field("name", &self.name).finish_non_exhaustive()
    }
}

impl McpClient {
    /// Launches a configured command over stdio and completes the protocol probe. The child
    /// gets only the configured environment, never the app's own tokens.
    pub async fn connect_stdio(name: &str, command: &str, args: &[String], env: &BTreeMap<String, String>) -> Result<McpClient, McpFailure> {
        let program = command.to_string();
        let args = args.to_vec();
        let env = env.clone();
        let wrap = CommandWrap::with_new(program, move |cmd| {
            cmd.args(&args);
            cmd.env_clear();
            cmd.envs(&env);
        });
        let transport = TokioChildProcess::new(wrap).map_err(|error| McpFailure::new("unreachable", format!("{name}: {error}")))?;
        let config = ClientConfig::new(Default::default(), Implementation::new("Golden Retriever", env!("CARGO_PKG_VERSION")));
        let lifecycle = ClientLifecycleMode::Auto { preferred_versions: PREFERRED.to_vec(), legacy_version: Some(LEGACY) };
        let running = tokio::time::timeout(CONNECT_TIMEOUT, config.serve_with_lifecycle(transport, lifecycle))
            .await
            .map_err(|_| McpFailure::new("timeout", name))?
            .map_err(|error| McpFailure::new("protocol", format!("{name}: {error}")))?;
        Ok(McpClient { name: name.to_string(), running })
    }

    /// The tools the server lists, in its own words.
    pub async fn list_tools(&self) -> Result<Vec<ToolInfo>, McpFailure> {
        // Every page: a server with more tools than one page must not be silently cut short.
        let tools = self.running.list_all_tools().await.map_err(|error| self.failure("unreachable", error))?;
        Ok(tools
            .into_iter()
            .map(|tool| ToolInfo {
                name: tool.name.to_string(),
                description: tool.description.map(|description| description.to_string()),
                input_schema: Value::Object((*tool.input_schema).clone()),
            })
            .collect())
    }

    /// Calls one tool. The server's error flag is kept; its message stays in the result for the
    /// caller to log, never for a notification.
    pub async fn call_tool(&self, tool: &str, arguments: Map<String, Value>) -> Result<ToolCall, McpFailure> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = self.running.call_tool(params).await.map_err(|error| self.failure("tool_failed", error))?;
        let text = result
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ToolCall { text, is_error: result.is_error.unwrap_or(false) })
    }

    /// Closes the connection; the child transport shuts the process down.
    pub async fn close(self) {
        let _ = self.running.cancel().await;
    }

    fn failure(&self, code: &'static str, error: impl std::fmt::Display) -> McpFailure {
        McpFailure::new(code, format!("{}: {error}", self.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("mcp-server.mjs")
    }

    fn args(mode: &str) -> Vec<String> {
        vec![fixture().display().to_string(), mode.to_string()]
    }

    fn arguments() -> Map<String, Value> {
        let mut arguments = Map::new();
        arguments.insert("text".into(), Value::String("hello".into()));
        arguments
    }

    #[tokio::test]
    async fn a_stdio_server_lists_its_tools() {
        let client = McpClient::connect_stdio("test", "node", &args("modern"), &BTreeMap::new()).await.expect("the server starts");
        let tools = client.list_tools().await.expect("the tool list");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        assert_eq!(tools[0].description.as_deref(), Some("Echo the text"));
        assert_eq!(tools[0].input_schema["properties"]["text"]["type"], "string");

        let call = client.call_tool("echo", arguments()).await.expect("the call");
        assert_eq!(call.text, "echo: hello");
        assert!(!call.is_error);
        client.close().await;
    }

    #[tokio::test]
    async fn a_legacy_server_falls_back_to_initialize() {
        let client = McpClient::connect_stdio("legacy", "node", &args("legacy"), &BTreeMap::new()).await.expect("the fallback connects");
        let tools = client.list_tools().await.expect("the tool list");
        assert_eq!(tools[0].name, "echo");
        let call = client.call_tool("echo", arguments()).await.expect("the call");
        assert_eq!(call.text, "echo: hello");
        client.close().await;
    }

    #[tokio::test]
    async fn a_protocol_mismatch_is_a_visible_error() {
        let error = McpClient::connect_stdio("mismatch", "node", &args("mismatch"), &BTreeMap::new()).await.expect_err("the versions do not meet");
        assert_eq!(error.code, "protocol");
        assert!(error.detail.contains("mismatch"), "the server is named: {}", error.detail);
    }
}
