//! The tools a model may use, and the checks every call passes before it reaches one.
//!
//! Scope is read-only tools about his own state (D-018, OQ-14). The loop runs only tools in
//! its registry; nothing here can add an action tool on its own. Every failure becomes a short
//! JSON error result for the model, never a crash (SC-44).

use serde_json::{Map, Value};
use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// What the model is offered: a name, a description, and a JSON Schema for the arguments.
/// Only `type`, `properties` and `required` at the top level are read by validation.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub parameters: Value,
}

/// Why a call produced no result. Each variant has one short, model-facing error code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool,
    /// The handler itself found the arguments unusable; the detail is short and text-free.
    InvalidArguments(String),
    Timeout,
    /// The handler ran and failed; the detail is short and text-free.
    Failed(String),
}

/// The one thing a tool must do: answer for one call, asynchronously.
pub trait ToolHandler: Send + Sync {
    fn spec(&self) -> ToolSpec;

    /// Runs before [`ToolHandler::call`], outside the per-call timeout: a handler that needs
    /// the person's consent waits here for their answer, so a slow decision is never cut as
    /// a timed-out tool. The default asks nothing. A refusal stops the call before it reaches
    /// the server; dropping the turn cancels the wait.
    fn approve<'a>(&'a self, _args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn call<'a>(&'a self, args: &'a Map<String, Value>) -> Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>>;
}

/// The tools of one turn. Empty until T1.8 registers `buddy_state`; a turn with an empty
/// registry sends no tools at all.
#[derive(Default)]
pub struct ToolRegistry {
    handlers: Vec<Arc<dyn ToolHandler>>,
}

impl ToolRegistry {
    pub fn new(handlers: Vec<Arc<dyn ToolHandler>>) -> Self {
        ToolRegistry { handlers }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.handlers.iter().map(|handler| handler.spec()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    pub(crate) fn handler(&self, name: &str) -> Option<&Arc<dyn ToolHandler>> {
        self.handlers.iter().find(|handler| handler.spec().name.as_ref() == name)
    }
}

/// The marker appended to a result that was cut.
pub(crate) const CUT_MARKER: &str = "\n[cut]";

/// Parses and checks one call's arguments against the tool's declared schema.
///
/// Only the top level is checked: the arguments must parse as a JSON object; every `required`
/// key must be present; and every declared property that is given must have its declared JSON
/// type. Extra keys are allowed, because some models add them. A schema type this version does
/// not know is not a reason to refuse the call.
pub(crate) fn validate_arguments(spec: &ToolSpec, arguments: &str) -> Result<Map<String, Value>, String> {
    let value: Value = serde_json::from_str(arguments).map_err(|_| "arguments are not valid JSON".to_owned())?;
    let Value::Object(args) = value else {
        return Err("arguments must be a JSON object".to_owned());
    };
    let schema = spec.parameters.as_object();
    if let Some(required) = schema.and_then(|schema| schema.get("required")).and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !args.contains_key(key) {
                return Err(format!("missing required key: {key}"));
            }
        }
    }
    if let Some(properties) = schema.and_then(|schema| schema.get("properties")).and_then(Value::as_object) {
        for (key, declared) in properties {
            let Some(given) = args.get(key) else { continue };
            if let Some(expected) = declared.get("type").and_then(Value::as_str)
                && !has_type(given, expected)
            {
                return Err(format!("property {key} must be of type {expected}"));
            }
        }
    }
    Ok(args)
}

fn has_type(value: &Value, expected: &str) -> bool {
    match expected {
        "string" => value.is_string(),
        // The base protocol's numbers are one JSON number; an integer is a number.
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some() || value.as_f64().is_some_and(|number| number.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// Cuts a result to fit the turn's budget, on a character boundary, and marks it as cut. Multi-
/// byte text (Persian among it) is never split mid-character.
pub(crate) fn cut_result(mut result: String, max_bytes: usize) -> String {
    if result.len() <= max_bytes {
        return result;
    }
    let mut end = max_bytes.saturating_sub(CUT_MARKER.len()).min(result.len());
    while end > 0 && !result.is_char_boundary(end) {
        end -= 1;
    }
    result.truncate(end);
    result.push_str(CUT_MARKER);
    result
}

/// The tool message content for an error result: one code, and for the two codes the contract
/// allows a short detail. No prompt or answer text reaches it. The fields are written in the
/// contract's order (`error`, then `detail`); JSON objects are unordered, but the message
/// reads exactly as the contract writes it.
pub(crate) fn error_result(kind: &str, detail: Option<&str>) -> String {
    let kind = Value::String(kind.to_owned()).to_string();
    match detail.map(short_detail).filter(|detail| !detail.is_empty()) {
        Some(detail) => format!("{{\"error\":{kind},\"detail\":{}}}", Value::String(detail)),
        None => format!("{{\"error\":{kind}}}"),
    }
}

fn short_detail(text: &str) -> String {
    const MAX_CHARS: usize = 200;
    text.chars().take(MAX_CHARS).collect()
}
