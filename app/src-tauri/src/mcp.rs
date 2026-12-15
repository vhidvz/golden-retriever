//! The other applications' servers in the app: connect the enabled ones, keep their state, and
//! hand their allowed tools to the model's registry (T9.3/T9.4).
//!
//! The host is a cache of live stdio clients. It never writes `mcp.json` here; the Connected
//! apps page's own commands read and write the file, and the host follows a refresh. A failure
//! is a state and a code, never an error that reaches the panel raw.

use crate::AppState;
use crate::log::{info, warning};
use buddy_ai::ToolHandler;
use buddy_mcp::{McpClient, McpFailure, ServerConfig, ToolInfo, Transport};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

struct Connected {
    server: ServerConfig,
    client: Arc<McpClient>,
    tools: Vec<ToolInfo>,
}

/// The live clients, by server name.
#[derive(Default)]
pub struct McpHost {
    connected: Mutex<BTreeMap<String, Connected>>,
    last_error: Mutex<BTreeMap<String, String>>,
    calls: Arc<Mutex<Vec<CallRecord>>>,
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
    pub permission: buddy_mcp::Permission,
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
}

impl McpHost {
    pub fn new() -> McpHost {
        McpHost::default()
    }

    /// The allowed tools of every connected server, for the model's registry. A call is
    /// recorded for the Connected apps page: the server, the tool, the time and the outcome,
    /// never the arguments or the output.
    pub fn handlers(&self) -> Vec<Arc<dyn ToolHandler>> {
        let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let calls = Arc::clone(&self.calls);
        let recorder: crate::tools::mcp::Recorder = Arc::new(move |server, tool, outcome| {
            let mut calls = calls.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            calls.push(CallRecord { server: server.to_string(), tool: tool.to_string(), at: crate::life::now() as i64, outcome });
            if calls.len() > 50 {
                calls.remove(0);
            }
        });
        connected
            .values()
            .flat_map(|entry| crate::tools::mcp::allowed_tools(&entry.server, Arc::clone(&entry.client), &entry.tools, Some(Arc::clone(&recorder))))
            .collect()
    }

    /// Connects one enabled server if it is not already connected; a disabled one is dropped.
    pub async fn connect(&self, server: &ServerConfig) -> Result<(), McpFailure> {
        if !server.enabled {
            self.disconnect(&server.name);
            return Ok(());
        }
        if self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(&server.name) {
            return Ok(());
        }
        let client = match &server.transport {
            Transport::Stdio { command, args, env } => McpClient::connect_stdio(&server.name, command, args, env).await,
            // The remote transport is T9.5; a configured remote server reads unreachable.
            Transport::Http { .. } => Err(McpFailure::new("unreachable", "the remote transport is not built")),
        }?;
        let tools = client.list_tools().await?;
        info!("MCP server '{}' connected with {} tool(s)", server.name, tools.len());
        self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&server.name);
        self.connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(server.name.clone(), Connected { server: server.clone(), client: Arc::new(client), tools });
        Ok(())
    }

    /// Drops a server's client; a later call reconnects on the next refresh.
    pub fn disconnect(&self, name: &str) {
        if self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(name).is_some() {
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
                self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(server.name.clone(), error.code.to_string());
            }
        }
    }

    /// Records a connection failure for the page without retrying.
    pub fn note_error(&self, name: &str, code: &str) {
        self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(name.to_string(), code.to_string());
    }

    /// Updates the live client's permissions without reconnecting.
    pub fn set_permission(&self, server: &str, tool: &str, permission: Permission) {
        if let Some(entry) = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(server) {
            entry.server.tools.insert(tool.to_string(), permission);
        }
    }

    /// The page's view: every configured server, its runtime state and its tools.
    pub fn view(&self, servers: &[ServerConfig], configured: bool, file: &std::path::Path) -> McpView {
        let connected = self.connected.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let errors = self.last_error.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let calls = self.calls.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let servers = servers
            .iter()
            .map(|server| {
                let live = connected.get(&server.name);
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
                            permission: server.tools.get(&tool.name).copied().unwrap_or(buddy_mcp::Permission::Deny),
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
                    transport: match server.transport {
                        Transport::Stdio { .. } => "local",
                        Transport::Http { .. } => "remote",
                    },
                    state,
                    error: errors.get(&server.name).cloned(),
                    tools,
                }
            })
            .collect();
        McpView { configured, file: file.display().to_string(), servers, calls }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_mcp::{Permission, Transport};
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
        let mut tools = BTreeMap::new();
        tools.insert("echo".into(), echo);
        ServerConfig {
            name: name.into(),
            enabled,
            transport: Transport::Stdio { command: "node".into(), args: vec![fixture(), "modern".into()], env: BTreeMap::new() },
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
    async fn a_remote_server_reads_unreachable_until_its_transport_exists() {
        let host = McpHost::new();
        let mut remote = server("remote", true, Permission::Allow);
        remote.transport = Transport::Http { url: "https://mcp.acme.dev/mcp".into() };
        assert_eq!(host.connect(&remote).await.unwrap_err().code, "unreachable");
        host.refresh(&[remote.clone()]).await;
        assert_eq!(view(&host, &[remote]).servers[0].state, "unreachable");
    }
}

// --- The Connected apps page's commands (T9.4) -------------------------------------------

use crate::error::CmdError;
use crate::paths::write_atomically;
use buddy_mcp::{McpFile as File, Permission};
use std::path::Path;
use tauri::State;

fn load(path: &Path) -> Result<File, CmdError> {
    match File::load(path) {
        Ok(Some(file)) => Ok(file),
        Ok(None) => Err(CmdError::new("not_configured")),
        Err(error) => {
            warning!("the MCP settings are invalid (code {})", error.code);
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

fn view(state: &AppState) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    match File::load(&path) {
        Ok(Some(file)) => Ok(state.mcp.view(&file.servers, true, &path)),
        Ok(None) => Ok(state.mcp.view(&[], false, &path)),
        Err(error) => {
            warning!("the MCP settings are invalid (code {})", error.code);
            Err(CmdError::new("invalid"))
        }
    }
}

#[tauri::command]
pub fn mcp_state(state: State<'_, Arc<AppState>>) -> Result<McpView, CmdError> {
    view(&state)
}

/// Reads the file again and connects every enabled server; a failed one is a state, not an
/// error.
#[tauri::command]
pub async fn mcp_refresh(state: State<'_, Arc<AppState>>) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let file = load(&path)?;
    state.mcp.refresh(&file.servers).await;
    Ok(state.mcp.view(&file.servers, true, &path))
}

/// Enables or disables one server. Saved and connected stay different states: a failed
/// connection leaves the server saved, enabled and unreachable.
#[tauri::command]
pub async fn mcp_set_enabled(state: State<'_, Arc<AppState>>, name: String, enabled: bool) -> Result<McpView, CmdError> {
    let path = state.paths.mcp_file();
    let mut file = load(&path)?;
    let Some(server) = file.servers.iter_mut().find(|server| server.name == name) else {
        return Err(CmdError::new("unknown_server"));
    };
    server.enabled = enabled;
    let updated = server.clone();
    save(&path, &file)?;
    if enabled {
        if let Err(error) = state.mcp.connect(&updated).await {
            warning!("MCP server '{}' cannot connect: {}: {}", updated.name, error.code, error.detail);
            state.mcp.note_error(&updated.name, error.code);
        }
    } else {
        state.mcp.disconnect(&updated.name);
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

/// Drops a live connection without changing the saved server; the next refresh reconnects it.
#[tauri::command]
pub fn mcp_disconnect(state: State<'_, Arc<AppState>>, name: String) -> Result<McpView, CmdError> {
    state.mcp.disconnect(&name);
    view(&state)
}
