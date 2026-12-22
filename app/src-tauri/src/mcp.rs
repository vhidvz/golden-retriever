//! The other applications' servers in the app: connect the enabled ones, keep their state, and
//! hand their allowed tools to the model's registry (T9.3/T9.4).
//!
//! The host is a cache of live clients, local over stdio or remote over Streamable HTTP. It
//! never writes `mcp.json` here; the Connected apps page's own commands read and write the
//! file, and the host follows a refresh. Remote OAuth tokens live only in the OS credential
//! store through [`buddy_mcp::CredentialBackend`]; a failure is a state and a code, never an
//! error that reaches the panel raw and never a token.
//!
//! A refresh reconciles: a server whose saved definition changed is restarted, and a client that
//! stopped answering is dropped and started again, so a hand-edited permission (or a crashed
//! process) is never left looking applied when it is not.

use crate::AppState;
use crate::log::{info, warning};
use buddy_ai::ToolHandler;
use buddy_mcp::oauth::{self, CredentialBackend, KeyringStore};
use buddy_mcp::{HttpAuth, McpClient, McpFailure, Permission, ServerConfig, ToolInfo, Transport};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};

/// How long the person has to finish signing in to a remote server in the browser.
pub const MCP_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(120);

struct Connected {
    server: ServerConfig,
    client: Arc<McpClient>,
    tools: Vec<ToolInfo>,
    /// Bumped when the server is disconnected or a tool's permission changes; an in-flight
    /// call or a waiting approval compares its start generation and stops waiting. A later
    /// grant snapshots the new generation, so a past revocation never latches.
    cancel: watch::Sender<u64>,
}

/// One live server as `handlers` snapshots it: its saved definition, client, tools and
/// cancellation generation.
type Offered = (ServerConfig, Arc<McpClient>, Vec<ToolInfo>, watch::Receiver<u64>);

/// One call waiting for the person's approval, as the panel shows it. The arguments are the
/// model's own, shown once and never logged or persisted.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct PendingCallView {
    pub id: String,
    pub server: String,
    pub tool: String,
    pub description: Option<String>,
    pub arguments: serde_json::Value,
    pub destructive: bool,
}

struct PendingCall {
    view: PendingCallView,
    answer: Option<oneshot::Sender<bool>>,
}

/// Removes a pending approval if the wait ends without an answer (the turn was stopped).
struct PendingGuard {
    id: String,
    pending: Arc<Mutex<BTreeMap<String, PendingCall>>>,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.id);
    }
}

/// The live clients, by server name.
pub struct McpHost {
    connected: Arc<Mutex<BTreeMap<String, Connected>>>,
    last_error: Arc<Mutex<BTreeMap<String, String>>>,
    calls: Arc<Mutex<Vec<CallRecord>>>,
    pending: Arc<Mutex<BTreeMap<String, PendingCall>>>,
    /// One connect at a time: the launch refresh and a page action can otherwise both spawn
    /// the same server and one child would be left running with no owner.
    connecting: tokio::sync::Mutex<()>,
    /// Where remote servers' OAuth credentials live. The app passes the OS credential store;
    /// a test substitutes an in-memory one so no real store is touched.
    credentials: Arc<dyn CredentialBackend>,
}

impl Default for McpHost {
    fn default() -> McpHost {
        McpHost::new()
    }
}

/// One line of the call log.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CallRecord {
    pub server: String,
    pub tool: String,
    pub at: i64,
    pub outcome: &'static str,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ToolView {
    pub name: String,
    pub description: Option<String>,
    pub permission: Permission,
    /// True when the server's annotations mark the tool destructive (or leave them off), so
    /// every call is confirmed before it runs. Known only while the server is connected.
    pub destructive: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ServerView {
    pub name: String,
    pub enabled: bool,
    /// "local" or "remote", in plain words for the page.
    pub transport: &'static str,
    /// "not set up", "unreachable" or "connected".
    pub state: &'static str,
    pub error: Option<String>,
    pub tools: Vec<ToolView>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct McpView {
    pub configured: bool,
    pub file: String,
    pub servers: Vec<ServerView>,
    pub calls: Vec<CallRecord>,
    /// The saved file's own code when it could not be read; the page words it and names the
    /// file. `None` when the file was read.
    pub error: Option<String>,
}

impl McpHost {
    pub fn new() -> McpHost {
        McpHost::with_store(Arc::new(KeyringStore))
    }

    pub fn with_store(credentials: Arc<dyn CredentialBackend>) -> McpHost {
        McpHost {
            connected: Arc::default(),
            last_error: Arc::default(),
            calls: Arc::default(),
            pending: Arc::default(),
            connecting: tokio::sync::Mutex::new(()),
            credentials,
        }
    }

    /// The allowed tools of every connected server, for the model's registry. A call is
    /// recorded for the Connected apps page: the server, the tool, the time and the outcome,
    /// never the arguments or the output. A call that finds the server gone drops it, so the
    /// next refresh starts it again instead of keeping a dead client looking connected.
    pub fn handlers(&self) -> Vec<Arc<dyn ToolHandler>> {
        let calls = Arc::clone(&self.calls);
        let connected = Arc::clone(&self.connected);
        let errors = Arc::clone(&self.last_error);
        let recorder: crate::tools::mcp::Recorder = Arc::new(move |server, tool, outcome| {
            {
                let mut log = calls.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                log.push(CallRecord { server: server.to_string(), tool: tool.to_string(), at: crate::life::now() as i64, outcome });
                if log.len() > 50 {
                    log.remove(0);
                }
            }
            if outcome == "unreachable" {
                let entry = connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(server);
                if let Some(entry) = entry {
                    entry.cancel.send_modify(|generation| *generation = generation.wrapping_add(1));
                }
                errors.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(server.to_string(), "unreachable".to_string());
            }
        });
        let permission: crate::tools::mcp::PermissionOf = {
            let connected = Arc::clone(&self.connected);
            Arc::new(move |server, tool| {
                connected
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(server)
                    .and_then(|entry| entry.server.tools.get(tool).copied())
                    .unwrap_or(Permission::Deny)
            })
        };
        let approver: crate::tools::mcp::Approver = {
            let pending = Arc::clone(&self.pending);
            Arc::new(move |ask| {
                let pending = Arc::clone(&pending);
                Box::pin(async move {
                    let id = uuid::Uuid::new_v4().to_string();
                    let (sender, receiver) = oneshot::channel();
                    let view = PendingCallView {
                        id: id.clone(),
                        server: ask.server,
                        tool: ask.tool,
                        description: ask.description,
                        arguments: ask.arguments,
                        destructive: ask.destructive,
                    };
                    pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(id.clone(), PendingCall { view, answer: Some(sender) });
                    let guard = PendingGuard { id, pending };
                    let allowed = receiver.await.unwrap_or(false);
                    drop(guard);
                    allowed
                })
            })
        };
        let live: Vec<Offered> = {
            let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            connected.values().map(|entry| (entry.server.clone(), Arc::clone(&entry.client), entry.tools.clone(), entry.cancel.subscribe())).collect()
        };
        live.into_iter()
            .flat_map(|(server, client, tools, cancel)| {
                let live = crate::tools::mcp::Live {
                    permission: Arc::clone(&permission),
                    approver: Some(Arc::clone(&approver)),
                    cancel,
                    recorder: Some(Arc::clone(&recorder)),
                };
                crate::tools::mcp::allowed_tools(&server, client, &tools, live)
            })
            .collect()
    }

    /// Connects one enabled server without opening a browser: a remote server uses only the
    /// credentials already stored for it (`unauthorized` when it needs the person's sign-in).
    pub async fn connect(&self, server: &ServerConfig) -> Result<(), McpFailure> {
        self.connect_with(server, None).await
    }

    /// Connects one enabled server and, for a remote server that asks for authorization,
    /// opens the browser sign-in once. The page's Connect button uses this path.
    pub async fn connect_interactive(&self, server: &ServerConfig, auth: HttpAuth<'_>) -> Result<(), McpFailure> {
        self.connect_with(server, Some(auth)).await
    }

    /// Connects one enabled server. A live client whose saved definition still matches is
    /// asked for its tool list again — a client that no longer answers is restarted once; a
    /// changed definition restarts it too, so a hand-edited permission is never kept stale.
    async fn connect_with(&self, server: &ServerConfig, auth: Option<HttpAuth<'_>>) -> Result<(), McpFailure> {
        let _connecting = self.connecting.lock().await;
        if !server.enabled {
            self.disconnect(&server.name);
            return Ok(());
        }
        let same = {
            let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            connected.get(&server.name).filter(|entry| &entry.server == server).map(|entry| Arc::clone(&entry.client))
        };
        match same {
            Some(client) => match client.list_tools().await {
                Ok(tools) => {
                    if let Some(entry) = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(&server.name) {
                        entry.tools = tools;
                    }
                    self.clear_error(&server.name);
                    return Ok(());
                }
                Err(error) => {
                    warning!("MCP server '{}' stopped answering ({}: {}); reconnecting", server.name, error.code, error.detail);
                    self.disconnect(&server.name);
                }
            },
            None => self.disconnect(&server.name),
        }
        let mut client = match &server.transport {
            Transport::Stdio { command, args, env } => McpClient::connect_stdio(&server.name, command, args, env).await,
            Transport::Http { url } => match auth {
                Some(auth) => McpClient::connect_http_interactive(&server.name, url, Arc::clone(&self.credentials), auth).await,
                None => McpClient::connect_http(&server.name, url, Arc::clone(&self.credentials)).await,
            },
        }?;
        let tools = match client.list_tools().await {
            Ok(tools) => tools,
            Err(error) => {
                client.close().await;
                return Err(error);
            }
        };
        // The server's own diagnostics go to the app's log, never into the interface and never
        // into the protocol stream. A chatty server is cut so it cannot fill the log.
        if let Some(stderr) = client.take_stderr() {
            let name = server.name.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncBufReadExt;
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                let mut seen = 0usize;
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    seen += 1;
                    if seen <= 200 {
                        let line: String = line.chars().take(400).collect();
                        warning!("MCP server '{name}' stderr: {line}");
                    } else if seen == 201 {
                        warning!("MCP server '{name}' stderr: further output was not logged");
                    }
                }
            });
        }
        info!("MCP server '{}' connected with {} tool(s)", server.name, tools.len());
        self.clear_error(&server.name);
        let (cancel, _) = watch::channel(0u64);
        self.connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(server.name.clone(), Connected { server: server.clone(), client: Arc::new(client), tools, cancel });
        Ok(())
    }

    /// Removes a server's stored remote credentials; called when the server is removed from
    /// the file, so a later server with the same name never inherits them.
    pub fn forget_credentials(&self, name: &str) {
        oauth::forget(name, self.credentials.as_ref());
    }

    /// Drops a server's client and stops its in-flight calls; a later call reconnects on the
    /// next refresh.
    pub fn disconnect(&self, name: &str) {
        let entry = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(name);
        if let Some(entry) = entry {
            entry.cancel.send_modify(|generation| *generation = generation.wrapping_add(1));
            info!("MCP server '{name}' disconnected");
        }
    }

    /// Connects every enabled server and drops the rest. A failed server records its code and
    /// never stops the others.
    pub async fn refresh(&self, servers: &[ServerConfig]) {
        let wanted: Vec<&ServerConfig> = servers.iter().filter(|server| server.enabled).collect();
        let live: Vec<String> = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).keys().cloned().collect();
        for name in live {
            if !wanted.iter().any(|server| server.name == name) {
                self.disconnect(&name);
            }
        }
        for server in wanted {
            if let Err(error) = self.connect(server).await {
                warning!("MCP server '{}' cannot connect: {}: {}", server.name, error.code, error.detail);
                self.note_error(&server.name, error.code);
            }
        }
    }

    /// Records a connection failure for the page without retrying.
    pub fn note_error(&self, name: &str, code: &str) {
        self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(name.to_string(), code.to_string());
    }

    /// Forgets a server's last failure; a later failure records a new one.
    pub fn clear_error(&self, name: &str) {
        self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(name);
    }

    /// Updates the live client's permissions without reconnecting; a tool that stops being
    /// allowed stops the server's in-flight call.
    pub fn set_permission(&self, server: &str, tool: &str, permission: Permission) {
        if let Some(entry) = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(server) {
            let before = entry.server.tools.insert(tool.to_string(), permission);
            if permission != Permission::Allow && before != Some(permission) {
                entry.cancel.send_modify(|generation| *generation = generation.wrapping_add(1));
            }
        }
    }

    /// The page's view: every configured server, its runtime state and its tools.
    pub fn view(&self, servers: &[ServerConfig], configured: bool, file: &std::path::Path) -> McpView {
        let calls = self.calls.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let errors = self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let servers = servers
            .iter()
            .map(|server| {
                let live = connected.get(&server.name);
                let remote = matches!(server.transport, Transport::Http { .. });
                let state = if live.is_some() {
                    "connected"
                } else if server.enabled && errors.contains_key(&server.name) {
                    "unreachable"
                } else {
                    "not set up"
                };
                let tools = match live {
                    Some(entry) => entry
                        .tools
                        .iter()
                        .map(|tool| ToolView {
                            name: tool.name.clone(),
                            description: tool.description.clone(),
                            permission: server.tools.get(&tool.name).copied().unwrap_or(Permission::Deny),
                            destructive: tool.destructive,
                        })
                        .collect(),
                    None => server
                        .tools
                        .iter()
                        .map(|(name, permission)| ToolView { name: name.clone(), description: None, permission: *permission, destructive: false })
                        .collect(),
                };
                ServerView {
                    name: server.name.clone(),
                    enabled: server.enabled,
                    transport: if remote { "remote" } else { "local" },
                    state,
                    error: if server.enabled { errors.get(&server.name).cloned() } else { None },
                    tools,
                }
            })
            .collect();
        McpView { configured, file: file.display().to_string(), servers, calls, error: None }
    }

    /// The calls currently waiting for the person's approval.
    pub fn pending_calls(&self) -> Vec<PendingCallView> {
        self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).values().map(|pending| pending.view.clone()).collect()
    }

    /// Answers one waiting call. Unknown or already-answered ids are `None`; the answer
    /// reaches the waiting turn once and is never stored.
    pub fn answer_pending(&self, id: &str, allow: bool) -> Option<PendingCallView> {
        let entry = self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(id)?;
        if let Some(sender) = entry.answer {
            let _ = sender.send(allow);
        }
        Some(entry.view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_mcp::{MemoryStore, Permission, Transport};
    use serde_json::{Map, Value};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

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

    fn server(name: &str, enabled: bool, echo: Permission) -> ServerConfig {
        server_with(name, enabled, echo, "modern")
    }

    fn server_with(name: &str, enabled: bool, echo: Permission, mode: &str) -> ServerConfig {
        let mut tools = BTreeMap::new();
        tools.insert("echo".into(), echo);
        ServerConfig {
            name: name.into(),
            enabled,
            transport: Transport::Stdio { command: "node".into(), args: vec![fixture(), mode.into()], env: BTreeMap::new() },
            tools,
        }
    }

    fn view(host: &McpHost, servers: &[ServerConfig]) -> McpView {
        host.view(servers, true, Path::new("/tmp/mcp.json"))
    }

    #[tokio::test]
    async fn an_enabled_server_connects_and_hands_over_its_allowed_tools() {
        let host = McpHost::new();
        let server = server("test", true, Permission::Allow);
        host.connect(&server).await.expect("the test server connects");
        assert_eq!(host.handlers().len(), 1);
        let shown = view(&host, &[server]);
        assert_eq!(shown.servers[0].state, "connected");
        assert_eq!(shown.servers[0].tools[0].name, "echo");
        assert_eq!(shown.servers[0].tools[0].permission, Permission::Allow);
        host.disconnect("test");
    }

    #[tokio::test]
    async fn a_denied_tool_is_not_offered_and_a_disabled_server_never_connects() {
        let host = McpHost::new();
        let denied = server("test", true, Permission::Deny);
        host.connect(&denied).await.expect("the test server connects");
        assert!(host.handlers().is_empty(), "a denied tool is not handed to the model");
        assert_eq!(view(&host, std::slice::from_ref(&denied)).servers[0].state, "connected");
        host.disconnect("test");

        let disabled = server("off", false, Permission::Allow);
        host.connect(&disabled).await.expect("a disabled server is a no-op");
        assert_eq!(view(&host, &[disabled]).servers[0].state, "not set up");
    }

    #[tokio::test]
    async fn a_changed_permission_restarts_the_live_client() {
        let host = McpHost::new();
        let mut saved = server("test", true, Permission::Allow);
        host.connect(&saved).await.expect("the test server connects");
        assert_eq!(host.handlers().len(), 1);

        // What Refresh sees after the person edits mcp.json by hand.
        saved.tools.insert("echo".into(), Permission::Deny);
        host.connect(&saved).await.expect("the changed definition connects");
        assert!(host.handlers().is_empty(), "the revoked permission is applied to the model");
        assert_eq!(view(&host, &[saved]).servers[0].tools[0].permission, Permission::Deny);
        host.disconnect("test");
    }

    #[tokio::test]
    async fn a_permission_revoked_while_offered_is_refused_at_call_time() {
        let host = McpHost::new();
        let server = server("test", true, Permission::Allow);
        host.connect(&server).await.expect("the test server connects");
        let handlers = host.handlers();
        host.set_permission("test", "echo", Permission::Deny);
        let error = handlers[0].call(&Map::new()).await.expect_err("the tool is no longer allowed");
        assert!(matches!(error, buddy_ai::ToolError::Failed(code) if code == "denied"));
        assert_eq!(view(&host, &[server]).calls.last().map(|call| call.outcome), Some("blocked"));
        host.disconnect("test");
    }

    #[tokio::test]
    async fn a_failed_server_reads_unreachable_with_its_code() {
        let host = McpHost::new();
        let mut broken = server("broken", true, Permission::Allow);
        broken.transport = Transport::Stdio { command: "definitely-not-a-program-12345".into(), args: Vec::new(), env: BTreeMap::new() };
        host.refresh(&[broken.clone()]).await;
        let shown = view(&host, &[broken]);
        assert_eq!(shown.servers[0].state, "unreachable");
        assert_eq!(shown.servers[0].error.as_deref(), Some("unreachable"));
    }

    #[tokio::test]
    async fn a_crashed_server_is_dropped_and_starts_again_on_refresh() {
        let host = McpHost::new();
        let server = server_with("crash", true, Permission::Allow, "crash-call");
        host.connect(&server).await.expect("the test server connects");
        let handlers = host.handlers();
        let error = handlers[0].call(&Map::new()).await.expect_err("the child is gone");
        assert!(matches!(error, buddy_ai::ToolError::Failed(code) if code == "unreachable"));

        let shown = view(&host, std::slice::from_ref(&server));
        assert_eq!(shown.servers[0].state, "unreachable", "a dead client is not left looking connected");
        assert!(host.handlers().is_empty());
        host.refresh(std::slice::from_ref(&server)).await;
        assert_eq!(view(&host, &[server]).servers[0].state, "connected", "refresh starts it again");
        host.disconnect("crash");
    }

    struct HttpFixture {
        _child: tokio::process::Child,
        url: String,
    }

    async fn http_fixture(args: &[&str]) -> HttpFixture {
        use tokio::io::AsyncBufReadExt;
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("crates")
            .join("buddy-mcp")
            .join("tests")
            .join("fixtures")
            .join("mcp-http-server.mjs");
        let mut child = tokio::process::Command::new("node")
            .arg(&script)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("node starts the HTTP fixture");
        let stdout = child.stdout.take().expect("the fixture prints its port");
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), lines.next_line())
            .await
            .expect("the fixture reports its port")
            .expect("the banner is readable")
            .expect("a banner line");
        let port: u16 = line.strip_prefix("listening ").expect("the fixture banner").trim().parse().expect("a port");
        HttpFixture { url: format!("http://127.0.0.1:{port}/mcp"), _child: child }
    }

    /// A browser stand-in for the app test: it follows the authorization page as the system
    /// browser would, through the fixture's redirect to the loopback callback.
    #[derive(Default)]
    struct Browser {
        opened: Mutex<Vec<url::Url>>,
    }

    impl buddy_mcp::Opener for Browser {
        fn open_url(&self, page: &url::Url) -> Result<(), String> {
            self.opened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(page.clone());
            let page = page.clone();
            tokio::spawn(async move {
                let client =
                    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::limited(8)).build().expect("the test browser builds");
                let _ = client.get(page).send().await;
            });
            Ok(())
        }
    }

    fn tokens_in(stored: &str) -> (String, String) {
        let parsed: serde_json::Value = serde_json::from_str(stored).expect("stored credentials are JSON");
        let mut found = Vec::new();
        fn collect(value: &serde_json::Value, found: &mut Vec<String>) {
            match value {
                serde_json::Value::String(text) if text.starts_with("access-") || text.starts_with("refresh-") => found.push(text.clone()),
                serde_json::Value::Object(map) => map.values().for_each(|value| collect(value, found)),
                serde_json::Value::Array(items) => items.iter().for_each(|value| collect(value, found)),
                _ => {}
            }
        }
        collect(&parsed, &mut found);
        let access = found.iter().find(|value| value.starts_with("access-")).cloned().expect("an access token is stored");
        let refresh = found.iter().find(|value| value.starts_with("refresh-")).cloned().expect("a refresh token is stored");
        (access, refresh)
    }

    #[tokio::test]
    async fn a_remote_server_without_sign_in_reads_unauthorized_not_unreachable() {
        let fixture = http_fixture(&["--auth"]).await;
        let host = McpHost::with_store(Arc::new(MemoryStore::new()));
        let mut remote = server("remote", true, Permission::Allow);
        remote.transport = Transport::Http { url: fixture.url.clone() };
        host.refresh(&[remote.clone()]).await;
        let shown = view(&host, &[remote]);
        assert_eq!(shown.servers[0].state, "unreachable", "an authorization refusal is not connected");
        assert_eq!(shown.servers[0].error.as_deref(), Some("unauthorized"));
        assert_eq!(shown.servers[0].transport, "remote");
        assert!(host.handlers().is_empty());
    }

    #[tokio::test]
    async fn a_remote_server_connects_with_a_browser_sign_in_and_the_view_never_carries_a_token() {
        let fixture = http_fixture(&["--auth"]).await;
        let memory = Arc::new(MemoryStore::new());
        let host = McpHost::with_store(memory.clone());
        let mut saved = server("remote", true, Permission::Allow);
        saved.transport = Transport::Http { url: fixture.url.clone() };
        let browser = Browser::default();
        host.connect_interactive(&saved, HttpAuth { opener: &browser, language: Some("en"), timeout: std::time::Duration::from_secs(10) })
            .await
            .expect("the sign-in flow connects the remote server");
        assert_eq!(browser.opened.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).len(), 1, "one sign-in page opened");
        let handlers = host.handlers();
        assert_eq!(handlers.len(), 1);
        let mut args = Map::new();
        args.insert("text".into(), Value::String("hi".into()));
        assert_eq!(handlers[0].call(&args).await.expect("the remote tool runs"), "echo: hi");
        let shown = view(&host, std::slice::from_ref(&saved));
        assert_eq!(shown.servers[0].state, "connected");
        let shown_json = serde_json::to_string(&shown).expect("the view is JSON");
        let stored = memory.stored("remote").expect("the OAuth credentials are in the credential store");
        let (access, refresh) = tokens_in(&stored);
        assert!(!shown_json.contains(&access), "the view carries no access token");
        assert!(!shown_json.contains(&refresh), "the view carries no refresh token");
        let file = buddy_mcp::McpFile { servers: vec![saved.clone()] }.to_json().expect("the settings model is JSON");
        assert!(!file.contains(&access), "mcp.json carries no token");
        assert!(!file.contains(&refresh));
        host.disconnect("remote");
        host.forget_credentials("remote");
        assert!(!memory.has("remote"), "removing the server forgets its credentials");
    }

    #[test]
    fn a_form_server_is_saved_disabled_and_obeys_the_file_rules() {
        let form = |name: &str| NewServer {
            name: name.into(),
            transport: NewTransport::Stdio { command: "node".into(), args: vec!["server.mjs".into()], env: BTreeMap::new() },
        };
        let saved = with_server(File::default(), form("calendar")).expect("a valid server");
        assert!(!saved.servers[0].enabled, "adding never runs anything");
        assert!(saved.servers[0].tools.is_empty(), "no tool is allowed before the person says so");

        assert_eq!(with_server(saved.clone(), form("calendar")).unwrap_err().code, "duplicate_name");
        assert_eq!(with_server(saved, form("bad name")).unwrap_err().code, "bad_name");

        let docs = NewServer { name: "remote".into(), transport: NewTransport::Http { url: "https://example.com/mcp".into() } };
        assert_eq!(with_server(File::default(), docs).unwrap_err().code, "documentation_address");
        let secret = NewServer { name: "remote".into(), transport: NewTransport::Http { url: "https://mcp.acme.dev/mcp?token=x".into() } };
        assert_eq!(with_server(File::default(), secret).unwrap_err().code, "secret");
    }

    fn server_with_tools(name: &str, tools: &[(&str, Permission)]) -> ServerConfig {
        let mut configured = BTreeMap::new();
        for (tool, permission) in tools {
            configured.insert((*tool).to_string(), *permission);
        }
        ServerConfig {
            name: name.into(),
            enabled: true,
            transport: Transport::Stdio { command: "node".into(), args: vec![fixture(), "modern".into()], env: BTreeMap::new() },
            tools: configured,
        }
    }

    async fn wait_for_pending(host: &McpHost) -> PendingCallView {
        for _ in 0..200 {
            if let Some(view) = host.pending_calls().into_iter().next() {
                return view;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the approval request never appeared");
    }

    #[tokio::test]
    async fn an_ask_tool_shows_its_arguments_and_runs_only_when_approved() {
        let host = Arc::new(McpHost::new());
        let saved = server_with_tools("test", &[("echo", Permission::Ask)]);
        host.connect(&saved).await.expect("the test server connects");
        let handlers = host.handlers();
        assert_eq!(handlers.len(), 1, "Ask is offered to the model");
        let mut args = Map::new();
        args.insert("text".into(), Value::String("hi".into()));

        let running = {
            let handler = Arc::clone(&handlers[0]);
            let args = args.clone();
            tokio::spawn(async move {
                handler.approve(&args).await?;
                handler.call(&args).await
            })
        };
        let pending = wait_for_pending(&host).await;
        assert_eq!(pending.server, "test");
        assert_eq!(pending.tool, "echo");
        assert_eq!(pending.description.as_deref(), Some("Echo the text"));
        assert_eq!(pending.arguments, serde_json::json!({ "text": "hi" }), "the arguments are shown before the call");
        assert!(!pending.destructive, "a read-only tool needs approval only because it is Ask");
        assert_eq!(host.answer_pending(&pending.id, true).map(|view| view.id), Some(pending.id));
        assert_eq!(running.await.unwrap().expect("approved call"), "echo: hi");
        assert!(host.pending_calls().is_empty(), "an answered request is gone");
        assert_eq!(view(&host, std::slice::from_ref(&saved)).calls.last().map(|call| call.outcome), Some("done"));
        host.disconnect("test");
    }

    #[tokio::test]
    async fn a_denied_ask_tool_never_reaches_the_server() {
        let host = Arc::new(McpHost::new());
        let saved = server_with_tools("test", &[("echo", Permission::Ask)]);
        host.connect(&saved).await.expect("the test server connects");
        let handlers = host.handlers();
        let mut args = Map::new();
        args.insert("text".into(), Value::String("hi".into()));
        let running = {
            let handler = Arc::clone(&handlers[0]);
            let args = args.clone();
            tokio::spawn(async move {
                handler.approve(&args).await?;
                handler.call(&args).await
            })
        };
        let pending = wait_for_pending(&host).await;
        assert!(host.answer_pending(&pending.id, false).is_some());
        let error = running.await.unwrap().expect_err("the person said no");
        assert!(matches!(error, buddy_ai::ToolError::Failed(code) if code == "denied"));
        let shown = view(&host, &[saved]);
        assert_eq!(shown.calls.last().map(|call| call.outcome), Some("denied"));
        assert_eq!(shown.calls.len(), 1, "only the denial is logged");
        host.disconnect("test");
    }

    #[tokio::test]
    async fn a_destructive_tool_confirms_every_call_even_when_allowed() {
        let host = Arc::new(McpHost::new());
        let saved = server_with_tools("test", &[("delete", Permission::Allow)]);
        host.connect(&saved).await.expect("the test server connects");
        let handlers = host.handlers();
        assert_eq!(handlers.len(), 1);
        let shown = view(&host, std::slice::from_ref(&saved));
        let delete = shown.servers[0].tools.iter().find(|tool| tool.name == "delete").expect("delete");
        assert!(delete.destructive, "the page can say every call is confirmed");

        let mut args = Map::new();
        args.insert("name".into(), Value::String("old.txt".into()));
        for expected in ["deleted: old.txt", "deleted: old.txt"] {
            let running = {
                let handler = Arc::clone(&handlers[0]);
                let args = args.clone();
                tokio::spawn(async move {
                    handler.approve(&args).await?;
                    handler.call(&args).await
                })
            };
            let pending = wait_for_pending(&host).await;
            assert!(pending.destructive, "the sheet warns that the tool changes things");
            assert_eq!(pending.arguments, serde_json::json!({ "name": "old.txt" }));
            assert!(host.answer_pending(&pending.id, true).is_some());
            assert_eq!(running.await.unwrap().expect("approved call"), expected, "a second call asks again");
        }
        host.disconnect("test");
    }

    #[tokio::test]
    async fn revoking_while_an_approval_waits_releases_it_and_a_later_grant_still_runs() {
        let host = Arc::new(McpHost::new());
        let saved = server_with_tools("test", &[("echo", Permission::Ask)]);
        host.connect(&saved).await.expect("the test server connects");
        let handlers = host.handlers();
        let mut args = Map::new();
        args.insert("text".into(), Value::String("hi".into()));
        let running = {
            let handler = Arc::clone(&handlers[0]);
            let args = args.clone();
            tokio::spawn(async move { handler.approve(&args).await })
        };
        wait_for_pending(&host).await;
        host.set_permission("test", "echo", Permission::Deny);
        let error = running.await.unwrap().expect_err("the revocation reaches the waiting approval");
        assert!(matches!(error, buddy_ai::ToolError::Failed(code) if code == "cancelled"));
        assert_eq!(view(&host, std::slice::from_ref(&saved)).calls.last().map(|call| call.outcome), Some("blocked"));

        // Granting again does not keep the old cancellation: a new call snapshots the new generation.
        host.set_permission("test", "echo", Permission::Allow);
        assert_eq!(handlers[0].call(&args).await.expect("allowed again"), "echo: hi");
        host.disconnect("test");
    }
}

// --- The Connected apps page's commands (T9.4) -------------------------------------------

use crate::error::CmdError;
use crate::paths::write_atomically;
use buddy_mcp::McpFile as File;
use std::path::Path;
use tauri::State;

fn load(path: &Path) -> Result<File, CmdError> {
    match File::load(path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(CmdError::new("not_configured")),
        Err(error) => {
            warning!("the MCP settings are invalid: {}: {}", error.code, error.detail);
            Err(CmdError::new("invalid"))
        }
    }
}

fn save(path: &Path, file: &File) -> Result<(), CmdError> {
    let text = file.to_json().map_err(|error| {
        warning!("the MCP settings could not be written: {}", error.detail);
        CmdError::new("internal")
    })?;
    write_atomically(path, text.as_bytes()).map_err(|error| {
        warning!("the MCP settings could not be written: {error:#}");
        CmdError::new("internal")
    })
}

/// The page's view. An unreadable file is a view with its code, so the page can name the file;
/// the reason itself (with its line) stays in the log.
fn view(state: &AppState) -> McpView {
    let path = state.paths.mcp_file();
    match File::load(&path) {
        Ok(Some(file)) => state.mcp.view(&file.servers, true, &path),
        Ok(None) => state.mcp.view(&[], false, &path),
        Err(error) => {
            warning!("the MCP settings are invalid: {}: {}", error.code, error.detail);
            let mut shown = state.mcp.view(&[], true, &path);
            shown.error = Some(error.code.to_string());
            shown
        }
    }
}

#[tauri::command]
pub fn mcp_state(state: State<'_, Arc<AppState>>) -> McpView {
    view(&state)
}

/// Reads the file again and connects every enabled server; a failed one is a state, not an
/// error.
#[tauri::command]
pub async fn mcp_refresh(state: State<'_, Arc<AppState>>) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let shown = match File::load(&path) {
        Ok(Some(file)) => {
            state.mcp.refresh(&file.servers).await;
            state.mcp.view(&file.servers, true, &path)
        }
        Ok(None) => state.mcp.view(&[], false, &path),
        Err(error) => {
            warning!("the MCP settings are invalid: {}: {}", error.code, error.detail);
            let mut shown = state.mcp.view(&[], true, &path);
            shown.error = Some(error.code.to_string());
            shown
        }
    };
    Ok(shown)
}

/// Opens a link through the app's opener port, for the remote-server sign-in browser seam.
struct ShellOpener<'a>(&'a dyn crate::ports::Opener);

impl buddy_mcp::Opener for ShellOpener<'_> {
    fn open_url(&self, url: &url::Url) -> Result<(), String> {
        self.0.open_url(url)
    }
}

/// Enables or disables one server. Saved and connected stay different states: a failed
/// connection leaves the server saved, enabled and unreachable. Enabling a remote server may
/// open the system browser for its sign-in; disabling one keeps its stored credentials so it
/// can be turned on again without another sign-in.
#[tauri::command]
pub async fn mcp_set_enabled(app: tauri::AppHandle, state: State<'_, Arc<AppState>>, name: String, enabled: bool) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let mut file = load(&path)?;
    let Some(server) = file.servers.iter_mut().find(|server| server.name == name) else {
        return Err(CmdError::new("unknown_server"));
    };
    server.enabled = enabled;
    let updated = server.clone();
    save(&path, &file)?;
    if enabled {
        state.mcp.clear_error(&updated.name);
        let failure = match &updated.transport {
            Transport::Http { .. } => {
                let opener = crate::ports::AppOpener::new(app);
                let shell = ShellOpener(&opener);
                let language = state.life.language().filter(|language| language == "en" || language == "fa");
                let auth = HttpAuth { opener: &shell, language: language.as_deref(), timeout: MCP_SIGN_IN_TIMEOUT };
                state.mcp.connect_interactive(&updated, auth).await.err()
            }
            Transport::Stdio { .. } => state.mcp.connect(&updated).await.err(),
        };
        if let Some(error) = failure {
            warning!("MCP server '{}' cannot connect: {}: {}", updated.name, error.code, error.detail);
            state.mcp.note_error(&updated.name, error.code);
        }
    } else {
        state.mcp.disconnect(&updated.name);
        state.mcp.clear_error(&updated.name);
    }
    Ok(state.mcp.view(&file.servers, true, &path))
}

/// The person's answer for one tool: Allow, Ask or Deny. A saved answer never says connected.
#[tauri::command]
pub fn mcp_set_tool(state: State<'_, Arc<AppState>>, server: String, tool: String, permission: Permission) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let mut file = load(&path)?;
    let Some(entry) = file.servers.iter_mut().find(|entry| entry.name == server) else {
        return Err(CmdError::new("unknown_server"));
    };
    entry.tools.insert(tool.clone(), permission);
    save(&path, &file)?;
    state.mcp.set_permission(&server, &tool, permission);
    Ok(state.mcp.view(&file.servers, true, &path))
}

/// A server the person fills in on the page. It is saved **disabled**: adding a definition
/// never runs anything.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct NewServer {
    pub name: String,
    pub transport: NewTransport,
}

/// The form's transport; the same shape `mcp.json` uses.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
    },
}

impl NewServer {
    fn into_config(self) -> ServerConfig {
        ServerConfig {
            name: self.name,
            enabled: false,
            transport: match self.transport {
                NewTransport::Stdio { command, args, env } => Transport::Stdio { command, args, env },
                NewTransport::Http { url } => Transport::Http { url },
            },
            tools: BTreeMap::new(),
        }
    }
}

/// Appends one server to the file and runs the file's own validation, so the page's form and a
/// hand-edited file share every rule. A refused server is never written.
fn with_server(mut file: File, server: NewServer) -> Result<File, buddy_mcp::McpError> {
    file.servers.push(server.into_config());
    file.validate()?;
    Ok(file)
}

fn load_or_empty(path: &Path) -> Result<File, CmdError> {
    match File::load(path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Ok(File::default()),
        Err(error) => {
            warning!("the MCP settings are invalid: {}: {}", error.code, error.detail);
            Err(CmdError::new("invalid"))
        }
    }
}

#[tauri::command]
pub fn mcp_add_server(state: State<'_, Arc<AppState>>, server: NewServer) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let file = load_or_empty(&path)?;
    let file = with_server(file, server).map_err(|error| {
        warning!("the MCP settings refused a server: {}: {}", error.code, error.detail);
        CmdError::new(error.code)
    })?;
    save(&path, &file)?;
    Ok(state.mcp.view(&file.servers, true, &path))
}

#[tauri::command]
pub fn mcp_remove_server(state: State<'_, Arc<AppState>>, name: String) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let mut file = load(&path)?;
    let before = file.servers.len();
    file.servers.retain(|server| server.name != name);
    if file.servers.len() == before {
        return Err(CmdError::new("unknown_server"));
    }
    save(&path, &file)?;
    state.mcp.disconnect(&name);
    state.mcp.clear_error(&name);
    state.mcp.forget_credentials(&name);
    Ok(state.mcp.view(&file.servers, true, &path))
}

/// Drops a live connection without changing the saved server; the next refresh reconnects it.
#[tauri::command]
pub fn mcp_disconnect(state: State<'_, Arc<AppState>>, name: String) -> McpView {
    state.mcp.disconnect(&name);
    view(&state)
}

/// The calls waiting for the person's approval, with their arguments shown before anything
/// reaches the server. Nothing is queued here; these live only while the turn waits.
#[tauri::command]
pub fn mcp_pending_calls(state: State<'_, Arc<AppState>>) -> Vec<PendingCallView> {
    state.mcp.pending_calls()
}

/// The person's answer for one waiting call: Allow once or deny it. A refusal reaches the
/// model as a tool error; the call itself never runs.
#[tauri::command]
pub fn mcp_answer_call(state: State<'_, Arc<AppState>>, id: String, allow: bool) -> Result<Vec<PendingCallView>, CmdError> {
    if state.mcp.answer_pending(&id, allow).is_none() {
        return Err(CmdError::new("unknown_call"));
    }
    Ok(state.mcp.pending_calls())
}
