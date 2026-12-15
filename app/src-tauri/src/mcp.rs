//! The other applications' servers in the app: connect the enabled ones, keep their state, and
//! hand their allowed tools to the model's registry (T9.3/T9.4).
//!
//! The host is a cache of live stdio clients. It never writes `mcp.json` here; the Connected
//! apps page's own commands read and write the file, and the host follows a refresh. A failure
//! is a state and a code, never an error that reaches the panel raw.
//!
//! A refresh reconciles: a server whose saved definition changed is restarted, and a client that
//! stopped answering is dropped and started again, so a hand-edited permission (or a crashed
//! process) is never left looking applied when it is not.

use crate::AppState;
use crate::log::{info, warning};
use buddy_ai::ToolHandler;
use buddy_mcp::{McpClient, McpFailure, Permission, ServerConfig, ToolInfo, Transport};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

struct Connected {
    server: ServerConfig,
    client: Arc<McpClient>,
    tools: Vec<ToolInfo>,
    /// Set when the server is disconnected or a tool stops being allowed; an in-flight call
    /// stops waiting and the protocol request is cancelled.
    cancel: watch::Sender<bool>,
}

/// One live server as `handlers` snapshots it: its saved definition, client, tools and
/// cancellation signal.
type Offered = (ServerConfig, Arc<McpClient>, Vec<ToolInfo>, watch::Receiver<bool>);

/// The live clients, by server name.
#[derive(Default)]
pub struct McpHost {
    connected: Arc<Mutex<BTreeMap<String, Connected>>>,
    last_error: Arc<Mutex<BTreeMap<String, String>>>,
    calls: Arc<Mutex<Vec<CallRecord>>>,
    /// One connect at a time: the launch refresh and a page action can otherwise both spawn
    /// the same server and one child would be left running with no owner.
    connecting: tokio::sync::Mutex<()>,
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
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ServerView {
    pub name: String,
    pub enabled: bool,
    /// "local" or "remote", in plain words for the page.
    pub transport: &'static str,
    /// "not set up", "unreachable", "connected", or "not available" for a transport this
    /// version does not carry.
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
        McpHost::default()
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
                    entry.cancel.send_replace(true);
                }
                errors.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(server.to_string(), "unreachable".to_string());
            }
        });
        let allowed: crate::tools::mcp::Allowed = {
            let connected = Arc::clone(&self.connected);
            Arc::new(move |server, tool| {
                connected
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(server)
                    .is_some_and(|entry| entry.server.tools.get(tool) == Some(&Permission::Allow))
            })
        };
        let live: Vec<Offered> = {
            let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            connected.values().map(|entry| (entry.server.clone(), Arc::clone(&entry.client), entry.tools.clone(), entry.cancel.subscribe())).collect()
        };
        live.into_iter()
            .flat_map(|(server, client, tools, cancel)| {
                let live = crate::tools::mcp::Live { allowed: Arc::clone(&allowed), cancel, recorder: Some(Arc::clone(&recorder)) };
                crate::tools::mcp::allowed_tools(&server, client, &tools, live)
            })
            .collect()
    }

    /// Connects one enabled server. A live client whose saved definition still matches is
    /// asked for its tool list again — a client that no longer answers is restarted once; a
    /// changed definition restarts it too, so a hand-edited permission is never kept stale.
    pub async fn connect(&self, server: &ServerConfig) -> Result<(), McpFailure> {
        let _connecting = self.connecting.lock().await;
        if !server.enabled {
            self.disconnect(&server.name);
            return Ok(());
        }
        if matches!(server.transport, Transport::Http { .. }) {
            self.disconnect(&server.name);
            // The remote transport is T9.5: a saved one is a state, not an outage.
            return Err(McpFailure::new("not_available", "the remote transport is not built"));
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
            Transport::Http { .. } => unreachable!("a remote server was refused above"),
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
        let (cancel, _) = watch::channel(false);
        self.connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(server.name.clone(), Connected { server: server.clone(), client: Arc::new(client), tools, cancel });
        Ok(())
    }

    /// Drops a server's client and stops its in-flight calls; a later call reconnects on the
    /// next refresh.
    pub fn disconnect(&self, name: &str) {
        let entry = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(name);
        if let Some(entry) = entry {
            entry.cancel.send_replace(true);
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
                entry.cancel.send_replace(true);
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
                let state = if remote {
                    "not available"
                } else if live.is_some() {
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
                        })
                        .collect(),
                    None => server
                        .tools
                        .iter()
                        .map(|(name, permission)| ToolView { name: name.clone(), description: None, permission: *permission })
                        .collect(),
                };
                ServerView {
                    name: server.name.clone(),
                    enabled: server.enabled,
                    transport: if remote { "remote" } else { "local" },
                    state,
                    error: if server.enabled && !remote { errors.get(&server.name).cloned() } else { None },
                    tools,
                }
            })
            .collect();
        McpView { configured, file: file.display().to_string(), servers, calls, error: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_mcp::{Permission, Transport};
    use serde_json::Map;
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

    #[tokio::test]
    async fn a_remote_server_is_not_available_rather_than_unreachable() {
        let host = McpHost::new();
        let mut remote = server("remote", true, Permission::Allow);
        remote.transport = Transport::Http { url: "https://mcp.acme.dev/mcp".into() };
        assert_eq!(host.connect(&remote).await.unwrap_err().code, "not_available");
        host.refresh(&[remote.clone()]).await;
        let shown = view(&host, &[remote]);
        assert_eq!(shown.servers[0].state, "not available");
        assert_eq!(shown.servers[0].error, None, "an unbuilt transport is not an outage");
        assert_eq!(shown.servers[0].transport, "remote");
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

/// Enables or disables one server. Saved and connected stay different states: a failed
/// connection leaves the server saved, enabled and unreachable. A remote server cannot be
/// enabled: this version does not carry its transport.
#[tauri::command]
pub async fn mcp_set_enabled(state: State<'_, Arc<AppState>>, name: String, enabled: bool) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let mut file = load(&path)?;
    let Some(server) = file.servers.iter_mut().find(|server| server.name == name) else {
        return Err(CmdError::new("unknown_server"));
    };
    if enabled && matches!(server.transport, Transport::Http { .. }) {
        return Err(CmdError::new("not_available"));
    }
    server.enabled = enabled;
    let updated = server.clone();
    save(&path, &file)?;
    if enabled {
        state.mcp.clear_error(&updated.name);
        if let Err(error) = state.mcp.connect(&updated).await {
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
    Ok(state.mcp.view(&file.servers, true, &path))
}

/// Drops a live connection without changing the saved server; the next refresh reconnects it.
#[tauri::command]
pub fn mcp_disconnect(state: State<'_, Arc<AppState>>, name: String) -> McpView {
    state.mcp.disconnect(&name);
    view(&state)
}
