//! The MCP connections: a local stdio server or a remote Streamable HTTP endpoint, the same
//! protocol probe, tool list and tool call over either.
//!
//! The spec's probe is the SDK's `Auto` lifecycle: `server/discover` first, then the legacy
//! `initialize` handshake when the server answers as an older one. A protocol the client does
//! not know is a visible error naming the server, never a silent downgrade (contract §Protocol).
//! A remote server that answers 401 (or 403 insufficient scope) starts the OAuth flow when the
//! person asked to connect; tokens live in the credential store, never in a file or a view.

use crate::oauth::{self, CredentialBackend, Interactive, OAuthError, Opener, StepUpRequest};
use crate::tools::{ToolCall, ToolInfo};
use rmcp::ServiceError;
use rmcp::model::{CallToolRequestParams, ClientConfig, ContentBlock, Implementation, ProtocolVersion};
use rmcp::service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RoleClient, RunningService};
use rmcp::transport::auth::{AuthError, WWWAuthenticateParams};
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::transport::streamable_http_client::{StreamableHttpClientTransport, StreamableHttpClientTransportConfig};
use rmcp::transport::which_command;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;

/// How long a connection may take before it reads as a timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The protocol revisions this app speaks, newest first, and the one it falls back to.
const PREFERRED: [ProtocolVersion; 1] = [ProtocolVersion::V_2026_07_28];
const LEGACY: ProtocolVersion = ProtocolVersion::V_2025_11_25;

/// An OAuth failure hidden inside a transport error, as the contract's code: a rejected or
/// missing token is `unauthorized`, while an unreachable authorization server or a transient
/// refresh failure is `unreachable`.
fn auth_failure_code(error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    let mut source = Some(error);
    while let Some(current) = source {
        if let Some(auth) = current.downcast_ref::<AuthError>() {
            return Some(match auth {
                AuthError::HttpError(_) | AuthError::DiscoveryRequestFailed { .. } | AuthError::TokenRefreshFailed(_) => "unreachable",
                _ => "unauthorized",
            });
        }
        source = current.source();
    }
    None
}

/// A failed handshake as the contract's codes: an unreachable process is not a protocol error.
fn connect_code(error: &ClientInitializeError) -> &'static str {
    if error.is_authorization_required() || error.auth_challenge().is_some() {
        return "unauthorized";
    }
    match error {
        ClientInitializeError::TransportError { error, .. } => {
            if let Some(code) = auth_failure_code(error.error.as_ref()) {
                return code;
            }
        }
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => return connect_code(fallback),
        _ => {}
    }
    match error {
        ClientInitializeError::TransportError { .. } | ClientInitializeError::ConnectionClosed(_) | ClientInitializeError::Cancelled => "unreachable",
        ClientInitializeError::ResponseTooLarge { .. } => "result_too_large",
        ClientInitializeError::LegacyFallbackFailed { fallback, .. } => connect_code(fallback),
        _ => "protocol",
    }
}

/// A failed list as the contract's codes.
fn service_code(error: &ServiceError) -> &'static str {
    if error.is_authorization_required() || error.auth_challenge().is_some() {
        return "unauthorized";
    }
    if let ServiceError::TransportSend(error) = error
        && let Some(code) = auth_failure_code(error.error.as_ref())
    {
        return code;
    }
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

/// The person-facing half of a remote sign-in: the browser seam, the app's language for the
/// loopback page (D-036), how long the callback is awaited, and a scope upgrade the server asked
/// for earlier (carried into the next Connect or Try again).
#[derive(Clone)]
pub struct HttpAuth {
    pub opener: Arc<dyn Opener>,
    pub language: Option<String>,
    pub timeout: Duration,
    pub step_up: Option<StepUpRequest>,
}

impl HttpAuth {
    pub fn new(opener: Arc<dyn Opener>, language: Option<String>, timeout: Duration) -> HttpAuth {
        HttpAuth { opener, language, timeout, step_up: None }
    }
}

/// Why one HTTP connect attempt failed, before it is turned into a contract code.
enum AttemptError {
    Auth(OAuthError),
    Connect(Box<ClientInitializeError>),
    Timeout,
}

impl AttemptError {
    fn code(&self) -> &'static str {
        match self {
            AttemptError::Auth(error) => error.code,
            AttemptError::Connect(error) => connect_code(error),
            AttemptError::Timeout => "timeout",
        }
    }

    fn detail(&self) -> String {
        match self {
            AttemptError::Auth(error) => error.detail.clone(),
            AttemptError::Connect(error) => error.to_string(),
            AttemptError::Timeout => "the connection did not finish in time".into(),
        }
    }

    fn challenge(&self) -> Option<String> {
        match self {
            AttemptError::Connect(error) => error.auth_challenge().map(str::to_string),
            _ => None,
        }
    }
}

/// One connected server, local over stdio or remote over Streamable HTTP.
pub struct McpClient {
    pub name: String,
    running: RunningService<RoleClient, ClientConfig>,
    /// Bounds the tool list as well as the handshake; a server that completes the probe and then
    /// never answers `tools/list` must not wedge the page.
    timeout: Duration,
    /// The server's own diagnostics, piped so the shell can put them in its log; never shown in
    /// the interface and never mixed with the protocol stream.
    stderr: Option<tokio::process::ChildStderr>,
    /// For a remote server, where its tokens live so a diagnostic line can have them redacted
    /// before it reaches the log.
    redactor: Option<(Arc<dyn CredentialBackend>, String)>,
    /// The remote endpoint, for a scope upgrade challenge.
    url: Option<String>,
    /// A step-up the server asked for on a tool call, for the host's next interactive Connect.
    pending_step_up: Mutex<Option<StepUpRequest>>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("McpClient").field("name", &self.name).finish_non_exhaustive()
    }
}

impl McpClient {
    /// Launches a configured command over stdio and completes the protocol probe. The child
    /// gets only the configured environment (and on Windows `SystemRoot`), never the app's own
    /// tokens.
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
        // Windows finds its own system libraries through `SystemRoot`: without it a runtime such as
        // Node ends before it reads a line. It names the Windows folder and holds nothing of the
        // app's; the person's own value, set below, wins.
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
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
        Ok(McpClient { name: name.to_string(), running, timeout, stderr, redactor: None, url: None, pending_step_up: Mutex::new(None) })
    }

    /// Connects to a remote Streamable HTTP server with the credentials already stored for it.
    /// A protected server with no usable credentials reads `unauthorized`; this path never
    /// opens a browser (launch and refresh must not surprise the person with a window).
    pub async fn connect_http(name: &str, url: &str, store: Arc<dyn CredentialBackend>) -> Result<McpClient, McpFailure> {
        Self::connect_http_with(name, url, store, None).await
    }

    /// The same connection, allowed to start the OAuth flow in the system browser when the
    /// server asks for authorization (401, or 403 insufficient scope) and the person chose to
    /// connect it. The flow runs at most once per kind (sign-in, step-up); a second refusal
    /// reads `unauthorized`.
    pub async fn connect_http_interactive(name: &str, url: &str, store: Arc<dyn CredentialBackend>, auth: HttpAuth) -> Result<McpClient, McpFailure> {
        Self::connect_http_with(name, url, store, Some(auth)).await
    }

    async fn connect_http_with(name: &str, url: &str, store: Arc<dyn CredentialBackend>, auth: Option<HttpAuth>) -> Result<McpClient, McpFailure> {
        let parsed = Url::parse(url).map_err(|error| McpFailure::new("protocol", format!("{name}: {error}")))?;
        let mut sign_in_used = false;
        let mut step_up_used = false;
        if let Some(auth) = auth.as_ref()
            && let Some(request) = auth.step_up.clone()
        {
            let interactive = Interactive { opener: auth.opener.as_ref(), language: auth.language.as_deref(), timeout: auth.timeout };
            oauth::reauthorize(name, url, &store, &interactive, Some(&request)).await.map_err(|failed| {
                let detail = oauth::redact(store.as_ref(), name, format!("{name}: {}", failed.detail));
                McpFailure::new(failed.code, detail)
            })?;
            step_up_used = true;
        }
        loop {
            let error = match Self::attempt_http(name, url, Arc::clone(&store)).await {
                Ok(client) => return Ok(client),
                Err(error) => error,
            };
            let failure = || {
                let detail = oauth::redact(store.as_ref(), name, format!("{name}: {}", error.detail()));
                McpFailure::new(error.code(), detail)
            };
            let Some(auth) = auth.as_ref() else { return Err(failure()) };
            if error.code() != "unauthorized" {
                return Err(failure());
            }
            let challenge = error.challenge();
            let params = challenge.as_deref().map(|header| WWWAuthenticateParams::parse(header, &parsed));
            // A 403 insufficient_scope is the step-up flow, allowed once; any other
            // authorization refusal is the initial sign-in, also allowed once.
            if params.as_ref().is_some_and(|params| params.is_insufficient_scope()) {
                if step_up_used {
                    return Err(failure());
                }
                step_up_used = true;
            } else {
                if sign_in_used {
                    return Err(failure());
                }
                sign_in_used = true;
            }
            let request = challenge.as_deref().map(|header| oauth::step_up_from_challenge(header, url));
            let interactive = Interactive { opener: auth.opener.as_ref(), language: auth.language.as_deref(), timeout: auth.timeout };
            if let Err(failed) = oauth::reauthorize(name, url, &store, &interactive, request.as_ref()).await {
                let detail = oauth::redact(store.as_ref(), name, format!("{name}: {}", failed.detail));
                return Err(McpFailure::new(failed.code, detail));
            }
        }
    }

    async fn attempt_http(name: &str, url: &str, store: Arc<dyn CredentialBackend>) -> Result<McpClient, AttemptError> {
        let client = tokio::time::timeout(CONNECT_TIMEOUT, oauth::authorized_client(name, url, &store))
            .await
            .map_err(|_| AttemptError::Timeout)?
            .map_err(AttemptError::Auth)?;
        let transport = StreamableHttpClientTransport::with_client(client, StreamableHttpClientTransportConfig::with_uri(url));
        let config = ClientConfig::new(Default::default(), Implementation::new("Golden Retriever", env!("CARGO_PKG_VERSION")));
        let lifecycle = ClientLifecycleMode::Auto { preferred_versions: PREFERRED.to_vec(), legacy_version: Some(LEGACY) };
        let running = tokio::time::timeout(CONNECT_TIMEOUT, config.serve_with_lifecycle(transport, lifecycle))
            .await
            .map_err(|_| AttemptError::Timeout)?
            .map_err(|error| AttemptError::Connect(Box::new(error)))?;
        Ok(McpClient {
            name: name.to_string(),
            running,
            timeout: CONNECT_TIMEOUT,
            stderr: None,
            redactor: Some((store, name.to_string())),
            url: Some(url.to_string()),
            pending_step_up: Mutex::new(None),
        })
    }

    /// Takes the server's stderr reader once, so the shell can forward it to the log. The child
    /// keeps running the same way; a reader left here is dropped with the client.
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.stderr.take()
    }

    /// The tools the server lists, in its own words. Bounded by the connect timeout: a server
    /// that answers the probe and then hangs is a `timeout`, never a page that never loads.
    pub async fn list_tools(&self) -> Result<Vec<ToolInfo>, McpFailure> {
        match self.list_tools_once().await {
            Ok(tools) => Ok(tools),
            Err((failure, challenge)) => {
                if failure.code == "unauthorized"
                    && let Some(challenge) = challenge
                {
                    self.remember_step_up(&challenge);
                }
                Err(failure)
            }
        }
    }

    /// Lists the tools during an interactive Connect: if the server asks for a wider scope (or
    /// a fresh sign-in) here, runs the one step-up authorization in the browser and retries the
    /// list once.
    pub async fn list_tools_with_step_up(&self, auth: &HttpAuth) -> Result<Vec<ToolInfo>, McpFailure> {
        match self.list_tools_once().await {
            Ok(tools) => Ok(tools),
            Err((failure, challenge)) => {
                if failure.code != "unauthorized" {
                    return Err(failure);
                }
                let Some(challenge) = challenge else { return Err(failure) };
                let (Some((store, name)), Some(url)) = (self.redactor.as_ref(), self.url.as_deref()) else { return Err(failure) };
                let request = oauth::step_up_from_challenge(&challenge, url);
                let interactive = Interactive { opener: auth.opener.as_ref(), language: auth.language.as_deref(), timeout: auth.timeout };
                oauth::reauthorize(name, url, store, &interactive, Some(&request)).await.map_err(|failed| {
                    let detail = oauth::redact(store.as_ref(), name, format!("{name}: {}", failed.detail));
                    McpFailure::new(failed.code, detail)
                })?;
                match self.list_tools_once().await {
                    Ok(tools) => Ok(tools),
                    Err((failure, challenge)) => {
                        if failure.code == "unauthorized"
                            && let Some(challenge) = challenge
                        {
                            self.remember_step_up(&challenge);
                        }
                        Err(failure)
                    }
                }
            }
        }
    }

    async fn list_tools_once(&self) -> Result<Vec<ToolInfo>, (McpFailure, Option<String>)> {
        // Every page: a server with more tools than one page must not be silently cut short.
        let tools = match tokio::time::timeout(self.timeout, self.running.list_all_tools()).await {
            Ok(Ok(tools)) => tools,
            Ok(Err(error)) => {
                let challenge = error.auth_challenge().map(str::to_string);
                let code = service_code(&error);
                return Err((self.failure(code, error), challenge));
            }
            Err(_) => {
                return Err((McpFailure::new("timeout", format!("{}: the tool list did not answer in time", self.name)), None));
            }
        };
        if tools.len() > crate::registry::MAX_TOOLS_PER_SERVER {
            return Err((
                McpFailure::new(
                    "result_too_large",
                    format!("{}: the server lists {} tools; the limit is {}", self.name, tools.len(), crate::registry::MAX_TOOLS_PER_SERVER),
                ),
                None,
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

    /// The step-up a tool call asked for, once; the host carries it into the next interactive
    /// Connect.
    pub fn take_step_up(&self) -> Option<StepUpRequest> {
        self.pending_step_up.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
    }

    fn remember_step_up(&self, challenge: &str) {
        if let Some(url) = self.url.as_deref() {
            *self.pending_step_up.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(oauth::step_up_from_challenge(challenge, url));
        }
    }

    /// Calls one tool. The server's error flag is kept; its message stays in the result for the
    /// caller to log, never for a notification. A `WWW-Authenticate` challenge is kept as a
    /// pending step-up for the host; the call itself never opens a browser (the tool loop's
    /// per-call bound is far shorter than a sign-in).
    pub async fn call_tool(&self, tool: &str, arguments: Map<String, Value>) -> Result<ToolCall, McpFailure> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = match self.running.call_tool(params).await {
            Ok(result) => result,
            Err(error) => {
                let challenge = error.auth_challenge().map(str::to_string);
                let code = call_code(&error);
                if code == "unauthorized"
                    && let Some(challenge) = challenge
                {
                    self.remember_step_up(&challenge);
                }
                return Err(self.failure(code, error));
            }
        };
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
        let detail = format!("{}: {error}", self.name);
        let detail = match &self.redactor {
            Some((store, name)) => oauth::redact(store.as_ref(), name, detail),
            None => detail,
        };
        McpFailure::new(code, detail)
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
    fn an_oauth_transport_failure_maps_to_its_contract_code() {
        assert_eq!(auth_failure_code(&AuthError::TokenRefreshFailed("connection reset".into())), Some("unreachable"));
        assert_eq!(auth_failure_code(&AuthError::AuthorizationRequired), Some("unauthorized"));
        assert_eq!(auth_failure_code(&AuthError::TokenRefreshRejected("invalid_grant".into())), Some("unauthorized"));
        assert_eq!(auth_failure_code(&std::io::Error::other("plain")), None);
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

    /// Cargo sets `CARGO_MANIFEST_DIR` for this process, so it stands for anything the app holds.
    #[tokio::test]
    async fn a_server_gets_its_configured_environment_and_nothing_of_the_apps() {
        use tokio::io::AsyncBufReadExt;
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some(), "the app has something to leak");
        let env = BTreeMap::from([("BUDDY_TEST".to_string(), "1".to_string())]);
        let mut client = McpClient::connect_stdio("env", "node", &args("env"), &env).await.expect("the server starts");
        let mut lines = tokio::io::BufReader::new(client.take_stderr().expect("stderr is piped")).lines();
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("the line arrives")
            .expect("the pipe is readable")
            .expect("a line");
        let mut names: Vec<String> = serde_json::from_str::<Vec<String>>(&line).expect("names").iter().map(|name| name.to_uppercase()).collect();
        names.sort();
        let expected: &[&str] = if cfg!(windows) { &["BUDDY_TEST", "SYSTEMROOT"] } else { &["BUDDY_TEST"] };
        assert_eq!(names, expected);
        client.close().await;
    }

    // --- Remote Streamable HTTP and OAuth (T9.5) ---

    use crate::oauth::MemoryStore;
    use std::process::Stdio;
    use tokio::io::AsyncBufReadExt;

    struct HttpFixture {
        _child: tokio::process::Child,
        base: String,
        url: String,
    }

    async fn http_fixture(args: &[&str]) -> HttpFixture {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("mcp-http-server.mjs");
        let mut child = tokio::process::Command::new("node")
            .arg(&script)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("node starts the HTTP fixture");
        let stdout = child.stdout.take().expect("the fixture prints its port");
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("the fixture reports its port")
            .expect("the banner is readable")
            .expect("a banner line");
        let port: u16 = line.strip_prefix("listening ").expect("the fixture banner").trim().parse().expect("a port");
        let base = format!("http://127.0.0.1:{port}");
        HttpFixture { url: format!("{base}/mcp"), base, _child: child }
    }

    /// A stand-in for the system browser: it records every authorization page and, when
    /// asked, follows it as a browser would (the fixture redirects to the loopback callback).
    #[derive(Default)]
    struct Browser {
        opened: std::sync::Mutex<Vec<Url>>,
        follow: bool,
        refuse: bool,
    }

    impl Browser {
        fn following() -> Browser {
            Browser { follow: true, ..Browser::default() }
        }

        fn refusing() -> Browser {
            Browser { refuse: true, ..Browser::default() }
        }

        fn opened(&self) -> Vec<Url> {
            self.opened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
        }
    }

    impl Opener for Browser {
        fn open_url(&self, url: &Url) -> Result<(), String> {
            self.opened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(url.clone());
            if self.refuse {
                return Err("no browser is available in this test".into());
            }
            if self.follow {
                let url = url.clone();
                tokio::spawn(async move {
                    let client = reqwest::Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::limited(8))
                        .build()
                        .expect("the test browser builds");
                    let _ = client.get(url).send().await;
                });
            }
            Ok(())
        }
    }

    fn http_auth(browser: &Arc<Browser>) -> HttpAuth {
        let opener: Arc<dyn Opener> = browser.clone();
        HttpAuth::new(opener, None, Duration::from_secs(10))
    }

    async fn authorized_remote(fixture: &HttpFixture, store: &Arc<dyn CredentialBackend>, browser: &Arc<Browser>) -> McpClient {
        McpClient::connect_http_interactive("remote", &fixture.url, Arc::clone(store), http_auth(browser)).await.expect("the browser flow authorizes")
    }

    /// The access and refresh tokens inside the credential store's JSON, for leak assertions.
    fn tokens_in(stored: &str) -> (String, String) {
        fn collect(value: &Value, found: &mut Vec<String>) {
            match value {
                Value::String(text) if text.starts_with("access-") || text.starts_with("refresh-") => found.push(text.clone()),
                Value::Object(map) => map.values().for_each(|value| collect(value, found)),
                Value::Array(items) => items.iter().for_each(|value| collect(value, found)),
                _ => {}
            }
        }
        let parsed: Value = serde_json::from_str(stored).expect("stored credentials are JSON");
        let mut found = Vec::new();
        collect(&parsed, &mut found);
        let access = found.iter().find(|value| value.starts_with("access-")).cloned().expect("an access token is stored");
        let refresh = found.iter().find(|value| value.starts_with("refresh-")).cloned().expect("a refresh token is stored");
        (access, refresh)
    }

    fn authorization_params(url: &Url) -> std::collections::HashMap<String, String> {
        url.query_pairs().map(|(name, value)| (name.into_owned(), value.into_owned())).collect()
    }

    #[tokio::test]
    async fn a_remote_server_lists_tools() {
        let fixture = http_fixture(&[]).await;
        let store: Arc<dyn CredentialBackend> = Arc::new(MemoryStore::new());
        let client = McpClient::connect_http("remote", &fixture.url, store).await.expect("a public remote server connects");
        let tools = client.list_tools().await.expect("the remote tool list");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        let call = client.call_tool("echo", arguments()).await.expect("the remote call");
        assert_eq!(call.text, "echo: hello");
        client.close().await;
    }

    #[tokio::test]
    async fn a_401_starts_the_browser_flow() {
        let fixture = http_fixture(&["--auth"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();

        let refused = McpClient::connect_http("remote", &fixture.url, Arc::clone(&store)).await.expect_err("a protected server needs sign-in");
        assert_eq!(refused.code, "unauthorized", "no browser opens without the person asking");
        assert!(!memory.has("remote"));

        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;
        let opened = browser.opened();
        assert_eq!(opened.len(), 1, "one authorization page opened");
        let authorize = &opened[0];
        assert_eq!(authorize.path(), "/authorize");
        let params = authorization_params(authorize);
        assert_eq!(params.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(params.get("code_challenge_method").map(String::as_str), Some("S256"));
        assert!(params.get("code_challenge").is_some_and(|value| !value.is_empty()));
        assert_eq!(params.get("resource").map(String::as_str), Some(fixture.url.as_str()));
        assert!(params.get("redirect_uri").is_some_and(|value| value.starts_with("http://127.0.0.1:") && value.ends_with("/callback")));
        assert!(memory.has("remote"), "the token pair lives in the credential store");
        assert_eq!(client.list_tools().await.expect("the authorized list").len(), 1);
        client.close().await;

        // A later connection reuses the stored credentials and opens no browser.
        let refusing = Arc::new(Browser::refusing());
        let again = McpClient::connect_http_interactive("remote", &fixture.url, Arc::clone(&store), http_auth(&refusing))
            .await
            .expect("stored credentials connect");
        assert!(refusing.opened().is_empty(), "no browser opens when stored credentials work");
        assert_eq!(again.list_tools().await.expect("tools").len(), 1);
        again.close().await;
    }

    #[tokio::test]
    async fn a_rejected_token_is_refreshed_once_without_a_browser() {
        let fixture = http_fixture(&["--auth"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;
        let before = memory.stored("remote").expect("credentials stored");
        let (old_access, _) = tokens_in(&before);

        let http = reqwest::Client::builder().no_proxy().build().expect("a client");
        http.post(format!("{}/test/expire", fixture.base)).send().await.expect("the fixture expires the access token");

        let tools = client.list_tools().await.expect("the SDK refreshes the rejected token and retries");
        assert_eq!(tools.len(), 1);
        let after = memory.stored("remote").expect("the rotated credentials are stored");
        let (new_access, _) = tokens_in(&after);
        assert_ne!(new_access, old_access, "the refresh replaced the access token");
        assert_eq!(browser.opened().len(), 1, "a refresh does not open the browser");
        client.close().await;
    }

    #[tokio::test]
    async fn concurrent_calls_after_expiry_refresh_without_replaying_a_refresh_token() {
        let fixture = http_fixture(&["--auth"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;

        let http = reqwest::Client::builder().no_proxy().build().expect("a client");
        http.post(format!("{}/test/expire", fixture.base)).send().await.expect("the fixture expires the access token");

        let (first, second) = tokio::join!(client.list_tools(), client.list_tools());
        assert_eq!(first.expect("the first call refreshes").len(), 1);
        assert_eq!(second.expect("the second call uses the rotated refresh token").len(), 1);
        assert_eq!(browser.opened().len(), 1, "no browser opens for a refresh");
        client.close().await;
    }

    #[tokio::test]
    async fn an_insufficient_scope_answer_reauthorizes_once_and_keeps_the_prior_scopes() {
        let fixture = http_fixture(&["--auth", "--required-scope", "mcp:write", "--minimal-scopes"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client =
            McpClient::connect_http_interactive("remote", &fixture.url, store, http_auth(&browser)).await.expect("the step-up flow authorizes");
        let opened = browser.opened();
        assert_eq!(opened.len(), 2, "one sign-in, then one step-up for the missing scope");
        let first = authorization_params(&opened[0]);
        let second = authorization_params(&opened[1]);
        assert_eq!(first.get("client_id"), second.get("client_id"), "the step-up reuses the registered public client");
        let scopes: Vec<&str> = second.get("scope").map(|scope| scope.split_whitespace().collect()).unwrap_or_default();
        assert!(scopes.contains(&"mcp:write"), "the step-up asks for the missing scope: {scopes:?}");
        assert!(scopes.contains(&"mcp:tools"), "the step-up keeps the previously granted scope: {scopes:?}");
        assert_eq!(client.list_tools().await.expect("the wider token lists tools").len(), 1);
        client.close().await;
    }

    #[tokio::test]
    async fn a_tool_list_that_needs_a_wider_scope_steps_up_during_connect() {
        let fixture = http_fixture(&["--auth", "--list-scope", "mcp:write", "--minimal-scopes"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let auth = http_auth(&browser);
        let client =
            McpClient::connect_http_interactive("remote", &fixture.url, Arc::clone(&store), auth.clone()).await.expect("the handshake connects");
        let tools = client.list_tools_with_step_up(&auth).await.expect("the tool list steps up and lists");
        assert_eq!(tools.len(), 1);
        let opened = browser.opened();
        assert_eq!(opened.len(), 2, "one sign-in plus one step-up at the tool list");
        let first = authorization_params(&opened[0]);
        let second = authorization_params(&opened[1]);
        assert_eq!(first.get("client_id"), second.get("client_id"));
        let scopes: Vec<&str> = second.get("scope").map(|scope| scope.split_whitespace().collect()).unwrap_or_default();
        assert!(scopes.contains(&"mcp:write") && scopes.contains(&"mcp:tools"), "{scopes:?}");
        client.close().await;
    }

    #[tokio::test]
    async fn a_tool_call_that_needs_a_wider_scope_keeps_a_pending_step_up_for_the_next_connect() {
        let fixture = http_fixture(&["--auth", "--call-scope", "mcp:write", "--minimal-scopes"]).await;
        let store: Arc<dyn CredentialBackend> = Arc::new(MemoryStore::new());
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;
        assert_eq!(client.list_tools().await.expect("the base scope lists tools").len(), 1);
        let failure = client.call_tool("echo", arguments()).await.expect_err("the call needs a wider scope");
        assert_eq!(failure.code, "unauthorized");
        let request = client.take_step_up().expect("the challenge is kept for the next Connect");
        assert!(request.scopes.iter().any(|scope| scope == "mcp:write"), "{request:?}");
        client.close().await;

        let mut auth = http_auth(&browser);
        auth.step_up = Some(request);
        let refreshed =
            McpClient::connect_http_interactive("remote", &fixture.url, Arc::clone(&store), auth).await.expect("the pending step-up authorizes");
        assert_eq!(browser.opened().len(), 2, "the initial sign-in and the step-up");
        let call = refreshed.call_tool("echo", arguments()).await.expect("the wider token calls the tool");
        assert_eq!(call.text, "echo: hello");
        refreshed.close().await;
    }

    #[tokio::test]
    async fn a_stored_token_is_not_reused_for_a_different_server_url() {
        let first = http_fixture(&["--auth"]).await;
        let second = http_fixture(&["--auth"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&first, &store, &browser).await;
        client.close().await;
        assert!(memory.has("remote"));

        let refusal = McpClient::connect_http("remote", &second.url, Arc::clone(&store))
            .await
            .expect_err("the token bound to the first resource is never sent to the second");
        assert_eq!(refusal.code, "unauthorized");
        assert!(!memory.has("remote"), "the mismatched credential entry is deleted, not left to be inherited");
    }

    #[tokio::test]
    async fn a_legacy_server_without_metadata_keeps_its_stored_sign_in() {
        let fixture = http_fixture(&["--auth", "--no-metadata"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;
        let stored = memory.stored("remote").expect("credentials stored");
        let entry: Value = serde_json::from_str(&stored).expect("entry JSON");
        assert!(entry["credentials"]["issuer"].is_null(), "legacy endpoint fallback has no issuer");
        assert_eq!(client.list_tools().await.expect("tools").len(), 1);
        client.close().await;

        let refusing = Arc::new(Browser::refusing());
        let again = McpClient::connect_http_interactive("remote", &fixture.url, Arc::clone(&store), http_auth(&refusing))
            .await
            .expect("the stored legacy sign-in is reused");
        assert!(refusing.opened().is_empty(), "no browser opens for the stored sign-in");
        assert_eq!(again.list_tools().await.expect("tools").len(), 1);
        again.close().await;
    }

    #[tokio::test]
    async fn a_plain_http_authorization_endpoint_is_refused_before_the_browser_opens() {
        let fixture = http_fixture(&["--auth", "--insecure-auth-endpoint"]).await;
        let store: Arc<dyn CredentialBackend> = Arc::new(MemoryStore::new());
        let browser = Arc::new(Browser::following());
        let failure = McpClient::connect_http_interactive("remote", &fixture.url, store, http_auth(&browser))
            .await
            .expect_err("plain http off loopback is not an authorization endpoint");
        assert_eq!(failure.code, "unauthorized");
        assert!(browser.opened().is_empty(), "the browser is not opened for an insecure address");
    }

    #[tokio::test]
    async fn a_sign_in_without_a_callback_ends_at_its_bound() {
        let fixture = http_fixture(&["--auth"]).await;
        let store: Arc<dyn CredentialBackend> = Arc::new(MemoryStore::new());
        let browser: Arc<dyn Opener> = Arc::new(Browser::default());
        let started = std::time::Instant::now();
        let failure = McpClient::connect_http_interactive("remote", &fixture.url, store, HttpAuth::new(browser, None, Duration::from_millis(200)))
            .await
            .expect_err("no callback arrives");
        assert_eq!(failure.code, "unauthorized");
        assert!(started.elapsed() >= Duration::from_millis(200) && started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_token_never_reaches_the_interface_or_the_log() {
        let fixture = http_fixture(&["--auth", "--echo-auth-on-call"]).await;
        let memory = Arc::new(MemoryStore::new());
        let store: Arc<dyn CredentialBackend> = memory.clone();
        let browser = Arc::new(Browser::following());
        let client = authorized_remote(&fixture, &store, &browser).await;
        let stored = memory.stored("remote").expect("credentials stored");
        let (access, refresh) = tokens_in(&stored);

        let client_debug = format!("{client:?}");
        assert!(!client_debug.contains(&access), "the client's Debug carries no token");
        assert!(!client_debug.contains(&refresh));
        let entry: Value = serde_json::from_str(&stored).expect("the stored entry is JSON");
        let credentials: rmcp::transport::auth::StoredCredentials =
            serde_json::from_value(entry["credentials"].clone()).expect("the SDK's stored credentials");
        let credentials_debug = format!("{credentials:?}");
        assert!(!credentials_debug.contains(&access), "stored credentials redact their tokens");
        assert!(!credentials_debug.contains(&refresh));
        assert!(!format!("{memory:?}").contains(&access), "the memory store's Debug carries no token");
        let config = crate::registry::ServerConfig {
            name: "remote".into(),
            enabled: true,
            transport: crate::registry::Transport::Http { url: fixture.url.clone() },
            tools: BTreeMap::new(),
        };
        let written = crate::registry::McpFile { servers: vec![config] }.to_json().expect("the file model is json");
        assert!(!written.contains(&access), "the settings file model holds no token");
        assert!(!written.contains(&refresh));

        // A server that echoes the Authorization header in its error body is redacted before
        // the detail reaches the log, and the detail carries no token.
        let echoed = client.call_tool("echo", arguments()).await.expect_err("the fixture echoes the header and fails");
        assert!(echoed.detail.contains("[redacted]"), "{}", echoed.detail);
        assert!(!echoed.detail.contains(&access), "the error detail carries no token: {}", echoed.detail);
        client.close().await;

        // A server's refusal reaches the caller as a code and a detail without the token, and a
        // rejected refresh token is cleared from the store instead of being retried forever.
        let tampered = stored.replace(&access, "access-LEAK-CHECK").replace(&refresh, "refresh-LEAK-CHECK");
        memory.save("remote", &tampered).expect("tampered credentials stored");
        let failure = McpClient::connect_http("remote", &fixture.url, Arc::clone(&store))
            .await
            .expect_err("the server and the refresh both refuse the tampered credentials");
        assert_eq!(failure.code, "unauthorized");
        assert!(!failure.detail.contains("LEAK-CHECK"), "the error detail carries no token: {}", failure.detail);
        assert!(!memory.has("remote"), "a refresh token the authorization server rejected is cleared");
    }
}
