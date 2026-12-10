//! HTTP exchanges with the model gateway.
//!
//! Nothing here retries on its own. A chat request costs money and is not idempotent, so a
//! retry is the caller's decision, made with [`GatewayError::is_transient`]. Dropping the
//! future of [`ModelGateway::chat_stream`] closes the connection, which is how a person's
//! "stop" reaches the gateway (and, for upstreams that support it, stops billing).

use crate::config::ModelGatewayConfig;
use crate::error::{ErrorKind, GatewayError};
use crate::sse::{Decoder, Frame};
use crate::toolcalls::ToolCallAssembler;
use crate::wire::{
    ActivityPage, ChatRequest, Chunk, Credits, CreditsEnvelope, ErrorEnvelope, ErrorObject, Generation, GenerationEnvelope, ModelList, ModelRecord,
    TimePass, TimePassEnvelope, ToolCall, Usage,
};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use serde::Serialize;
use std::time::Duration;
use url::Url;

/// What a stream reports while it runs.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    /// The gateway accepted the request; its generation id, if it sent one, identifies the
    /// request for later reconciliation of cost.
    Started {
        generation_id: Option<String>,
    },
    /// The first chunk that carried an `id` or a `model`. `generation_id` is the effective id:
    /// the `X-Generation-Id` header if there was one, otherwise the first chunk's `id`.
    Identified {
        generation_id: Option<String>,
        model: Option<String>,
    },
    Delta {
        text: String,
    },
    /// The accounting frame: tokens and cost.
    Usage {
        usage: Usage,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Other(String),
}

impl FinishReason {
    fn parse(text: &str) -> FinishReason {
        match text {
            "stop" => FinishReason::Stop,
            "length" => FinishReason::Length,
            "tool_calls" => FinishReason::ToolCalls,
            "content_filter" => FinishReason::ContentFilter,
            other => FinishReason::Other(other.to_owned()),
        }
    }
}

/// How a stream that reached its end finished.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamOutcome {
    pub generation_id: Option<String>,
    /// The model that actually answered: the last non-empty chunk `model`, which a fallback
    /// may have changed from the requested model.
    pub served_model: Option<String>,
    pub finish_reason: Option<FinishReason>,
    /// `None` if the accounting frame never arrived: the cost is unknown, not zero.
    pub usage: Option<Usage>,
    /// Complete tool calls in `index` order; empty when the answer had none.
    pub tool_calls: Vec<ToolCall>,
}

pub struct ModelGateway {
    cfg: ModelGatewayConfig,
    http: reqwest::Client,
}

impl ModelGateway {
    pub fn new(cfg: ModelGatewayConfig) -> Result<Self, GatewayError> {
        let mut builder =
            reqwest::Client::builder().connect_timeout(cfg.connect_timeout).user_agent(concat!("golden-retriever/", env!("CARGO_PKG_VERSION")));
        if cfg.is_loopback() {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|e| GatewayError::new(ErrorKind::Protocol, format!("building the HTTP client: {e}")))?;
        Ok(ModelGateway { cfg, http })
    }

    pub fn config(&self) -> &ModelGatewayConfig {
        &self.cfg
    }

    fn request(&self, method: reqwest::Method, path: &str, needs_auth: bool) -> Result<reqwest::RequestBuilder, GatewayError> {
        self.request_url(method, self.cfg.endpoint(path), needs_auth)
    }

    fn request_url(&self, method: reqwest::Method, url: Url, needs_auth: bool) -> Result<reqwest::RequestBuilder, GatewayError> {
        let mut req = self.http.request(method, url);
        match (&self.cfg.token, needs_auth) {
            (Some(token), _) => req = req.header(AUTHORIZATION, format!("Bearer {token}")),
            (None, true) => return Err(GatewayError::new(ErrorKind::NotSignedIn, "no credential configured")),
            (None, false) => {}
        }
        if let Some(title) = &self.cfg.app_title {
            req = req.header("X-Title", title);
        }
        if let Some(url) = &self.cfg.app_url {
            req = req.header("HTTP-Referer", url);
        }
        Ok(req)
    }

    /// `GET /models`. Anonymous listing is part of the contract, so this also serves as the
    /// reachability probe.
    pub async fn list_models(&self) -> Result<Vec<ModelRecord>, GatewayError> {
        let resp = self.send(self.request(reqwest::Method::GET, "models", false)?.timeout(self.cfg.request_timeout)).await?;
        let list: ModelList = json_body(resp).await?;
        Ok(list.data)
    }

    /// `GET /credits`: purchased and used credit for this person.
    pub async fn credits(&self) -> Result<Credits, GatewayError> {
        let resp = self.send(self.request(reqwest::Method::GET, "credits", true)?.timeout(self.cfg.request_timeout)).await?;
        let env: CreditsEnvelope = json_body(resp).await?;
        Ok(env.data)
    }

    /// `GET /access/time-pass` (extension): the pass and the server clock.
    pub async fn time_pass(&self) -> Result<TimePass, GatewayError> {
        let resp = self.send(self.request(reqwest::Method::GET, "access/time-pass", true)?.timeout(self.cfg.request_timeout)).await?;
        let env: TimePassEnvelope = json_body(resp).await?;
        Ok(env.data)
    }

    /// `GET /activity` (extension): the person's ledger, newest first, paged by an opaque
    /// cursor. `limit` is clamped to the contract's 1..=100 so a caller's mistake is not sent
    /// as a bad request. An empty cursor is no cursor, and an empty `next_cursor` is the end
    /// of the list.
    pub async fn activity(&self, cursor: Option<&str>, limit: u8) -> Result<ActivityPage, GatewayError> {
        let mut url = self.cfg.endpoint("activity");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.clamp(1, 100).to_string());
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let req = self.request_url(reqwest::Method::GET, url, true)?.timeout(self.cfg.request_timeout);
        let resp = self.send(req).await?;
        let mut page: ActivityPage = json_body(resp).await?;
        if page.next_cursor.as_deref() == Some("") {
            page.next_cursor = None;
        }
        Ok(page)
    }

    /// `GET generation?id=`: the gateway's record of one request, used to settle its cost.
    /// `404` is `Ok(None)`: not available, perhaps not yet. The id is opaque and URL-encoded.
    /// A body cut off mid-response is an error, never `None`.
    pub async fn generation(&self, id: &str) -> Result<Option<Generation>, GatewayError> {
        let mut url = self.cfg.endpoint("generation");
        url.query_pairs_mut().append_pair("id", id);
        let req = self.request_url(reqwest::Method::GET, url, true)?.timeout(self.cfg.request_timeout);
        let resp = match self.send(req).await {
            Ok(resp) => resp,
            Err(err) if err.status == Some(404) => return Ok(None),
            Err(err) => return Err(err),
        };
        let envelope: GenerationEnvelope = json_body(resp).await?;
        Ok(Some(envelope.data))
    }

    /// `POST /chat/completions` with `stream: true`. Calls `on_event` for every event in
    /// order and returns how the stream ended. A mid-stream error frame, an idle gap longer
    /// than the configured limit, or a stream that ends without `[DONE]` is an error; events
    /// already delivered stay delivered, so the caller can keep the partial answer.
    pub async fn chat_stream(&self, request: &ChatRequest, mut on_event: impl FnMut(ChatEvent)) -> Result<StreamOutcome, GatewayError> {
        #[derive(Serialize)]
        struct Body<'a> {
            #[serde(flatten)]
            request: &'a ChatRequest,
            stream: bool,
        }
        let req = self
            .request(reqwest::Method::POST, "chat/completions", true)?
            .header(ACCEPT, "text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .json(&Body { request, stream: true });
        let resp = self.send(req).await?;
        let generation_id = resp.headers().get("x-generation-id").and_then(|v| v.to_str().ok()).map(str::to_owned);
        on_event(ChatEvent::Started { generation_id: generation_id.clone() });

        let mut outcome = StreamOutcome { generation_id, served_model: None, finish_reason: None, usage: None, tool_calls: Vec::new() };
        let mut assembler = ToolCallAssembler::default();
        let mut identified = false;
        let mut decoder = Decoder::default();
        let mut body = resp.bytes_stream();
        loop {
            let next = tokio::time::timeout(self.cfg.stream_idle_timeout, body.next())
                .await
                .map_err(|_| GatewayError::new(ErrorKind::Timeout, "no data from the gateway within the idle limit"))?;
            let ended = next.is_none();
            let frames = match next {
                Some(Ok(bytes)) => decoder.feed(&bytes),
                Some(Err(e)) => return Err(interrupted(GatewayError::from_transport(&e))),
                None => decoder.finish(),
            }
            .map_err(|e| GatewayError::new(ErrorKind::Protocol, e.to_string()))?;
            for frame in frames {
                match frame {
                    Frame::Comment => {}
                    Frame::Done => {
                        outcome.tool_calls = assembler.finish()?;
                        return Ok(outcome);
                    }
                    Frame::Data(data) => handle_chunk(&data, &mut outcome, &mut assembler, &mut identified, &mut on_event)?,
                }
            }
            if ended {
                return Err(GatewayError::new(ErrorKind::Interrupted, "the stream ended before its final frame"));
            }
        }
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, GatewayError> {
        let resp = req.send().await.map_err(|e| GatewayError::from_transport(&e))?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(resp);
        }
        let retry_after = retry_after(resp.headers());
        let text = resp.text().await.unwrap_or_default();
        let envelope: Option<ErrorEnvelope> = serde_json::from_str(&text).ok();
        let reason = envelope.as_ref().and_then(|e| metadata_reason(&e.error));
        let required_micro_usd = envelope.as_ref().and_then(|e| metadata_required_micro_usd(&e.error));
        let detail = envelope.and_then(|e| e.error.message).unwrap_or_else(|| truncate(&text, 300));
        Err(GatewayError::from_status(status, reason.as_deref(), required_micro_usd, retry_after, detail))
    }
}

fn handle_chunk(
    data: &str,
    outcome: &mut StreamOutcome,
    assembler: &mut ToolCallAssembler,
    identified: &mut bool,
    on_event: &mut impl FnMut(ChatEvent),
) -> Result<(), GatewayError> {
    let chunk: Chunk = serde_json::from_str(data).map_err(|e| GatewayError::new(ErrorKind::Protocol, format!("bad chunk: {e}")))?;

    // The body's id and model: the header id wins, and the last non-empty model is the one
    // that answered. The single `Identified` event reports both as soon as either appears.
    let chunk_id = chunk.id.as_deref().filter(|id| !id.is_empty());
    let chunk_model = chunk.model.as_deref().filter(|model| !model.is_empty());
    if outcome.generation_id.is_none() {
        outcome.generation_id = chunk_id.map(str::to_owned);
    }
    if let Some(model) = chunk_model {
        outcome.served_model = Some(model.to_owned());
    }
    if !*identified && (chunk_id.is_some() || chunk_model.is_some()) {
        *identified = true;
        on_event(ChatEvent::Identified { generation_id: outcome.generation_id.clone(), model: outcome.served_model.clone() });
    }

    if let Some(error) = chunk.error {
        // HTTP status is already 200 here; the code inside the frame says what happened.
        let status = error_code(&error).unwrap_or(502);
        let reason = metadata_reason(&error);
        let required_micro_usd = metadata_required_micro_usd(&error);
        let mut err = GatewayError::from_status(status, reason.as_deref(), required_micro_usd, None, error.message.unwrap_or_default());
        if err.kind == ErrorKind::Protocol {
            err.kind = ErrorKind::Unavailable;
        }
        return Err(err);
    }
    for choice in chunk.choices {
        if let Some(delta) = choice.delta {
            if let Some(text) = delta.content.filter(|t| !t.is_empty()) {
                on_event(ChatEvent::Delta { text });
            }
            if !delta.tool_calls.is_empty() {
                assembler.feed(&delta.tool_calls)?;
            }
        }
        if let Some(reason) = choice.finish_reason {
            outcome.finish_reason = Some(FinishReason::parse(&reason));
        }
    }
    if let Some(usage) = chunk.usage {
        outcome.usage = Some(usage.clone());
        on_event(ChatEvent::Usage { usage });
    }
    Ok(())
}

fn interrupted(mut err: GatewayError) -> GatewayError {
    if err.kind != ErrorKind::Timeout {
        err.kind = ErrorKind::Interrupted;
    }
    err
}

fn error_code(error: &ErrorObject) -> Option<u16> {
    match error.code.as_ref()? {
        serde_json::Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn metadata_reason(error: &ErrorObject) -> Option<String> {
    error.metadata.as_ref()?.get("reason")?.as_str().map(str::to_owned)
}

/// A 402 credit refusal's `metadata.required_micro_usd`: the reservation that did not fit.
fn metadata_required_micro_usd(error: &ErrorObject) -> Option<i64> {
    error.metadata.as_ref()?.get("required_micro_usd")?.as_i64()
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let secs: u64 = headers.get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs.min(3600)))
}

async fn json_body<T: serde::de::DeserializeOwned>(resp: reqwest::Response) -> Result<T, GatewayError> {
    let text = resp.text().await.map_err(|e| GatewayError::from_transport(&e))?;
    // A 200 whose body holds only an error is part of the contract; read it as that error.
    if let Ok(env) = serde_json::from_str::<ErrorEnvelope>(&text) {
        let status = error_code(&env.error).unwrap_or(502);
        let reason = metadata_reason(&env.error);
        let required_micro_usd = metadata_required_micro_usd(&env.error);
        return Err(GatewayError::from_status(status, reason.as_deref(), required_micro_usd, None, env.error.message.unwrap_or_default()));
    }
    serde_json::from_str(&text).map_err(|e| GatewayError::new(ErrorKind::Protocol, format!("unexpected response: {e}")))
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
