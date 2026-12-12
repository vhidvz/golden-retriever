//! The simulated upstream model provider behind the gateway.
//!
//! The gateway forwards a normalized chat request to this in-process provider and relays its
//! stream. The provider decides the answer: the token counts, the content or tool-call frames,
//! the upstream cost and the generation record the reconciliation worker settles from. The
//! injected faults change the answer the way a supplier's or the network's behaviour would.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::state::SimModel;

/// The reservation's estimate errs high: three bytes per token is fewer tokens than the text
/// really holds, so the priced maximum covers the answer.
pub(crate) const ESTIMATE_BYTES_PER_TOKEN: u64 = 3;
/// The provider's own accounting is closer to a real tokenizer.
pub(crate) const ACTUAL_BYTES_PER_TOKEN: u64 = 4;

/// The words the simulated model answers with. Each frame is one completion token.
const ANSWER_TOKENS: [&str; 4] = ["The ", "dog ", "is ", "happy."];

/// One chat request as the provider sees it, after the gateway's guards.
pub(crate) struct UpstreamRequest<'a> {
    pub model: &'a SimModel,
    /// The request body's size, the input to the token estimate and the provider's count.
    pub request_bytes: u64,
    /// `min(request's max_tokens, the model's cap)` (the design's step 5).
    pub completion_cap: u64,
    /// The tool names the request offers, in order.
    pub tool_names: Vec<String>,
    pub wants_tool_call: bool,
}

/// The faults that change one answer's stream. The gateway takes them from the fault store
/// when the request is forwarded, so a refused request consumes none.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChatFaults {
    pub cut_after: Option<u32>,
    pub error_after: Option<u32>,
    pub silence: Option<Duration>,
    pub omit_generation_header: bool,
    pub serve_model: Option<String>,
    pub fragment_tool_calls: Option<u8>,
}

/// One cost component of the provider's answer, following the design's `usage_cost_component`.
/// The provider reports `input` and `output`; a component it does not report is absent, never
/// zero (the design's rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GenerationCostComponent {
    pub component: &'static str,
    pub units: u64,
    /// Integer micro-dollars per million units (the model's per-million-token rate).
    pub unit_price_micro: i64,
    pub amount_micro: i64,
}

/// The provider's record of one answer: the evidence reconciliation settles from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GenerationRecord {
    pub id: String,
    pub requested_model: String,
    pub served_model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub upstream_cost_micro: i64,
    pub components: Vec<GenerationCostComponent>,
    pub finish_reason: String,
    pub cancelled: bool,
    pub at: i64,
    /// The figure `GET generation` reports as the charge, when a scenario made it differ from
    /// the streamed usage frame (SC-28). The settlement keeps the real amount.
    pub reported_cost_micro: Option<i64>,
}

/// One answer, ready to relay: the `data:` payloads before the final usage frame and `[DONE]`,
/// the record, and the stream faults the relay applies while sending.
#[derive(Clone, Debug)]
pub(crate) struct Answer {
    pub generation: GenerationRecord,
    pub frames: Vec<String>,
    pub silence: Option<Duration>,
    pub cut_after: Option<u32>,
    pub error_after: Option<u32>,
}

/// The maximum upstream cost: the conservative prompt estimate plus the completion cap. This
/// is the design's step 6, in integer micro-dollars.
pub(crate) fn estimate_upstream_cost(request_bytes: u64, completion_cap: u64, model: &SimModel) -> i64 {
    token_micro(div_ceil(request_bytes, ESTIMATE_BYTES_PER_TOKEN), model.prompt_rate_micro_per_mtok)
        .saturating_add(token_micro(completion_cap, model.completion_rate_micro_per_mtok))
}

/// The cost split into the components the provider reports. Their sum is the upstream cost.
pub(crate) fn cost_components(prompt_tokens: u64, completion_tokens: u64, model: &SimModel) -> Vec<GenerationCostComponent> {
    vec![
        GenerationCostComponent {
            component: "input",
            units: prompt_tokens,
            unit_price_micro: model.prompt_rate_micro_per_mtok,
            amount_micro: token_micro(prompt_tokens, model.prompt_rate_micro_per_mtok),
        },
        GenerationCostComponent {
            component: "output",
            units: completion_tokens,
            unit_price_micro: model.completion_rate_micro_per_mtok,
            amount_micro: token_micro(completion_tokens, model.completion_rate_micro_per_mtok),
        },
    ]
}

/// The provider's actual cost for the tokens it reports: the sum of its cost components.
fn cost_total(components: &[GenerationCostComponent]) -> i64 {
    components.iter().map(|component| component.amount_micro).sum()
}

/// Builds the answer the gateway relays. The provider bills the whole answer it generated;
/// a client disconnect does not make the generation record disappear (the design does not
/// assume that a cancellation stops billing).
pub(crate) fn answer(request: UpstreamRequest<'_>, faults: &ChatFaults, now: i64) -> Answer {
    let generation_id = format!("gen-{}", Uuid::new_v4().simple());
    let served_model = faults.serve_model.clone().unwrap_or_else(|| request.model.public_id.clone());
    let prompt_tokens = div_ceil(request.request_bytes, ACTUAL_BYTES_PER_TOKEN);
    let mut frames = Vec::new();
    let finish_reason = if request.wants_tool_call && !request.tool_names.is_empty() {
        let names: Vec<&String> = request.tool_names.iter().take(4).collect();
        // The completion cap bounds the emitted frames: a fragmented tool call must never
        // bill more completion tokens than the reservation's priced maximum covers.
        let cap = usize::try_from(request.completion_cap).unwrap_or(usize::MAX);
        let fragments = usize::from(faults.fragment_tool_calls.unwrap_or(1).max(1)).min(cap);
        if fragments == 0 {
            "length".to_owned()
        } else {
            let pieces = split_arguments("{}", fragments);
            for (round, piece) in pieces.iter().enumerate() {
                let mut calls = Vec::new();
                for (index, name) in names.iter().enumerate() {
                    let mut function = serde_json::Map::new();
                    function.insert("arguments".to_owned(), Value::String(piece.clone()));
                    if round == 0 {
                        function.insert("name".to_owned(), Value::String((*name).clone()));
                    }
                    let mut call = serde_json::Map::new();
                    call.insert("index".to_owned(), json!(index));
                    if round == 0 {
                        call.insert("id".to_owned(), json!(format!("call_{generation_id}_{index}")));
                        call.insert("type".to_owned(), json!("function"));
                    }
                    call.insert("function".to_owned(), Value::Object(function));
                    calls.push(Value::Object(call));
                }
                frames.push(chunk(&generation_id, &served_model, json!({"tool_calls": calls}), Value::Null));
            }
            "tool_calls".to_owned()
        }
    } else {
        let cap = usize::try_from(request.completion_cap.min(ANSWER_TOKENS.len() as u64)).unwrap_or(0);
        for token in ANSWER_TOKENS.iter().take(cap) {
            frames.push(chunk(&generation_id, &served_model, json!({"content": token}), Value::Null));
        }
        if request.completion_cap < ANSWER_TOKENS.len() as u64 { "length" } else { "stop" }.to_owned()
    };
    let completion_tokens = frames.len() as u64;

    let components = cost_components(prompt_tokens, completion_tokens, request.model);
    let upstream_cost_micro = cost_total(&components);
    let generation = GenerationRecord {
        id: generation_id,
        requested_model: request.model.public_id.clone(),
        served_model,
        prompt_tokens,
        completion_tokens,
        upstream_cost_micro,
        components,
        finish_reason,
        cancelled: false,
        at: now,
        reported_cost_micro: None,
    };
    Answer { generation, frames, silence: faults.silence, cut_after: faults.cut_after, error_after: faults.error_after }
}

/// One SSE `data:` payload carrying a delta chunk.
fn chunk(id: &str, model: &str, delta: Value, finish_reason: Value) -> String {
    json!({"id": id, "model": model, "choices": [{"delta": delta, "finish_reason": finish_reason}]}).to_string()
}

/// The mid-stream error frame: a 200 stream that ends with an error object, as the contract
/// describes. The message is the sim's own and names no vendor.
pub(crate) fn error_frame(id: &str, model: &str) -> String {
    json!({
        "id": id,
        "model": model,
        "error": {"code": 502, "message": "the simulated upstream failed mid-answer"},
        "choices": [{"delta": {}, "finish_reason": "error"}]
    })
    .to_string()
}

/// The final chunk: the stop reason and the usage, with the person's cost in USD credits
/// (zero on the pass route). The base protocol's decimal unit is converted only here.
pub(crate) fn usage_frame(id: &str, model: &str, finish_reason: &str, prompt_tokens: u64, completion_tokens: u64, charged_micro: i64) -> String {
    json!({
        "id": id,
        "model": model,
        "choices": [{"delta": {}, "finish_reason": finish_reason}],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens.saturating_add(completion_tokens),
            "cost": micro_to_usd(charged_micro),
        }
    })
    .to_string()
}

/// Integer micro-dollars to the base protocol's decimal USD value. Storage and arithmetic
/// stay integer; only the wire crosses into a decimal.
pub(crate) fn micro_to_usd(micro: i64) -> f64 {
    micro as f64 / 1_000_000.0
}

fn token_micro(tokens: u64, rate_micro_per_mtok: i64) -> i64 {
    if tokens == 0 || rate_micro_per_mtok <= 0 {
        return 0;
    }
    let micro = (i128::from(tokens) * i128::from(rate_micro_per_mtok) + 999_999) / 1_000_000;
    i64::try_from(micro).unwrap_or(i64::MAX)
}

fn div_ceil(value: u64, divisor: u64) -> u64 {
    value.div_ceil(divisor)
}

/// Splits the arguments text into exactly `pieces` byte slices. The sim's arguments are ASCII,
/// so every slice is on a character boundary.
fn split_arguments(arguments: &str, pieces: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(pieces);
    let mut start = 0;
    for remaining in (1..=pieces).rev() {
        let take = (arguments.len() - start).div_ceil(remaining);
        out.push(arguments[start..start + take].to_owned());
        start += take;
    }
    out
}
