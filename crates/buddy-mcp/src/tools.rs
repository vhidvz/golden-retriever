//! The small shapes a server's tools take for the rest of the app.
//!
//! A tool is listed with its description and input schema, and a call answers text plus whether
//! the server called it an error. Both names belong here so every caller spells them the same
//! way: the logical `<server>.<tool>` for the page and the log, and the provider-safe
//! [`wire_name`] the model sees (T9.3 puts these into the model's registry).

use serde_json::Value;

/// One tool a server lists.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    /// The server's own words for the tool, shown as untrusted data.
    pub description: Option<String>,
    /// The tool's input schema, as the server sent it.
    pub input_schema: Value,
    /// Whether a call may change the world and must be confirmed every time. Derived from
    /// the tool's annotations, which are untrusted hints: a tool the server did not mark
    /// read-only or non-destructive counts as destructive, and an annotation can only
    /// tighten consent, never grant it (FR-MCP-3).
    pub destructive: bool,
}

/// What a tool call answered.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub text: String,
    /// The server marked the result as an error.
    pub is_error: bool,
}

/// The longest function name the model providers accept.
pub const WIRE_NAME_MAX: usize = 64;

/// The logical name the page and the call log show: the server and the tool, separated by a
/// dot. It is never sent to the model (see [`wire_name`]).
pub fn namespaced(server: &str, tool: &str) -> String {
    format!("{server}.{tool}")
}

/// The function name the model sees. The providers' grammar is `[A-Za-z0-9_-]{1,64}`, which a
/// dotted logical name does not satisfy, so every character outside the grammar becomes `_`,
/// and a name longer than 64 characters keeps its first 55 and ends with a hash of the whole.
/// Two tools can then never silently share a name; the second is refused when it is offered.
pub fn wire_name(server: &str, tool: &str) -> String {
    let mut name = String::with_capacity(WIRE_NAME_MAX);
    name.push_str("mcp_");
    for character in server.chars().chain(std::iter::once('_')).chain(tool.chars()) {
        name.push(if character.is_ascii_alphanumeric() || character == '_' || character == '-' { character } else { '_' });
    }
    if name.len() > WIRE_NAME_MAX {
        let hash = fnv1a(name.as_bytes());
        name.truncate(WIRE_NAME_MAX - 9);
        name.push('_');
        name.push_str(&format!("{hash:08x}"));
    }
    name
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wire_name_keeps_the_providers_grammar() {
        assert_eq!(wire_name("test", "echo"), "mcp_test_echo");
        assert_eq!(wire_name("cal", "delete.event"), "mcp_cal_delete_event");
        assert_eq!(wire_name("s", "naïve"), "mcp_s_na_ve");
        for (server, tool) in [("s", "a b"), ("s", "a/b"), ("srv", &"x".repeat(200))] {
            let name = wire_name(server, tool);
            assert!(name.len() <= WIRE_NAME_MAX, "{name}");
            assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'), "{name}");
        }
    }

    #[test]
    fn a_long_wire_name_keeps_a_hash_of_the_whole() {
        let base = "x".repeat(120);
        let first = wire_name("srv", &base);
        let second = wire_name("srv", &format!("{base}y"));
        assert_eq!(first.len(), WIRE_NAME_MAX);
        assert_ne!(first, second, "two tools that differ after the cut still differ");
        assert_eq!(first, wire_name("srv", &base), "the same tool keeps one name");
    }
}
