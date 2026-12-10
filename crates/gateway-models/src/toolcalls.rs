//! Assembly of streamed tool calls.
//!
//! The base protocol does not document how a tool call is split across stream chunks (the
//! model contract records this, item 1 of the planned additions). The assembler is therefore
//! tolerant (D-018): fragments are grouped by `index`, a fragment without `index` takes the
//! next position, and `id`, `type` and `name` are taken from the first fragment that carries
//! them. Arguments are JSON text, concatenated when split; an object-form fragment is
//! re-serialised to text. A call that ends without a name is a protocol error.

use crate::error::{ErrorKind, GatewayError};
use crate::wire::{FunctionCall, ToolCall, ToolCallFragment};
use std::collections::BTreeMap;

#[derive(Default)]
struct PartialCall {
    id: Option<String>,
    r#type: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Collects [`ToolCallFragment`]s until the stream's terminal frame, then yields complete
/// calls in `index` order.
#[derive(Default)]
pub(crate) struct ToolCallAssembler {
    calls: BTreeMap<u32, PartialCall>,
    next_position: u32,
}

impl ToolCallAssembler {
    /// Folds one chunk's fragments into the calls seen so far.
    pub(crate) fn feed(&mut self, fragments: &[ToolCallFragment]) -> Result<(), GatewayError> {
        for fragment in fragments {
            let index = match fragment.index {
                Some(index) => {
                    self.next_position = self.next_position.max(index.saturating_add(1));
                    index
                }
                None => {
                    let index = self.next_position;
                    self.next_position = self.next_position.saturating_add(1);
                    index
                }
            };
            let call = self.calls.entry(index).or_default();
            first_text(&mut call.id, fragment.id.as_deref());
            first_text(&mut call.r#type, fragment.r#type.as_deref());
            let function = fragment.function.as_ref();
            first_text(&mut call.name, function.and_then(|f| f.name.as_deref()));
            if let Some(arguments) = function.and_then(|f| f.arguments.as_ref()) {
                match arguments {
                    serde_json::Value::String(text) => call.arguments.push_str(text),
                    serde_json::Value::Null => {}
                    // An object-form argument is the whole arguments; keep it as JSON text.
                    other => {
                        call.arguments = serde_json::to_string(other)
                            .map_err(|e| GatewayError::new(ErrorKind::Protocol, format!("a tool call's arguments could not be serialised: {e}")))?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Ends the stream: every call must be complete, so every call must have a name.
    pub(crate) fn finish(&mut self) -> Result<Vec<ToolCall>, GatewayError> {
        std::mem::take(&mut self.calls)
            .into_values()
            .map(|call| {
                let name = call
                    .name
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| GatewayError::new(ErrorKind::Protocol, "a streamed tool call ended without a name"))?;
                Ok(ToolCall {
                    id: call.id.unwrap_or_default(),
                    // The base protocol's only call type is `function`; a stream that omits it
                    // still describes one.
                    r#type: call.r#type.filter(|t| !t.is_empty()).unwrap_or_else(|| "function".to_owned()),
                    function: FunctionCall { name, arguments: call.arguments },
                })
            })
            .collect()
    }
}

fn first_text(slot: &mut Option<String>, candidate: Option<&str>) {
    if slot.as_deref().is_some_and(|value| !value.is_empty()) {
        return;
    }
    if let Some(value) = candidate.map(str::trim).filter(|value| !value.is_empty()) {
        *slot = Some(value.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fragments(value: serde_json::Value) -> Vec<ToolCallFragment> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn object_arguments_are_re_serialised_to_text() {
        let mut assembler = ToolCallAssembler::default();
        assembler
            .feed(&fragments(json!([
                {"index": 0, "id": "call_1", "type": "function",
                 "function": {"name": "buddy_state", "arguments": {"q": "x"}}}
            ])))
            .unwrap();
        let calls = assembler.finish().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.arguments, r#"{"q":"x"}"#);
    }

    #[test]
    fn a_stream_with_a_nameless_call_is_a_protocol_error() {
        let mut assembler = ToolCallAssembler::default();
        assembler.feed(&fragments(json!([{"index": 0, "id": "call_1", "function": {"arguments": "{}"}}]))).unwrap();
        let err = assembler.finish().unwrap_err();
        assert_eq!(err.kind, crate::error::ErrorKind::Protocol);
    }
}
