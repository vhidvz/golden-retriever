//! The local model runtime (Ollama's native API) on this computer: free, private, optional.
//!
//! Buddy uses a runtime the person already runs (default `http://127.0.0.1:11434`); it does
//! not install or manage one yet. A runtime that is signed in to its vendor's account also
//! lists that vendor's *cloud* models. Those run elsewhere and are billed to that account,
//! so they are marked [`LocalModel::remote`] and never offered as local models.

use crate::access::Route;
use crate::events::ModelEvent;
use crate::ndjson::Decoder;
use crate::turn::{RoundDriver, RoundError, RoundOutcome, RoundRequest};
use futures_util::StreamExt;
use gateway_models::{ChatMessage, FunctionCall, ToolCall, ToolChoice};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use thiserror::Error;
use url::Url;

pub const DEFAULT_URL: &str = "http://127.0.0.1:11434";

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum LocalError {
    #[error("the local runtime is not running: {0}")]
    NotRunning(String),
    #[error("the model {0:?} is not installed in the local runtime")]
    ModelMissing(String),
    #[error("the local runtime stopped answering")]
    Timeout,
    #[error("the answer stopped before it finished: {0}")]
    Interrupted(String),
    #[error("the local runtime reported an error: {0}")]
    Runtime(String),
    #[error("unexpected answer from the local runtime: {0}")]
    Protocol(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LocalModel {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub family: Option<String>,
    pub parameter_size: Option<String>,
    pub quantization: Option<String>,
    /// Listed by the runtime but executed by its vendor's cloud under the person's own
    /// account: neither local nor free, so not offered on the local route.
    pub remote: bool,
}

#[derive(Deserialize)]
struct Tags {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    name: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    remote_host: Option<String>,
    #[serde(default)]
    remote_model: Option<String>,
    #[serde(default)]
    details: Option<TagDetails>,
}

#[derive(Deserialize, Default)]
struct TagDetails {
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    parameter_size: Option<String>,
    #[serde(default)]
    quantization_level: Option<String>,
}

#[derive(Deserialize)]
struct StreamLine {
    #[serde(default)]
    message: Option<LineMessage>,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    done_reason: Option<String>,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct LineMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<LocalToolCall>,
}

/// A tool call as the runtime streams it: no id, and the arguments as an object.
#[derive(Deserialize)]
struct LocalToolCall {
    #[serde(default)]
    function: Option<LocalFunction>,
}

#[derive(Deserialize)]
struct LocalFunction {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: Option<Value>,
}

/// A complete call from one stream line, with its arguments as JSON text for the shared shape.
struct RawToolCall {
    name: String,
    arguments: String,
}

impl TryFrom<LocalToolCall> for RawToolCall {
    type Error = LocalError;

    fn try_from(call: LocalToolCall) -> Result<Self, LocalError> {
        let function = call.function.ok_or_else(|| LocalError::Protocol("a streamed tool call had no function".into()))?;
        if function.name.is_empty() {
            return Err(LocalError::Protocol("a streamed tool call had no name".into()));
        }
        let arguments = match function.arguments {
            None | Some(Value::Null) => "{}".to_owned(),
            // The documented shape is an object; a runtime that sends JSON text is kept as is.
            Some(Value::String(text)) => text,
            Some(value) => value.to_string(),
        };
        Ok(RawToolCall { name: function.name, arguments })
    }
}

/// One streamed request, assembled: text, complete calls from any line, and its accounting.
#[derive(Default)]
struct LocalRound {
    text: String,
    tool_calls: Vec<RawToolCall>,
    finish_reason: String,
    prompt_tokens: u64,
    completion_tokens: u64,
}

#[derive(Clone)]
pub struct LocalRuntime {
    base: Url,
    http: reqwest::Client,
    /// Explicit context size: the runtime would otherwise size it from free memory, which
    /// can be far larger than Buddy's short requests need (previous project, D6).
    pub num_ctx: u32,
    pub keep_alive: String,
    /// First token can wait for a cold model load; measured at 8 s on the old machine.
    pub idle_timeout: Duration,
}

impl LocalRuntime {
    pub fn new(base_url: &str) -> Result<Self, LocalError> {
        let base = Url::parse(base_url.trim()).map_err(|e| LocalError::Protocol(format!("bad runtime URL: {e}")))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(LocalError::Protocol("the runtime URL must be http or https".into()));
        }
        // A system proxy cannot reach this computer's or this network's ports, and the local
        // runtime's own documentation warns against routing it through one.
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .user_agent(concat!("golden-retriever/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| LocalError::Protocol(e.to_string()))?;
        Ok(LocalRuntime { base, http, num_ctx: 8192, keep_alive: "5m".into(), idle_timeout: Duration::from_secs(120) })
    }

    pub fn base_url(&self) -> &str {
        self.base.as_str()
    }

    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!("{}/{}", url.path().trim_end_matches('/'), path));
        url
    }

    /// `GET /api/version`: the cheapest "is it running" probe.
    pub async fn version(&self) -> Result<String, LocalError> {
        #[derive(Deserialize)]
        struct V {
            version: String,
        }
        let resp = self.http.get(self.url("api/version")).timeout(Duration::from_secs(5)).send().await.map_err(transport)?;
        let v: V = checked(resp).await?.json().await.map_err(|e| LocalError::Protocol(e.to_string()))?;
        Ok(v.version)
    }

    /// `GET /api/tags`: installed models, cloud entries marked as remote.
    pub async fn models(&self) -> Result<Vec<LocalModel>, LocalError> {
        let resp = self.http.get(self.url("api/tags")).timeout(Duration::from_secs(10)).send().await.map_err(transport)?;
        let tags: Tags = checked(resp).await?.json().await.map_err(|e| LocalError::Protocol(e.to_string()))?;
        Ok(tags
            .models
            .into_iter()
            .map(|m| {
                let details = m.details.unwrap_or_default();
                let remote = m.remote_host.is_some() || m.remote_model.is_some() || m.name.ends_with("-cloud") || m.name.ends_with(":cloud");
                LocalModel {
                    name: m.name,
                    size_bytes: m.size,
                    family: details.family,
                    parameter_size: details.parameter_size,
                    quantization: details.quantization_level,
                    remote,
                }
            })
            .collect())
    }

    /// `POST /api/pull`: downloads a model into this runtime's store. The model name is data,
    /// never a shell word, and the request is bounded by a long timeout for a multi-GB pull.
    pub async fn pull_model(&self, name: &str) -> Result<(), LocalError> {
        let name = valid_model_name(name)?;
        let body = json!({ "model": name, "stream": false });
        let resp = self.http.post(self.url("api/pull")).json(&body).timeout(Duration::from_secs(3600)).send().await.map_err(transport)?;
        let _ = checked(resp).await?;
        Ok(())
    }

    /// `DELETE /api/delete`: removes one model from this runtime's store. A 404 is a missing
    /// model, as with chat.
    pub async fn delete_model(&self, name: &str) -> Result<(), LocalError> {
        let name = valid_model_name(name)?;
        let body = json!({ "model": name });
        let resp = self.http.delete(self.url("api/delete")).json(&body).timeout(Duration::from_secs(30)).send().await.map_err(transport)?;
        if resp.status().as_u16() == 404 {
            return Err(LocalError::ModelMissing(name.to_owned()));
        }
        let _ = checked(resp).await?;
        Ok(())
    }

    /// `POST /api/chat` with streaming. Emits `Started`, `Delta`s, `Usage` (tokens, no cost)
    /// and `Finished`; returns an error instead of `Finished` when the stream fails, after
    /// any deltas already emitted.
    ///
    /// A wrapper over the runtime's lower-level send and stream steps, the same ones the
    /// [`LocalDriver`] uses, so both paths share one parser.
    pub async fn chat_stream(&self, model: &str, messages: &[ChatMessage], mut on_event: impl FnMut(ModelEvent) + Send) -> Result<(), LocalError> {
        let body = self.chat_body(model, to_local_messages(messages), None);
        let resp = self.send_chat(model, &body).await?;
        on_event(ModelEvent::Started { route: Route::Local, model: model.to_owned() });
        let round = self.read_stream(resp, false, |text| on_event(ModelEvent::Delta { text: text.to_owned() })).await?;
        on_event(ModelEvent::Usage {
            prompt_tokens: round.prompt_tokens,
            completion_tokens: round.completion_tokens,
            cost_micro_usd: None,
            // One request: this path is always the turn's first round. `LocalDriver` reports
            // the real round.
            round: 0,
        });
        on_event(ModelEvent::Finished { reason: round.finish_reason });
        Ok(())
    }

    /// The request body of one streamed chat, in the runtime's shape.
    fn chat_body(&self, model: &str, messages: Vec<Value>, tools: Option<Vec<Value>>) -> Value {
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "options": { "num_ctx": self.num_ctx },
            "keep_alive": self.keep_alive,
        });
        if let Some(tools) = tools {
            body["tools"] = Value::Array(tools);
        }
        body
    }

    /// Sends one chat request and checks its status. A 404 is a missing model.
    async fn send_chat(&self, model: &str, body: &Value) -> Result<reqwest::Response, LocalError> {
        let resp = self.http.post(self.url("api/chat")).json(body).send().await.map_err(transport)?;
        if resp.status().as_u16() == 404 {
            return Err(LocalError::ModelMissing(model.to_owned()));
        }
        checked(resp).await
    }

    /// Reads one newline-delimited stream to its final line. Every line's text is given to
    /// `on_delta`; complete tool calls are collected from every line, not only the last
    /// (the runtime's documented streaming shape).
    ///
    /// `strict_tool_calls` makes a malformed call a protocol error, which is the driver's
    /// rule. The legacy `chat_stream` path passes `false`: it never read tool calls before
    /// T1.7, and a runtime may emit a structured call even when none were offered, so such a
    /// line must not fail a plain local chat.
    async fn read_stream(
        &self,
        resp: reqwest::Response,
        strict_tool_calls: bool,
        mut on_delta: impl FnMut(&str) + Send,
    ) -> Result<LocalRound, LocalError> {
        let mut decoder = Decoder::default();
        let mut stream = resp.bytes_stream();
        let mut round = LocalRound::default();
        loop {
            let next = tokio::time::timeout(self.idle_timeout, stream.next()).await.map_err(|_| LocalError::Timeout)?;
            let ended = next.is_none();
            let lines = match next {
                Some(Ok(bytes)) => decoder.feed(&bytes).map_err(|e| LocalError::Protocol(e.to_string()))?,
                Some(Err(e)) => return Err(LocalError::Interrupted(e.to_string())),
                None => match decoder.finish().map_err(|e| LocalError::Protocol(e.to_string()))? {
                    Some(last) => vec![last],
                    None => Vec::new(),
                },
            };
            for line in lines {
                let parsed: StreamLine = serde_json::from_str(&line).map_err(|e| LocalError::Protocol(format!("bad line: {e}")))?;
                if let Some(error) = parsed.error {
                    return Err(LocalError::Runtime(error));
                }
                if let Some(message) = parsed.message {
                    if !message.content.is_empty() {
                        on_delta(&message.content);
                        round.text.push_str(&message.content);
                    }
                    for call in message.tool_calls {
                        match RawToolCall::try_from(call) {
                            Ok(call) => round.tool_calls.push(call),
                            // The legacy path ignores a malformed entry, as it ignored every
                            // tool call before T1.7; the driver reports the protocol error.
                            Err(_) if !strict_tool_calls => {}
                            Err(error) => return Err(error),
                        }
                    }
                }
                if parsed.done {
                    round.finish_reason = parsed.done_reason.unwrap_or_else(|| "stop".into());
                    round.prompt_tokens = parsed.prompt_eval_count.unwrap_or(0);
                    round.completion_tokens = parsed.eval_count.unwrap_or(0);
                    return Ok(round);
                }
            }
            if ended {
                return Err(LocalError::Interrupted("the stream ended without its final line".into()));
            }
        }
    }
}

/// The model-details response's one field this client reads. A missing or null `capabilities`
/// means no capability is known, which is read as "no tools".
#[derive(Deserialize)]
struct ModelDetails {
    #[serde(default)]
    capabilities: Option<Vec<String>>,
}

impl LocalRuntime {
    /// `POST /api/show`: the model's capabilities. Unknown → empty (no tools).
    pub async fn capabilities(&self, model: &str) -> Result<Vec<String>, LocalError> {
        let body = json!({ "model": model });
        let resp = self.http.post(self.url("api/show")).json(&body).timeout(Duration::from_secs(5)).send().await.map_err(transport)?;
        let details: ModelDetails = checked(resp).await?.json().await.map_err(|e| LocalError::Protocol(e.to_string()))?;
        Ok(details.capabilities.unwrap_or_default())
    }

    /// `POST /v1/audio/transcriptions`: transcribes a WAV recording with a local audio model.
    /// The audio stays on this machine; only the transcript comes back. A 404 means the model
    /// is not installed, as with chat.
    pub async fn transcribe(&self, model: &str, wav: Vec<u8>) -> Result<String, LocalError> {
        let part =
            reqwest::multipart::Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav").map_err(|e| LocalError::Protocol(e.to_string()))?;
        let form = reqwest::multipart::Form::new().text("model", model.to_owned()).part("file", part).text("response_format", "text");
        let resp = self.http.post(self.url("v1/audio/transcriptions")).multipart(form).timeout(self.idle_timeout).send().await.map_err(transport)?;
        if resp.status().as_u16() == 404 {
            return Err(LocalError::ModelMissing(model.to_owned()));
        }
        let text = checked(resp).await?.text().await.map_err(transport)?;
        Ok(text.trim().to_owned())
    }
}

/// Converts the shared conversation shape into the local runtime's shape. An assistant message
/// keeps its text and turns each tool call into `{function: {name, arguments}}` with the
/// arguments as an object. A tool result becomes `{role: "tool", tool_name, content}`, its name
/// found by `tool_call_id` in the earlier assistant messages.
pub fn to_local_messages(messages: &[ChatMessage]) -> Vec<Value> {
    let mut names: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut local = Vec::with_capacity(messages.len());
    for message in messages {
        if message.role == "assistant" {
            for call in &message.tool_calls {
                names.insert(call.id.as_str(), call.function.name.as_str());
            }
            let mut value = json!({ "role": "assistant", "content": message.content });
            if !message.tool_calls.is_empty() {
                let calls: Vec<Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "function": {
                                "name": call.function.name,
                                "arguments": arguments_object(&call.function.arguments),
                            }
                        })
                    })
                    .collect();
                value["tool_calls"] = Value::Array(calls);
            }
            local.push(value);
        } else if message.role == "tool" {
            let tool_name = message.tool_call_id.as_deref().and_then(|id| names.get(id).copied()).unwrap_or_default();
            local.push(json!({ "role": "tool", "tool_name": tool_name, "content": message.content }));
        } else {
            let mut value = json!({ "role": message.role, "content": message.content });
            if !message.images.is_empty() {
                value["images"] = Value::Array(message.images.iter().cloned().map(Value::String).collect());
            }
            local.push(value);
        }
    }
    local
}

/// The shared shape's arguments are JSON text. The local shape wants an object; text that is
/// not a valid object becomes an empty one, and the tool path's validation reports the bad
/// arguments from the call itself.
fn arguments_object(arguments: &str) -> Value {
    match serde_json::from_str::<Value>(arguments) {
        Ok(value @ Value::Object(_)) => value,
        _ => Value::Object(Map::new()),
    }
}

/// The local runtime's [`RoundDriver`]: one streamed chat round, with the turn's tools.
///
/// Build one with [`LocalDriver::new`]; its id counter and cached capability answer live for
/// the driver's lifetime, which is one turn.
pub struct LocalDriver<'r> {
    pub runtime: &'r LocalRuntime,
    pub model: String,
    /// Tool calls synthesized in this turn: `local-1`, `local-2`, ...
    next_call: u32,
    /// The model's capabilities, fetched once per driver; `None` until tools are first offered.
    capabilities: Option<Vec<String>>,
    /// Whether the current or last round's request was answered (the runtime accepted it).
    accepted: bool,
}

impl<'r> LocalDriver<'r> {
    pub fn new(runtime: &'r LocalRuntime, model: String) -> Self {
        LocalDriver { runtime, model, next_call: 0, capabilities: None, accepted: false }
    }

    /// Whether the model may use tools. The answer is fetched once per driver; a failed or
    /// incomplete model-details call means no tools, so the chat still answers.
    async fn tools_allowed(&mut self) -> bool {
        if self.capabilities.is_none() {
            let runtime = self.runtime;
            self.capabilities = Some(runtime.capabilities(&self.model).await.unwrap_or_default());
        }
        self.capabilities.as_ref().is_some_and(|capabilities| capabilities.iter().any(|capability| capability == "tools"))
    }
}

impl RoundDriver for LocalDriver<'_> {
    fn round<'a>(
        &'a mut self,
        req: RoundRequest<'a>,
        round: u32,
        on_event: &'a (dyn Fn(ModelEvent) + Send + Sync),
    ) -> Pin<Box<dyn Future<Output = Result<RoundOutcome, RoundError>> + Send + 'a>> {
        Box::pin(async move {
            // Every round starts unaccepted; only an answer from the runtime sets it.
            self.accepted = false;
            // The native protocol has no `tool_choice`: `None` is expressed by sending no
            // tools at all. Tools are offered only to a model whose capabilities name them.
            let wants_tools = !req.tools.is_empty() && !matches!(req.choice, ToolChoice::None);
            let tools = if wants_tools && self.tools_allowed().await {
                Some(
                    req.tools
                        .iter()
                        .map(|tool| {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": tool.name,
                                    "description": tool.description,
                                    "parameters": tool.parameters,
                                }
                            })
                        })
                        .collect(),
                )
            } else {
                None
            };
            // Only trust tool calls back when tools actually went out. A runtime can emit a
            // structured call unprompted; before T1.7 a plain local chat ignored such a line,
            // and a malformed one must not fail an answer that offered no tools.
            let offered = tools.is_some();
            let body = self.runtime.chat_body(&self.model, to_local_messages(req.messages), tools);
            let resp = self.runtime.send_chat(&self.model, &body).await?;
            self.accepted = true;
            let mut round_result = self
                .runtime
                .read_stream(resp, offered, |text| on_event(ModelEvent::Delta { text: text.to_owned() }))
                .await
                .map_err(RoundError::Local)?;
            if !offered {
                round_result.tool_calls.clear();
            }

            let mut tool_calls = Vec::with_capacity(round_result.tool_calls.len());
            for call in round_result.tool_calls.drain(..) {
                self.next_call += 1;
                tool_calls.push(ToolCall {
                    id: format!("local-{}", self.next_call),
                    r#type: "function".to_owned(),
                    function: FunctionCall { name: call.name, arguments: call.arguments },
                });
            }
            on_event(ModelEvent::Usage {
                prompt_tokens: round_result.prompt_tokens,
                completion_tokens: round_result.completion_tokens,
                cost_micro_usd: None,
                round,
            });
            Ok(RoundOutcome {
                text: round_result.text,
                tool_calls,
                finish_reason: Some(round_result.finish_reason),
                // A local answer has no gateway generation to settle; the model is the one
                // this round asked.
                generation_id: None,
                served_model: Some(self.model.clone()),
            })
        })
    }

    /// A local answer has no generation id; the served model is always the one asked.
    fn last_identification(&self) -> (Option<String>, Option<String>) {
        (None, Some(self.model.clone()))
    }

    /// The runtime answered the last round (it accepted the request), even if the stream was
    /// later cut; a refused or unreachable runtime leaves it false.
    fn last_accepted(&self) -> bool {
        self.accepted
    }
}

fn transport(e: reqwest::Error) -> LocalError {
    if e.is_connect() {
        LocalError::NotRunning(e.to_string())
    } else if e.is_timeout() {
        LocalError::Timeout
    } else {
        LocalError::Interrupted(e.to_string())
    }
}

/// A model name for a pull or delete: trimmed, non-empty, bounded and free of control bytes.
/// It is sent as JSON, never as a shell argument, but a blank or absurd value is refused
/// before it reaches the runtime.
fn valid_model_name(name: &str) -> Result<&str, LocalError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 200 || name.chars().any(|c| c.is_control()) {
        return Err(LocalError::Protocol("invalid model name".into()));
    }
    Ok(name)
}

async fn checked(resp: reqwest::Response) -> Result<reqwest::Response, LocalError> {
    if resp.status().is_success() {
        return Ok(resp);
    }
    let status = resp.status().as_u16();
    #[derive(Deserialize)]
    struct E {
        error: String,
    }
    let text = resp.text().await.unwrap_or_default();
    let message = serde_json::from_str::<E>(&text).map(|e| e.error).unwrap_or(text);
    Err(LocalError::Runtime(format!("HTTP {status}: {}", message.chars().take(300).collect::<String>())))
}
