//! The stdio MCP connection: launch the server, probe its protocol, list and call its tools.
//!
//! The spec's probe is the SDK's `Auto` lifecycle: `server/discover` first, then the legacy
//! `initialize` handshake when the server answers as an older one. A protocol the client does
//! not know is a visible error naming the server, never a silent downgrade (contract §Protocol).

use crate::tools::{ToolCall, ToolInfo};
use rmcp::ServiceError;
use rmcp::model::{CallToolRequestParams, ClientConfig, ContentBlock, Implementation, ProtocolVersion};
use rmcp::service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService};
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::which_command;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// How long a connection may take before it reads as a timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The protocol revisions this app speaks, newest first, and the one it falls back to.
const PREFERRED: [ProtocolVersion; 1] = [ProtocolVersion::V_2026_07_28];
const LEGACY: ProtocolVersion = ProtocolVersion::V_2025_11_25;

/// A failed handshake as the contract's codes: an unreachable process is not a protocol error.
fn connect_code(error: &ClientInitializeError) -> &'static str {
    match error {
        ClientInitializeError::TransportError { .. } | ClientInitializeError::ConnectionClosed(_) | ClientInitializeError::Cancelled => "unreachable",
        ClientInitializeError::ResponseTooLarge { .. } => "result_too_large",
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => connect_code(fallback),
        _ => "protocol",
    }
}

/// A failed list as the contract's codes.
fn service_code(error: &ServiceError) -> &'static str {
    match error {
        ServiceError::TransportSend(_) | ServiceError::TransportClosed | ServiceError::Cancelled { .. } => "unreachable",
        ServiceError::Timeout { .. } => "timeout",
        ServiceError::ListPaginationExceeded { .. } | ServiceError::ResponseTooLarge { .. } => "result_too_large",
        _ => "protocol",
    }
}

/// A failed call: the server's own rejection is `tool_failed`; transport and limits keep their
/// codes.
fn call_code(error: &ServiceError) -> &'static str {
    match error {
        ServiceError::McpError(_) => "tool_failed",
        other => service_code(other),
    }
}

/// Whether a tool counts as destructive from its (untrusted) annotations. The protocol's
/// default is destructive when `readOnlyHint` is not true and `destructiveHint` is not
/// explicitly false; annotations can add caution, never remove consent.
fn destructive_hint(annotations: Option<&rmcp::model::ToolAnnotations>) -> bool {
    match annotations {
        Some(annotations) => {
            if annotations.read_only_hint == Some(true) || annotations.destructive_hint == Some(false) {
                false
            } else {
                annotations.destructive_hint.unwrap_or(true)
            }
        }
        None => true,
    }
}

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
    /// Bounds the tool list as well as the handshake; a server that completes the probe and then
    /// never answers `tools/list` must not wedge the page.
    timeout: Duration,
    /// The server's own diagnostics, piped so the shell can put them in its log; never shown in
    /// the interface and never mixed with the protocol stream.
    stderr: Option<tokio::process::ChildStderr>,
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
        Self::connect_stdio_with_timeout(name, command, args, env, CONNECT_TIMEOUT).await
    }

    /// The same connection with an explicit bound, so a test can prove the timeout without
    /// waiting fifteen seconds.
    async fn connect_stdio_with_timeout(
        name: &str,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<McpClient, McpFailure> {
        // Resolve the program on the app's PATH first, then give the child only its configured
        // environment. A bare `node` or `npx` is found where the person installed it, including
        // the `.cmd`/`.exe` shims on Windows.
        let mut command = which_command(command).map_err(|error| McpFailure::new("unreachable", format!("{name}: {error}")))?;
        command.args(args);
        command.env_clear();
        command.envs(env);
        // On Windows the child starts without a console window and joins a Job Object, so it
        // dies with the app even if the client is dropped abruptly (FR-MCP-8, T9.6). The
        // wrapper comes from process-wrap through rmcp; Linux keeps the plain command.
        #[cfg(windows)]
        let command = {
            use rmcp::transport::child_process::process_wrap::tokio::{CommandWrap, CreationFlags, JobObject, KillOnDrop};
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut wrapped = CommandWrap::from(command);
            wrapped.wrap(CreationFlags(CREATE_NO_WINDOW));
            wrapped.wrap(JobObject);
            wrapped.wrap(KillOnDrop);
            wrapped
        };
        let builder = TokioChildProcess::builder(command).stderr(std::process::Stdio::piped());
        let (transport, stderr) = builder.spawn().map_err(|error| McpFailure::new("unreachable", format!("{name}: {error}")))?;
        let config = ClientConfig::new(Default::default(), Implementation::new("Golden Retriever", env!("CARGO_PKG_VERSION")));
        let lifecycle = ClientLifecycleMode::Auto { preferred_versions: PREFERRED.to_vec(), legacy_version: Some(LEGACY) };
        let running = tokio::time::timeout(timeout, config.serve_with_lifecycle(transport, lifecycle))
            .await
            .map_err(|_| McpFailure::new("timeout", name))?
            .map_err(|error| McpFailure::new(connect_code(&error), format!("{name}: {error}")))?;
        Ok(McpClient { name: name.to_string(), running, timeout, stderr })
    }

    /// Takes the server's stderr reader once, so the shell can forward it to the log. The child
    /// keeps running the same way; a reader left here is dropped with the client.
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.stderr.take()
    }

    /// The tools the server lists, in its own words. Bounded by the connect timeout: a server
    /// that answers the probe and then hangs is a `timeout`, never a page that never loads.
    pub async fn list_tools(&self) -> Result<Vec<ToolInfo>, McpFailure> {
        // Every page: a server with more tools than one page must not be silently cut short.
        let tools = tokio::time::timeout(self.timeout, self.running.list_all_tools())
            .await
            .map_err(|_| McpFailure::new("timeout", format!("{}: the tool list did not answer in time", self.name)))?
            .map_err(|error| self.failure(service_code(&error), error))?;
        if tools.len() > crate::registry::MAX_TOOLS_PER_SERVER {
            return Err(McpFailure::new(
                "result_too_large",
                format!("{}: the server lists {} tools; the limit is {}", self.name, tools.len(), crate::registry::MAX_TOOLS_PER_SERVER),
            ));
        }
        Ok(tools
            .into_iter()
            .map(|tool| ToolInfo {
                name: tool.name.to_string(),
                description: tool.description.map(|description| description.to_string()),
                input_schema: Value::Object((*tool.input_schema).clone()),
                destructive: destructive_hint(tool.annotations.as_ref()),
            })
            .collect())
    }

    /// Calls one tool. The server's error flag is kept; its message stays in the result for the
    /// caller to log, never for a notification.
    pub async fn call_tool(&self, tool: &str, arguments: Map<String, Value>) -> Result<ToolCall, McpFailure> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = self.running.call_tool(params).await.map_err(|error| self.failure(call_code(&error), error))?;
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

    #[test]
    fn transport_failures_keep_their_own_codes() {
        assert_eq!(connect_code(&ClientInitializeError::ConnectionClosed("closed".into())), "unreachable");
        assert_eq!(connect_code(&ClientInitializeError::ResponseTooLarge { max_line_length: 1 }), "result_too_large");
        assert_eq!(service_code(&ServiceError::TransportClosed), "unreachable");
        assert_eq!(service_code(&ServiceError::Timeout { timeout: Duration::from_secs(1) }), "timeout");
        assert_eq!(service_code(&ServiceError::ListPaginationExceeded { max_pages: 64 }), "result_too_large");
    }

    #[test]
    fn a_bare_program_is_resolved_on_the_app_path() {
        let command = which_command("node").expect("node is on PATH");
        let program = command.as_std().get_program();
        assert!(std::path::Path::new(program).is_absolute(), "{program:?} is resolved before the child environment is cleared");
    }

    #[tokio::test]
    async fn a_stdio_server_lists_its_tools() {
        let client = McpClient::connect_stdio("test", "node", &args("modern"), &BTreeMap::new()).await.expect("the server starts");
        let tools = client.list_tools().await.expect("the tool list");
        assert_eq!(tools.len(), 3, "the test server's tools");
        let echo = tools.iter().find(|tool| tool.name == "echo").expect("echo");
        assert_eq!(echo.description.as_deref(), Some("Echo the text"));
        assert_eq!(echo.input_schema["properties"]["text"]["type"], "string");
        assert!(!echo.destructive, "a read-only annotation keeps a tool from the every-time confirmation");
        let remove = tools.iter().find(|tool| tool.name == "delete").expect("delete");
        assert!(remove.destructive, "a destructive tool is confirmed every time");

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

    #[tokio::test]
    async fn a_hung_tool_list_is_a_timeout_not_a_wait_forever() {
        let client = McpClient::connect_stdio_with_timeout("hung", "node", &args("hang-list"), &BTreeMap::new(), Duration::from_secs(2))
            .await
            .expect("the probe answers");
        let error = client.list_tools().await.expect_err("the list never answers");
        assert_eq!(error.code, "timeout");
        assert!(error.detail.contains("hung"));
        client.close().await;
    }

    #[tokio::test]
    async fn a_tool_list_over_the_limit_is_refused() {
        let client = McpClient::connect_stdio("many", "node", &args("many-tools"), &BTreeMap::new()).await.expect("the server starts");
        let error = client.list_tools().await.expect_err("too many tools");
        assert_eq!(error.code, "result_too_large");
        assert!(error.detail.contains("201"));
        client.close().await;
    }

    #[tokio::test]
    async fn a_servers_stderr_is_captured_for_the_log() {
        use tokio::io::AsyncBufReadExt;
        let mut client = McpClient::connect_stdio("noisy", "node", &args("stderr"), &BTreeMap::new()).await.expect("the server starts");
        let stderr = client.take_stderr().expect("stderr is piped, never the app's own");
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("the line arrives")
            .expect("the pipe is readable")
            .expect("a line");
        assert_eq!(line, "server is ready");
        client.close().await;
    }
}
