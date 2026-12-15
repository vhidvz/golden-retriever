//! The small shapes a server's tools take for the rest of the app.
//!
//! A tool is listed with its description and input schema, and a call answers text plus whether
//! the server called it an error. Namespacing belongs here so every caller spells
//! `<server>.<tool>` the same way (T9.3 puts these into the model's registry).

use serde_json::Value;

/// One tool a server lists.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    /// The server's own words for the tool, shown as untrusted data.
    pub description: Option<String>,
    /// The tool's input schema, as the server sent it.
    pub input_schema: Value,
}

/// What a tool call answered.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub text: String,
    /// The server marked the result as an error.
    pub is_error: bool,
}

/// The name the model's registry uses: the server and the tool, separated by a dot.
pub fn namespaced(server: &str, tool: &str) -> String {
    format!("{server}.{tool}")
}
