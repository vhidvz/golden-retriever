//! The `mcp.json` model and its validation.
//!
//! A well-formed file is **configured**, never **connected**: reachability is the client's to
//! observe, and no field here says a server answered. The file names servers and tools; it
//! never carries the app's own tokens, and a credential in a URL is refused (FR-MCP-6,
//! NFR-CONN-1).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use url::{Host, Url};

/// What a person may be shown about why a server is not usable. The interface words the code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpError {
    pub code: &'static str,
    pub detail: String,
}

impl McpError {
    pub fn new(code: &'static str, detail: impl Into<String>) -> McpError {
        McpError { code, detail: detail.into() }
    }
}

/// The most servers one file may name, and the most tools one server may be configured with or
/// list. The model's tools array and the page stay bounded (FR-MCP-5).
pub const MAX_SERVERS: usize = 20;
pub const MAX_TOOLS_PER_SERVER: usize = 200;

/// The whole `mcp.json` document.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpFile {
    #[serde(default)]
    pub servers: Vec<ServerConfig>,
}

/// One server the person configured.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub name: String,
    /// Off until the person connects it; saved and enabled are different states.
    #[serde(default)]
    pub enabled: bool,
    pub transport: Transport,
    /// Per-tool approvals. A tool absent here is denied until approved (T9.4).
    #[serde(default)]
    pub tools: BTreeMap<String, Permission>,
}

/// How the server is reached.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Transport {
    /// A command this computer runs; messages go over its stdio.
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// A remote Streamable HTTP endpoint (T9.5; OQ-23 for its sign-in).
    Http { url: String },
}

/// What the person allowed for one of a server's tools.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Allow,
    Ask,
    Deny,
}

impl McpFile {
    /// Parses and validates one document. Unknown keys, an unknown transport and every rule
    /// below are refused with the code the interface words.
    pub fn parse(text: &str) -> Result<McpFile, McpError> {
        let file: McpFile = serde_json::from_str(text).map_err(|error| {
            let message = error.to_string();
            // A bad transport expects exactly the transport variants; an unknown tool permission
            // expects the permission variants and is just another invalid document.
            let transport = message.contains("expected `stdio` or `http`");
            let code = if transport { "unknown_transport" } else { "invalid" };
            McpError::new(code, message)
        })?;
        file.validate()?;
        Ok(file)
    }

    /// Reads the file. Missing is `None` ("not set up"); unreadable is an error.
    pub fn load(path: &Path) -> Result<Option<McpFile>, McpError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(McpFile::parse(&text)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(McpError::new("unreadable", error.to_string())),
        }
    }

    /// The document as the app would keep it. There is no secret field; this is the model.
    pub fn to_json(&self) -> Result<String, McpError> {
        serde_json::to_string_pretty(self).map_err(|error| McpError::new("invalid", error.to_string()))
    }

    /// Every rule the settings file shares with `gateways.json`, plus a server name that is
    /// safe inside the model's `<server>.<tool>` namespace.
    pub fn validate(&self) -> Result<(), McpError> {
        if self.servers.len() > MAX_SERVERS {
            return Err(McpError::new("too_many", format!("the file names {} servers; the limit is {MAX_SERVERS}", self.servers.len())));
        }
        let mut names = BTreeSet::new();
        for server in &self.servers {
            if !valid_name(&server.name) {
                return Err(McpError::new("bad_name", format!("server '{}' has an invalid name", server.name)));
            }
            if !names.insert(server.name.clone()) {
                return Err(McpError::new("duplicate_name", format!("two servers are named '{}'", server.name)));
            }
            if server.tools.len() > MAX_TOOLS_PER_SERVER {
                return Err(McpError::new(
                    "too_many",
                    format!("server '{}' names {} tools; the limit is {MAX_TOOLS_PER_SERVER}", server.name, server.tools.len()),
                ));
            }
            match &server.transport {
                Transport::Stdio { command, args, env } => {
                    if command.trim().is_empty() {
                        return Err(McpError::new("missing_command", format!("server '{}' has no command", server.name)));
                    }
                    if command != command.trim() {
                        return Err(McpError::new("invalid", format!("server '{}' has surrounding whitespace in its command", server.name)));
                    }
                    if command.contains('\0') || args.iter().any(|argument| argument.contains('\0')) {
                        return Err(McpError::new("invalid", format!("server '{}' has a NUL in its command", server.name)));
                    }
                    for (key, value) in env {
                        if !valid_env_key(key) || value.contains('\0') {
                            return Err(McpError::new("invalid", format!("server '{}' has an invalid environment entry", server.name)));
                        }
                    }
                }
                Transport::Http { url } => validate_url(&server.name, url)?,
            }
            for tool in server.tools.keys() {
                if tool.is_empty() || tool.trim() != tool || tool.chars().count() > 128 || tool.chars().any(char::is_control) {
                    return Err(McpError::new("bad_tool", format!("server '{}' has an invalid tool name", server.name)));
                }
            }
        }
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 60 && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_') && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// A documentation address is a placeholder, never a connection (the gateways rule).
fn documentation_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "example.com" | "example.org" | "example.net" | "localhost")
        || [".example.com", ".example.org", ".example.net", ".test", ".invalid", ".example"].iter().any(|suffix| host.ends_with(suffix))
}

fn loopback(host: Option<Host<&str>>) -> bool {
    match host {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(name)) => name.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

fn validate_url(server: &str, raw: &str) -> Result<(), McpError> {
    let url = Url::parse(raw).map_err(|error| McpError::new("bad_url", format!("server '{server}': {error}")))?;
    // A credential in the URL would be a secret in the file; the app never keeps one there.
    if !url.username().is_empty() || url.password().is_some() {
        return Err(McpError::new("secret", format!("server '{server}' has a credential in its url")));
    }
    // A credential in the query is as much a secret in the file as one in the userinfo.
    for (key, _) in url.query_pairs() {
        let key = key.to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "token" | "access_token" | "refresh_token" | "api_key" | "apikey" | "key" | "secret" | "client_secret" | "password" | "credential"
        ) || key.ends_with("_token")
            || key.ends_with("_secret")
            || key.ends_with("_key")
            || key.ends_with("_password")
        {
            return Err(McpError::new("secret", format!("server '{server}' has a credential in its url query")));
        }
    }
    let Some(host) = url.host_str() else {
        return Err(McpError::new("missing_url", format!("server '{server}' has no host")));
    };
    if documentation_host(host) && !loopback(url.host()) {
        return Err(McpError::new("documentation_address", format!("server '{server}' names a documentation host")));
    }
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback(url.host()) => Ok(()),
        "http" => Err(McpError::new("plain_http", format!("server '{server}' is plain http off loopback"))),
        other => Err(McpError::new("bad_url", format!("server '{server}' uses {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(servers: &str) -> String {
        format!("{{\"servers\":[{servers}]}}")
    }

    #[test]
    fn a_good_file_parses_with_its_tool_permissions() {
        let text = file(
            r#"{"name":"calendar","enabled":true,"transport":{"kind":"stdio","command":"node","args":["server.mjs"],"env":{"LOG_LEVEL":"info"}},"tools":{"list_events":"allow","create_event":"ask","delete_event":"deny"}}"#,
        );
        let parsed = McpFile::parse(&text).unwrap();
        assert_eq!(parsed.servers.len(), 1);
        assert_eq!(parsed.servers[0].name, "calendar");
        assert!(parsed.servers[0].enabled);
        assert_eq!(parsed.servers[0].tools.get("list_events"), Some(&Permission::Allow));
        let round_trip = McpFile::parse(&parsed.to_json().unwrap()).unwrap();
        assert_eq!(round_trip, parsed);
    }

    #[test]
    fn an_unknown_transport_is_invalid() {
        let text = file(r#"{"name":"x","transport":{"kind":"websocket","url":"wss://mcp.acme.dev"}}"#);
        let error = McpFile::parse(&text).unwrap_err();
        assert_eq!(error.code, "unknown_transport");
    }

    #[test]
    fn the_file_and_a_servers_tools_are_bounded() {
        let servers: Vec<String> =
            (0..=MAX_SERVERS).map(|i| format!(r#"{{"name":"s{i}","transport":{{"kind":"stdio","command":"node"}}}}"#)).collect();
        assert_eq!(McpFile::parse(&file(&servers.join(","))).unwrap_err().code, "too_many");

        let tools: Vec<String> = (0..=MAX_TOOLS_PER_SERVER).map(|i| format!(r#""t{i}":"deny""#)).collect();
        let text = file(&format!(r#"{{"name":"s","transport":{{"kind":"stdio","command":"node"}},"tools":{{{}}}}}"#, tools.join(",")));
        assert_eq!(McpFile::parse(&text).unwrap_err().code, "too_many");
    }

    #[test]
    fn an_unknown_tool_permission_is_invalid_not_a_transport_problem() {
        for permission in ["sometimes", "stdio", "http"] {
            let text = file(&format!(r#"{{"name":"x","transport":{{"kind":"stdio","command":"node"}},"tools":{{"echo":"{permission}"}}}}"#));
            assert_eq!(McpFile::parse(&text).unwrap_err().code, "invalid", "{permission}");
        }
    }

    #[test]
    fn a_documentation_address_is_refused() {
        for url in ["https://example.com/mcp", "https://mcp.example.org/mcp", "https://server.test/mcp", "https://acme.invalid/mcp"] {
            let text = file(&format!(r#"{{"name":"x","transport":{{"kind":"http","url":"{url}"}}}}"#));
            assert_eq!(McpFile::parse(&text).unwrap_err().code, "documentation_address", "{url}");
        }
        let real = file(r#"{"name":"x","transport":{"kind":"http","url":"https://mcp.acme.dev/mcp"}}"#);
        assert!(McpFile::parse(&real).is_ok());
    }

    #[test]
    fn a_secret_is_never_written() {
        // A server-level token is an unknown field. The app's own secret is never part of this
        // model; a stdio server's environment is the person's own configuration.
        let with_token = file(r#"{"name":"x","token":"sk-live-123","transport":{"kind":"stdio","command":"node"}}"#);
        assert!(McpFile::parse(&with_token).is_err(), "a token cannot enter the model");
        // A credential in the url is refused too.
        let with_userinfo = file(r#"{"name":"x","transport":{"kind":"http","url":"https://user:pass@mcp.acme.dev/mcp"}}"#);
        assert_eq!(McpFile::parse(&with_userinfo).unwrap_err().code, "secret");
        // And what the model writes carries no secret the app holds.
        let good = McpFile::parse(&file(r#"{"name":"x","transport":{"kind":"stdio","command":"node"}}"#)).unwrap();
        let written = good.to_json().unwrap();
        assert!(!written.contains("sk-live"), "the app's own secret never reaches mcp.json");
        assert!(!written.contains("user:pass"));
    }

    #[test]
    fn a_stdio_server_needs_a_command() {
        let missing = file(r#"{"name":"x","transport":{"kind":"stdio","command":"  "}}"#);
        assert_eq!(McpFile::parse(&missing).unwrap_err().code, "missing_command");
    }

    #[test]
    fn an_http_server_needs_https_or_loopback() {
        let plain = file(r#"{"name":"x","transport":{"kind":"http","url":"http://mcp.acme.dev/mcp"}}"#);
        assert_eq!(McpFile::parse(&plain).unwrap_err().code, "plain_http");
        for url in ["http://127.0.0.1:8765/mcp", "http://[::1]:8765/mcp", "http://localhost:8765/mcp", "http://localhost.:8765/mcp"] {
            let text = file(&format!(r#"{{"name":"x","transport":{{"kind":"http","url":"{url}"}}}}"#));
            assert!(McpFile::parse(&text).is_ok(), "{url}");
        }
    }

    #[test]
    fn two_servers_cannot_share_a_name_or_a_namespace_shape() {
        let duplicate =
            file(r#"{"name":"x","transport":{"kind":"stdio","command":"node"}},{"name":"x","transport":{"kind":"stdio","command":"node"}}"#);
        assert_eq!(McpFile::parse(&duplicate).unwrap_err().code, "duplicate_name");
        let dotted = file(r#"{"name":"a.b","transport":{"kind":"stdio","command":"node"}}"#);
        assert_eq!(McpFile::parse(&dotted).unwrap_err().code, "bad_name", "a dot would split the tool namespace");
    }

    #[test]
    fn spaces_in_names_and_commands_are_refused() {
        for text in [
            r#"{"name":"a b","transport":{"kind":"stdio","command":"node"}}"#,
            r#"{"name":"x","transport":{"kind":"stdio","command":" node"}}"#,
            r#"{"name":"x","transport":{"kind":"stdio","command":"node"},"tools":{" echo":"allow"}}"#,
        ] {
            assert!(McpFile::parse(&file(text)).is_err(), "{text}");
        }
    }

    #[test]
    fn a_url_query_credential_is_refused() {
        let text = file(r#"{"name":"x","transport":{"kind":"http","url":"https://mcp.acme.dev/mcp?api_key=sk-live"}}"#);
        assert_eq!(McpFile::parse(&text).unwrap_err().code, "secret");
        let harmless = file(r#"{"name":"x","transport":{"kind":"http","url":"https://mcp.acme.dev/mcp?page=2"}}"#);
        assert!(McpFile::parse(&harmless).is_ok());
    }

    #[test]
    fn a_missing_file_reads_as_none() {
        let dir = std::env::temp_dir().join(format!("gr-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(McpFile::load(&dir.join("mcp.json")).unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
