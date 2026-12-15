//! Request and response shapes of the contract. Every response field is optional or
//! defaulted: the gateway may add fields, and a missing optional one must not fail a parse.

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize, Serializer};

/// One message in the conversation. `tool_calls` appears on an assistant message that asked
/// for tools; `tool_call_id` ties a `tool` result back to its call. Both are omitted when
/// empty or absent, so a plain message keeps the base protocol's shape.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ChatMessage {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    /// Empty on an assistant message that carries tool calls, where the base protocol sends
    /// `null`. A missing or `null` content reads as an empty string.
    #[serde(default, deserialize_with = "content_or_empty")]
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// Inline images attached to a user message, as base64 JPEG/PNG bytes without a data-URL
    /// prefix. Omitted when empty, so a plain message keeps the base protocol's shape. With
    /// images the content becomes an OpenAI-compatible parts array (text + `image_url` data
    /// URLs); the local runtime gets them as its own `images` array instead.
    #[serde(default)]
    pub images: Vec<String>,
}

impl Serialize for ChatMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let has_calls = !self.tool_calls.is_empty();
        let mut fields = 2;
        if has_calls {
            fields += 1;
        }
        if self.tool_call_id.is_some() {
            fields += 1;
        }
        let mut state = serializer.serialize_struct("ChatMessage", fields)?;
        state.serialize_field("role", &self.role)?;
        if !self.images.is_empty() {
            let mut parts: Vec<serde_json::Value> = Vec::with_capacity(self.images.len() + 1);
            if !self.content.is_empty() {
                parts.push(serde_json::json!({ "type": "text", "text": self.content }));
            }
            for image in &self.images {
                parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:image/jpeg;base64,{image}") }
                }));
            }
            state.serialize_field("content", &serde_json::Value::Array(parts))?;
        } else {
            let content = if has_calls && self.content.is_empty() { None } else { Some(&self.content) };
            state.serialize_field("content", &content)?;
        }
        if has_calls {
            state.serialize_field("tool_calls", &self.tool_calls)?;
        }
        if let Some(id) = &self.tool_call_id {
            state.serialize_field("tool_call_id", id)?;
        }
        state.end()
    }
}

fn content_or_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// A tool call the assistant asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    /// Always `"function"` in the base protocol.
    pub r#type: String,
    pub function: FunctionCall,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// The arguments as the base protocol sends them: JSON text, not an object.
    pub arguments: String,
}

/// One tool offered to the model, in the base protocol's shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Always `"function"` in the base protocol.
    pub r#type: String,
    pub function: FunctionDefinition,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionDefinition {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A JSON Schema object.
    pub parameters: serde_json::Value,
}

/// How the model may use the tools it was given: `"none"`, `"auto"`, or one named function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolChoice {
    None,
    Auto,
    Function(String),
}

impl Serialize for ToolChoice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct NamedFunction<'a> {
            name: &'a str,
        }
        #[derive(Serialize)]
        struct FunctionChoice<'a> {
            r#type: &'static str,
            function: NamedFunction<'a>,
        }
        match self {
            ToolChoice::None => serializer.serialize_str("none"),
            ToolChoice::Auto => serializer.serialize_str("auto"),
            ToolChoice::Function(name) => FunctionChoice { r#type: "function", function: NamedFunction { name } }.serialize(serializer),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
}

/// Who may use a model, as the gateway marks it. This is the contract's one extension of the
/// model record (`"access"`); a record without it is metered, which is the safe reading: it
/// never makes a paid model look covered by a pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessClass {
    /// Covered by an active time pass.
    TimePass,
    /// Charged to the credit balance per request.
    #[default]
    Metered,
    /// Any other value a newer gateway sends: shown, never assumed usable.
    #[serde(other)]
    Unknown,
}

/// Per-token prices in USD, as decimal strings (`"0.000000015"`). Kept as text: they are
/// for display, and the gateway's metering is the bill.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pricing {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub completion: Option<String>,
}

impl Pricing {
    /// USD per million prompt tokens, for display. `None` if absent, unparsable or a
    /// negative sentinel (dynamic routers report `-1`).
    pub fn prompt_per_million(&self) -> Option<f64> {
        per_million(self.prompt.as_deref())
    }

    pub fn completion_per_million(&self) -> Option<f64> {
        per_million(self.completion.as_deref())
    }
}

fn per_million(value: Option<&str>) -> Option<f64> {
    let v: f64 = value?.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v * 1_000_000.0)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Architecture {
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub output_modalities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelRecord {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub pricing: Pricing,
    #[serde(default)]
    pub architecture: Architecture,
    #[serde(default)]
    pub supported_parameters: Vec<String>,
    #[serde(default)]
    pub access: AccessClass,
}

#[derive(Deserialize)]
pub(crate) struct ModelList {
    #[serde(default)]
    pub data: Vec<ModelRecord>,
}

/// Token counts and cost of one completion, from the stream's final accounting chunk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    /// In credits, which are US dollars. `None` when the gateway did not report it: unknown,
    /// never zero.
    #[serde(default)]
    pub cost: Option<f64>,
}

/// `GET generation?id=`: the gateway's record of one request, used to settle its cost.
/// `total_cost` is the base protocol's decimal USD value, kept as sent and never used for
/// arithmetic here. Every field but `id` may be absent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Generation {
    pub id: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub total_cost: Option<f64>,
    #[serde(default)]
    pub tokens_prompt: Option<u64>,
    #[serde(default)]
    pub tokens_completion: Option<u64>,
    #[serde(default)]
    pub native_tokens_reasoning: Option<u64>,
    #[serde(default)]
    pub native_tokens_cached: Option<u64>,
    #[serde(default)]
    pub cancelled: Option<bool>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct GenerationEnvelope {
    pub data: Generation,
}

#[derive(Deserialize)]
pub(crate) struct Chunk {
    /// The base protocol identifies the generation in the body too, and this is the fallback
    /// when the `X-Generation-Id` header is missing.
    #[serde(default)]
    pub id: Option<String>,
    /// The model that actually answered; a fallback may differ from the requested model.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub choices: Vec<ChunkChoice>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub error: Option<ErrorObject>,
}

#[derive(Deserialize)]
pub(crate) struct ChunkChoice {
    #[serde(default)]
    pub delta: Option<Delta>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Delta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallFragment>,
}

/// One streamed piece of a tool call. The contract does not document how the base protocol
/// fragments these, so every field is optional and the assembler tolerates any split:
/// repeated fragments with the same `index` belong to one call.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ToolCallFragment {
    /// The call this fragment belongs to. Absent in some streams; the assembler then assigns
    /// the next position.
    #[serde(default)]
    pub index: Option<u32>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub r#type: Option<String>,
    #[serde(default)]
    pub function: Option<ToolCallFunctionFragment>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ToolCallFunctionFragment {
    #[serde(default)]
    pub name: Option<String>,
    /// JSON text in the base protocol; some runtimes send the object itself, which the
    /// assembler re-serialises.
    #[serde(default)]
    pub arguments: Option<serde_json::Value>,
}

/// `{"error": {"code": 402, "message": "…", "metadata": {…}}}` — before a stream, as a
/// plain body; during one, as a chunk with `finish_reason: "error"`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ErrorObject {
    #[serde(default)]
    pub code: Option<serde_json::Value>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(crate) struct ErrorEnvelope {
    pub error: ErrorObject,
}

/// `GET /credits`: what was bought and what was used, both in USD credits.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Credits {
    pub total_credits: f64,
    pub total_usage: f64,
}

#[derive(Deserialize)]
pub(crate) struct CreditsEnvelope {
    pub data: Credits,
}

/// The pass's usage allowance (contract extension, D-016): integer micro-dollars metered by
/// the gateway, reset on its clock. An older gateway omits it, which reads as unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allowance {
    pub limit_micro_usd: i64,
    pub used_micro_usd: i64,
    /// Unix seconds on the server clock when the allowance resets.
    pub resets_at: i64,
}

/// `GET /access/time-pass` (contract extension): the pass, its allowance and the server's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimePass {
    pub active: bool,
    /// Unix seconds; present when a pass exists or recently expired.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// The pass's usage allowance; absent on a gateway that does not meter one.
    #[serde(default)]
    pub allowance: Option<Allowance>,
    /// The server's Unix time when it answered.
    pub server_time: i64,
}

#[derive(Deserialize)]
pub(crate) struct TimePassEnvelope {
    pub data: TimePass,
}

/// The kinds of row `GET /activity` returns (contract extension, FR-PAY-8). Any kind a newer
/// server sends is kept as `Other`: an entry is never dropped because this build does not
/// know its word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    TopUp,
    PassPurchase,
    UsageDay,
    Refund,
    DisputeWithdrawn,
    DisputeReinstated,
    Adjustment,
    #[serde(other)]
    Other,
}

/// One row of the server's activity ledger: a signed change to the person's pass or balance.
/// `route` names the route a usage total belongs to; `cause` is a short, vendor-free
/// reference support can trace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityEntry {
    pub id: String,
    /// Unix seconds on the server clock.
    pub at: i64,
    pub kind: ActivityKind,
    /// Integer micro-dollars, signed as in the server's ledger: charges negative, reversals
    /// positive.
    pub amount_micro_usd: i64,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub cause: Option<String>,
}

/// One page of the activity list. The server sends newest first; the client keeps that order.
/// The core fields are required: a malformed page fails rather than showing invented rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub data: Vec<ActivityEntry>,
    /// The cursor of the older page; absent at the end of the list.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_records_parse_leniently_and_default_to_metered() {
        let json = r#"{"data":[
            {"id":"vendor/a","name":"A","context_length":8192,
             "pricing":{"prompt":"0.000000015","completion":"0.000000045"},
             "architecture":{"input_modalities":["text","image"]},
             "supported_parameters":["tools"],"extra_field":true},
            {"id":"cloud/b","access":"time_pass"},
            {"id":"x/c","access":"something_new","pricing":{"prompt":"-1"}}
        ]}"#;
        let list: ModelList = serde_json::from_str(json).unwrap();
        assert_eq!(list.data[0].access, AccessClass::Metered);
        assert_eq!(list.data[0].context_length, Some(8192));
        assert!((list.data[0].pricing.prompt_per_million().unwrap() - 0.015).abs() < 1e-12);
        assert_eq!(list.data[1].access, AccessClass::TimePass);
        assert_eq!(list.data[2].access, AccessClass::Unknown);
        assert_eq!(list.data[2].pricing.prompt_per_million(), None, "a router sentinel is not a price");
    }

    #[test]
    fn a_message_with_images_serialises_as_ordered_content_parts() {
        let with_image = ChatMessage {
            role: "user".into(),
            content: "What is on screen?".into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            images: vec!["AAAA".into()],
        };
        assert_eq!(
            serde_json::to_value(&with_image).unwrap(),
            serde_json::json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": "What is on screen?"},
                    {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}}
                ]
            })
        );
        let image_only = ChatMessage { content: String::new(), ..with_image };
        assert_eq!(
            serde_json::to_value(&image_only).unwrap()["content"],
            serde_json::json!([{"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}}]),
            "an empty caption sends only the image part"
        );
    }

    #[test]
    fn request_omits_unset_options() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }],
            max_tokens: None,
            temperature: None,
            tools: None,
            tool_choice: None,
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json, serde_json::json!({"model":"m","messages":[{"role":"user","content":"hi"}]}));
    }

    #[test]
    fn tool_messages_serialise_in_the_base_protocol_shape() {
        let assistant = ChatMessage {
            role: "assistant".into(),
            content: String::new(),
            tool_calls: vec![
                ToolCall {
                    id: "call_abc123".into(),
                    r#type: "function".into(),
                    function: FunctionCall { name: "buddy_state".into(), arguments: r#"{"topic":"life"}"#.into() },
                },
                ToolCall {
                    id: "call_def456".into(),
                    r#type: "function".into(),
                    function: FunctionCall { name: "buddy_state".into(), arguments: r#"{"topic":"needs"}"#.into() },
                },
            ],
            tool_call_id: None,

            images: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(&assistant).unwrap(),
            serde_json::json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "call_abc123", "type": "function",
                     "function": {"name": "buddy_state", "arguments": "{\"topic\":\"life\"}"}},
                    {"id": "call_def456", "type": "function",
                     "function": {"name": "buddy_state", "arguments": "{\"topic\":\"needs\"}"}}
                ]
            })
        );

        let tool = ChatMessage {
            role: "tool".into(),
            content: "Rex".into(),
            tool_calls: Vec::new(),
            tool_call_id: Some("call_abc123".into()),
            images: Vec::new(),
        };
        assert_eq!(serde_json::to_value(&tool).unwrap(), serde_json::json!({"role": "tool", "content": "Rex", "tool_call_id": "call_abc123"}));
    }

    #[test]
    fn a_request_with_tools_carries_tools_and_choice() {
        let with_tools = ChatRequest {
            model: "vendor/model".into(),
            messages: vec![ChatMessage { role: "user".into(), content: "hi".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }],
            max_tokens: None,
            temperature: None,
            tools: Some(vec![ToolDefinition {
                r#type: "function".into(),
                function: FunctionDefinition {
                    name: "buddy_state".into(),
                    description: Some("Read his own state".into()),
                    parameters: serde_json::json!({"type": "object", "properties": {}}),
                },
            }]),
            tool_choice: Some(ToolChoice::Auto),
        };
        let json = serde_json::to_value(&with_tools).unwrap();
        assert_eq!(
            json["tools"],
            serde_json::json!([{
                "type": "function",
                "function": {
                    "name": "buddy_state",
                    "description": "Read his own state",
                    "parameters": {"type": "object", "properties": {}}
                }
            }])
        );
        assert_eq!(json["tool_choice"], serde_json::json!("auto"));

        let without_tools = ChatRequest { tools: None, tool_choice: None, ..with_tools };
        let json = serde_json::to_value(&without_tools).unwrap();
        assert!(json.get("tools").is_none(), "no tools key when unset");
        assert!(json.get("tool_choice").is_none(), "no tool_choice key when unset");
    }

    #[test]
    fn tool_choice_serialises_all_three_forms() {
        let cases = [
            (ToolChoice::None, serde_json::json!("none")),
            (ToolChoice::Auto, serde_json::json!("auto")),
            (ToolChoice::Function("buddy_state".into()), serde_json::json!({"type": "function", "function": {"name": "buddy_state"}})),
        ];
        for (choice, expected) in cases {
            assert_eq!(serde_json::to_value(&choice).unwrap(), expected, "{choice:?}");
        }
    }

    #[test]
    fn a_time_pass_allowance_parses_and_is_optional() {
        let json = r#"{"data":{"active":true,"expires_at":1800000000,"server_time":1790000000,
            "allowance":{"limit_micro_usd":2000000,"used_micro_usd":450000,"resets_at":1802592000}}}"#;
        let env: TimePassEnvelope = serde_json::from_str(json).unwrap();
        assert_eq!(env.data.allowance, Some(Allowance { limit_micro_usd: 2_000_000, used_micro_usd: 450_000, resets_at: 1_802_592_000 }));

        let without: TimePassEnvelope = serde_json::from_str(r#"{"data":{"active":false,"server_time":1}}"#).unwrap();
        assert_eq!(without.data.allowance, None, "an allowance the gateway did not send is unknown, never zero");
    }

    #[test]
    fn activity_pages_parse_leniently_and_keep_unknown_kinds() {
        let json = r#"{"data":[
            {"id":"act-1","at":1799000000,"kind":"usage_day","amount_micro_usd":-1500000,
             "route":"metered","cause":"usage_42","a_field_from_a_newer_gateway":true},
            {"id":"act-2","at":1798900000,"kind":"brand_new_kind","amount_micro_usd":250000},
            {"id":"act-3","at":1798800000,"kind":"adjustment","amount_micro_usd":0,"route":null,"cause":null}
        ],"next_cursor":"cur-2"}"#;
        let page: ActivityPage = serde_json::from_str(json).unwrap();
        assert_eq!(page.data.len(), 3);
        assert_eq!(page.data[0].kind, ActivityKind::UsageDay);
        assert_eq!(page.data[0].amount_micro_usd, -1_500_000, "signed micro-dollars, never a float");
        assert_eq!(page.data[0].route.as_deref(), Some("metered"));
        assert_eq!(page.data[0].cause.as_deref(), Some("usage_42"));
        assert_eq!(page.data[1].kind, ActivityKind::Other, "an unknown kind is kept, never dropped");
        assert_eq!(page.data[1].route, None, "a missing optional field parses");
        assert_eq!(page.data[2].amount_micro_usd, 0);
        assert_eq!(page.next_cursor.as_deref(), Some("cur-2"));

        let last: ActivityPage = serde_json::from_str(r#"{"data":[]}"#).unwrap();
        assert_eq!(last.next_cursor, None, "a missing cursor is the end of the list");
    }

    #[test]
    fn generation_records_parse_leniently() {
        let json = r#"{
            "id": "gen-abc123",
            "model": "vendor/model",
            "total_cost": 0.0012,
            "tokens_prompt": 12,
            "tokens_completion": 34,
            "native_tokens_reasoning": 5,
            "native_tokens_cached": 6,
            "cancelled": true,
            "finish_reason": "stop",
            "a_field_from_a_newer_gateway": {"nested": true}
        }"#;
        let generation: Generation = serde_json::from_str(json).unwrap();
        assert_eq!(generation.id, "gen-abc123");
        assert_eq!(generation.model.as_deref(), Some("vendor/model"));
        assert_eq!(generation.total_cost, Some(0.0012));
        assert_eq!(generation.tokens_prompt, Some(12));
        assert_eq!(generation.tokens_completion, Some(34));
        assert_eq!(generation.native_tokens_reasoning, Some(5));
        assert_eq!(generation.native_tokens_cached, Some(6));
        assert_eq!(generation.cancelled, Some(true));
        assert_eq!(generation.finish_reason.as_deref(), Some("stop"));

        let minimal: Generation = serde_json::from_str(r#"{"id": "gen-min", "unknown": 1}"#).unwrap();
        assert_eq!(minimal.id, "gen-min");
        assert_eq!(minimal.model, None);
        assert_eq!(minimal.total_cost, None);
        assert_eq!(minimal.tokens_prompt, None);
        assert_eq!(minimal.tokens_completion, None);
        assert_eq!(minimal.native_tokens_reasoning, None);
        assert_eq!(minimal.native_tokens_cached, None);
        assert_eq!(minimal.cancelled, None);
        assert_eq!(minimal.finish_reason, None);

        assert!(serde_json::from_str::<Generation>(r#"{"model": "vendor/model"}"#).is_err(), "id is required");
    }
}
