//! The three ways to a model, as commands: the local runtime, and the model gateway for
//! cloud-pass and metered models.
//!
//! The local route reads nothing but the runtime: no account, gateway or balance can ever
//! block it. Remote availability is a hint for the interface; the gateway enforces access on
//! every request, and its answer is what the person sees.

use crate::AppState;
use crate::chat::{self, ChatTurn};
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::settings::Setup;
use buddy_ai::{AccessInputs, Availability, FailureCode, GatewayState, LocalModel, LocalRuntime, LocalState, ModelEvent, Route, availability};
use buddy_usage::{RequestState, Settlement, UsageRecord, UsageRoute};
use gateway_models::{AccessClass, ChatMessage, ErrorKind, ModelRecord};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tokio::sync::Notify;

/// The longest prompt one model turn may carry. The Models page and the Talk share it.
pub(crate) const MAX_PROMPT_CHARS: usize = 8_000;

/// How long the chat's own list refresh may take. The chat has already ended; this is a side
/// errand and must never hold the person's failure message. Unit tests shorten it so a
/// hanging read is exercised without waiting.
#[cfg(not(test))]
const MODEL_GONE_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const MODEL_GONE_REFRESH_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Cache {
    refreshed: bool,
    local_running: Option<bool>,
    local_version: Option<String>,
    local_models: Vec<LocalModel>,
    gateway_state: Option<GatewayState>,
    /// The base URL and contract that produced `remote_models`, so a failed read against a
    /// changed gateway never offers the previous gateway's catalogue.
    gateway_source: Option<String>,
    remote_models: Vec<RemoteModel>,
}

/// Identifies the configured model gateway's source (the address and the contract).
fn gateway_key(gateway: &gateway_models::ModelGateway) -> String {
    let config = gateway.config();
    format!("{}|{}", config.base_url, config.contract)
}

/// Applies a failed catalogue read to the cache: keep the last known models only while they
/// came from this gateway, and mark the gateway unreachable unless the answer was an auth
/// refusal (a reachable gateway with a session problem). Never clears into an empty reachable
/// catalogue.
fn failed_catalogue(cache: &mut Cache, key: &str, kind: ErrorKind) {
    if cache.gateway_source.as_deref() != Some(key) {
        cache.remote_models.clear();
        cache.gateway_source = None;
    }
    let auth = matches!(kind, ErrorKind::Unauthorized | ErrorKind::Forbidden);
    cache.gateway_state = Some(if auth { GatewayState::Reachable } else { GatewayState::Unreachable });
}

pub struct Ai {
    local: RwLock<LocalRuntime>,
    cache: Mutex<Cache>,
    running: Mutex<HashMap<String, Arc<Notify>>>,
}

impl Ai {
    /// A snapshot of the local runtime client: the configured fallback or the managed one.
    /// `LocalRuntime` is cheap to clone (a URL and an HTTP client handle).
    pub(crate) fn local(&self) -> LocalRuntime {
        self.local.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Points the local route at the managed runtime's loopback port (or back at the fallback).
    pub(crate) fn set_local_url(&self, url: &str) -> Result<(), String> {
        let runtime = LocalRuntime::new(url).map_err(|e| e.to_string())?;
        *self.local.write().unwrap_or_else(|p| p.into_inner()) = runtime;
        self.cache().refreshed = false;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteModel {
    pub id: String,
    pub name: String,
    pub access: AccessClass,
    pub context_length: Option<u64>,
    pub prompt_per_million: Option<f64>,
    pub completion_per_million: Option<f64>,
    /// What the model's list entry says it accepts. Only `tools` is read here (D-018).
    pub supported_parameters: Vec<String>,
    /// Input modalities from the model list entry (for example `text`, `image`); used by the
    /// Senses page to offer vision-capable models (D-042).
    #[serde(default)]
    pub input_modalities: Vec<String>,
}

#[derive(Serialize)]
pub struct LocalView {
    url: String,
    running: Option<bool>,
    version: Option<String>,
    models: Vec<LocalModel>,
}

#[derive(Serialize)]
pub struct GatewayView {
    setup: Setup,
    state: GatewayState,
    models: Vec<RemoteModel>,
}

#[derive(Serialize)]
pub struct AiOverview {
    local: LocalView,
    gateway: GatewayView,
    signed_in: bool,
    routes: Routes,
}

#[derive(Serialize)]
pub struct Routes {
    local: Availability,
    time_pass: Availability,
    metered: Availability,
}

/// Vendor names must not reach the interface (requirements NFR-BRAND-1). A gateway is asked
/// to leave such entries out (contracts/model-gateway.md); this is the app's own guard.
pub fn names_a_vendor(text: &str) -> bool {
    let lower = text.to_lowercase();
    let squeezed: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    squeezed.contains("openrouter") || squeezed.contains("stripe") || squeezed.contains("ollama")
}

impl RemoteModel {
    fn from_record(r: ModelRecord) -> Option<RemoteModel> {
        let name = r.name.clone().unwrap_or_else(|| r.id.clone());
        if names_a_vendor(&r.id) || names_a_vendor(&name) {
            return None;
        }
        Some(RemoteModel {
            prompt_per_million: r.pricing.prompt_per_million(),
            completion_per_million: r.pricing.completion_per_million(),
            id: r.id,
            name,
            access: r.access,
            context_length: r.context_length,
            supported_parameters: r.supported_parameters,
            input_modalities: r.architecture.input_modalities,
        })
    }

    /// A remote model may use tools only when its list entry says it accepts them (D-018).
    fn supports_tools(&self) -> bool {
        self.supported_parameters.iter().any(|parameter| parameter == "tools")
    }

    /// `None` for an access class this version does not know: listed, never used.
    pub(crate) fn route(&self) -> Option<Route> {
        match self.access {
            AccessClass::TimePass => Some(Route::TimePass),
            AccessClass::Metered => Some(Route::Metered),
            AccessClass::Unknown => None,
        }
    }
}

/// The cached local model list, for the Senses page's model picker.
pub(crate) fn cached_local_models(state: &AppState) -> Vec<LocalModel> {
    state.ai.cache().local_models.clone()
}

/// The cached remote model list, for the Senses page's model picker.
pub(crate) fn cached_remote_models(state: &AppState) -> Vec<RemoteModel> {
    state.ai.cache().remote_models.clone()
}

/// Refreshes the model lists once if they have not been read this run.
pub(crate) async fn ensure_refreshed(state: &AppState) {
    if !state.ai.cache().refreshed {
        refresh(state).await;
    }
}

/// Refreshes only the local runtime's state and model list, leaving the gateway cache alone.
/// The reflection page and its nightly run use local models only and never touch a gateway.
pub(crate) async fn refresh_local(state: &AppState) {
    let ai = &state.ai;
    let local = ai.local();
    let (version, models) = tokio::join!(local.version(), local.models());
    let mut cache = ai.cache();
    match version {
        Ok(v) => {
            cache.local_running = Some(true);
            cache.local_version = Some(v);
        }
        Err(e) => {
            info!("local runtime: {e}");
            cache.local_running = Some(false);
            cache.local_version = None;
        }
    }
    cache.local_models = models.unwrap_or_default();
}

/// Whether the local runtime answered its last check.
pub(crate) fn local_running(state: &AppState) -> bool {
    state.ai.cache().local_running == Some(true)
}

/// The stable code for a failed model turn; the interface words it.
pub(crate) fn failure_code_name(code: FailureCode) -> &'static str {
    match code {
        FailureCode::LocalRuntimeNotRunning => "local_runtime_not_running",
        FailureCode::LocalModelMissing => "local_model_missing",
        FailureCode::GatewayNotConfigured => "gateway_not_configured",
        FailureCode::GatewayUnreachable => "gateway_unreachable",
        FailureCode::NotSignedIn => "not_signed_in",
        FailureCode::Unauthorized => "unauthorized",
        FailureCode::SignInUnreachable => "sign_in_unreachable",
        FailureCode::IdentityNotConfigured => "identity_not_configured",
        FailureCode::IdentityInvalid => "identity_invalid",
        FailureCode::TimePassRequired => "time_pass_required",
        FailureCode::AllowanceExhausted => "allowance_exhausted",
        FailureCode::CreditsRequired => "credits_required",
        FailureCode::SpendingCeiling => "spending_ceiling",
        FailureCode::Refused => "refused",
        FailureCode::RateLimited => "rate_limited",
        FailureCode::Unavailable => "unavailable",
        FailureCode::ModelGone => "model_gone",
        FailureCode::Timeout => "timeout",
        FailureCode::Interrupted => "interrupted",
        FailureCode::Cancelled => "cancelled",
        FailureCode::Internal => "internal",
    }
}

/// One silent local model call, no tools, fixed to the local route: never a gateway, an
/// account or the network. Shared by the non-Talk local roles (the nightly reflection and
/// pet-to-talk's interpreter).
pub(crate) async fn ask_local(state: &AppState, model: &str, prompt: String) -> Result<String, &'static str> {
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }];
    let request_id = uuid::Uuid::new_v4().to_string();
    let turn = ChatTurn { request_id: request_id.clone(), route: Route::Local, model: model.to_owned(), messages, tools: false };
    let cancel = state.ai.begin_request(&request_id);
    let answer = Mutex::new(String::new());
    let failed = Mutex::new(None::<FailureCode>);
    let send = |event: ModelEvent| match event {
        ModelEvent::Delta { text } => answer.lock().unwrap_or_else(|p| p.into_inner()).push_str(&text),
        ModelEvent::Failed { code, .. } => *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(code),
        _ => {}
    };
    chat::run_turn(state, turn, &send, cancel).await;
    state.ai.end_request(&request_id);
    if let Some(code) = failed.lock().unwrap_or_else(|p| p.into_inner()).take() {
        return Err(failure_code_name(code));
    }
    Ok(answer.into_inner().unwrap_or_else(|p| p.into_inner()))
}

/// Whether a route is usable right now (the same availability rule every model call uses).
pub(crate) fn route_ready(state: &AppState, route: Route) -> bool {
    let connections = state.connections();
    let gateway = state.ai.gateway_state(&connections.models);
    let entitlements = state.account.entitlements();
    let cache = state.ai.cache();
    let local = if cache.local_running == Some(true) { LocalState::Running } else { LocalState::NotRunning };
    let inputs = AccessInputs { local, gateway, sign_in: state.sign_in_state(), entitlements: &entitlements, monotonic_now: state.mono() };
    matches!(availability(route, &inputs), Availability::Ready)
}

/// Seeds the local model cache with explicit `(name, remote)` entries, so a test can prove a
/// cloud model listed by the local runtime is kept off the local route (D-063).
#[cfg(test)]
pub(crate) fn seed_local_models_raw_for_test(state: &AppState, models: &[(&str, bool)]) {
    let models = models
        .iter()
        .map(|(name, remote)| LocalModel {
            name: (*name).to_string(),
            size_bytes: None,
            family: None,
            parameter_size: None,
            quantization: None,
            remote: *remote,
        })
        .collect();
    let mut cache = state.ai.cache();
    cache.refreshed = true;
    cache.local_running = Some(true);
    cache.local_models = models;
}

/// Seeds the remote catalogue with explicit models, so a spending test can price a request
/// without a gateway.
#[cfg(test)]
pub(crate) fn seed_remote_models_for_test(state: &AppState, models: &[(&str, AccessClass, Option<f64>, Option<f64>)]) {
    let mut cache = state.ai.cache();
    cache.refreshed = true;
    cache.remote_models = models
        .iter()
        .map(|(id, access, prompt, completion)| RemoteModel {
            id: (*id).to_string(),
            name: (*id).to_string(),
            access: *access,
            context_length: None,
            prompt_per_million: *prompt,
            completion_per_million: *completion,
            supported_parameters: Vec::new(),
            input_modalities: Vec::new(),
        })
        .collect();
}

/// Seeds the local model cache for a test that drives the senses or the desktop agent without
/// a real runtime.
#[cfg(test)]
pub(crate) fn seed_local_models_for_test(state: &AppState, names: &[&str]) {
    let models = names
        .iter()
        .map(|name| LocalModel { name: (*name).to_string(), size_bytes: None, family: None, parameter_size: None, quantization: None, remote: false })
        .collect();
    let mut cache = state.ai.cache();
    cache.refreshed = true;
    cache.local_running = Some(true);
    cache.local_models = models;
}

impl Ai {
    pub fn new() -> Ai {
        let url = std::env::var("BUDDY_LOCAL_RUNTIME_URL").unwrap_or_else(|_| buddy_ai::local::DEFAULT_URL.to_owned());
        Ai::with_local_url(&url)
    }

    /// An `Ai` whose local runtime is at `url`. Crate-private so a test can point at a stub
    /// without a process-wide `BUDDY_LOCAL_RUNTIME_URL` racing other tests.
    pub(crate) fn with_local_url(url: &str) -> Ai {
        let local = LocalRuntime::new(url).unwrap_or_else(|e| {
            warning!("local runtime address {url:?} refused ({e}); using the default");
            LocalRuntime::new(buddy_ai::local::DEFAULT_URL).expect("the default local address is valid")
        });
        Ai { local: RwLock::new(local), cache: Mutex::new(Cache::default()), running: Mutex::new(HashMap::new()) }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn gateway_state(&self, setup: &Setup) -> GatewayState {
        match setup {
            Setup::NotConfigured => GatewayState::NotConfigured,
            Setup::Invalid { .. } => GatewayState::Invalid,
            Setup::Configured => self.cache().gateway_state.unwrap_or(GatewayState::Configured),
        }
    }
}

impl Default for Ai {
    fn default() -> Ai {
        Ai::new()
    }
}

impl Ai {
    /// Registers a running request so `ai_cancel` can stop it, and answers its cancel handle.
    /// The request id is fixed before the first attempt and reused on retries.
    pub(crate) fn begin_request(&self, request_id: &str) -> Arc<Notify> {
        let cancel = Arc::new(Notify::new());
        self.running.lock().unwrap_or_else(|p| p.into_inner()).insert(request_id.to_owned(), Arc::clone(&cancel));
        cancel
    }

    /// Forgets a finished request so a late stop finds nothing.
    pub(crate) fn end_request(&self, request_id: &str) {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).remove(request_id);
    }
}

/// Resolves the interface's route and model to a plan and whether the model may use tools.
/// Shared by `ai_chat` and `talk`, so both refuse an unknown model the same way.
pub(crate) fn plan_for(state: &AppState, route: &str, model: &str) -> Result<(Route, bool), CmdError> {
    match route {
        "local" => {
            let cache = state.ai.cache();
            match cache.local_models.iter().find(|m| m.name == model) {
                // A cloud model the local runtime lists is not free: it is not on this route.
                // The local driver asks the runtime whether the model supports tools and
                // offers the registry only when it does (D-018).
                Some(m) if !m.remote => Ok((Route::Local, true)),
                _ => Err(CmdError::new("unknown_model")),
            }
        }
        "remote" => {
            let cache = state.ai.cache();
            match cache.remote_models.iter().find(|m| m.id == model) {
                // A model whose list entry does not name `tools` chats with no registry.
                Some(m) => Ok((m.route().ok_or(CmdError::new("refused"))?, m.supports_tools())),
                None => Err(CmdError::new("unknown_model")),
            }
        }
        _ => Err(CmdError::new("internal")),
    }
}

/// Reads the local runtime and the remote catalogue into the cache.
pub(crate) async fn refresh(state: &AppState) {
    let ai = &state.ai;
    let local = ai.local();
    let (version, models) = tokio::join!(local.version(), local.models());
    let connections = state.connections();
    let remote = match &connections.model_gateway {
        Some(gateway) => Some((gateway_key(gateway), gateway.list_models().await)),
        None => None,
    };
    let mut cache = ai.cache();
    cache.refreshed = true;
    match version {
        Ok(v) => {
            cache.local_running = Some(true);
            cache.local_version = Some(v);
        }
        Err(e) => {
            info!("local runtime: {e}");
            cache.local_running = Some(false);
            cache.local_version = None;
        }
    }
    cache.local_models = models.unwrap_or_default();
    match remote {
        None => {
            cache.gateway_state = None;
            cache.gateway_source = None;
            cache.remote_models.clear();
        }
        Some((key, Ok(records))) => {
            cache.gateway_state = Some(GatewayState::Reachable);
            cache.gateway_source = Some(key);
            cache.remote_models = records.into_iter().filter_map(RemoteModel::from_record).collect();
        }
        Some((key, Err(e))) => {
            warning!("model list failed: {:?} {}", e.kind, e.detail);
            failed_catalogue(&mut cache, &key, e.kind);
        }
    }
}

/// SC-66: refreshes only the remote catalogue after a chat learned its model is gone. The
/// local runtime is neither read nor changed — the metered and local routes must stay
/// unaffected, and a stalled runtime must not delay the failure — and the read is bounded so
/// the failure event reaches the page promptly. A failed or slow read keeps the previous
/// remote list rather than clearing it; the page then still shows what it knew.
pub(crate) async fn refresh_remote_after_model_gone(state: &AppState) {
    let Some(gateway) = state.connections().model_gateway.clone() else {
        // No remote catalogue is configured: there is nothing to read and nothing to keep.
        return;
    };
    let key = gateway_key(&gateway);
    let read = tokio::time::timeout(MODEL_GONE_REFRESH_TIMEOUT, gateway.list_models()).await;
    let mut cache = state.ai.cache();
    // The page re-reads the overview after the failure; a cache marked fresh keeps that
    // re-read from triggering another list request, whether this read answered or not.
    cache.refreshed = true;
    match read {
        Ok(Ok(records)) => {
            cache.gateway_state = Some(GatewayState::Reachable);
            cache.gateway_source = Some(key);
            cache.remote_models = records.into_iter().filter_map(RemoteModel::from_record).collect();
        }
        Ok(Err(e)) => {
            warning!("model list refresh after a gone model failed: {:?} {}", e.kind, e.detail);
            failed_catalogue(&mut cache, &key, e.kind);
        }
        Err(_) => {
            warning!("model list refresh after a gone model timed out; keeping the last list");
            failed_catalogue(&mut cache, &key, ErrorKind::Timeout);
        }
    }
}

pub(crate) fn overview(state: &AppState) -> AiOverview {
    let connections = state.connections();
    let gateway = state.ai.gateway_state(&connections.models);
    let entitlements = state.account.entitlements();
    let cache = state.ai.cache();
    let local = if cache.local_running == Some(true) { LocalState::Running } else { LocalState::NotRunning };
    let inputs = AccessInputs { local, gateway, sign_in: state.sign_in_state(), entitlements: &entitlements, monotonic_now: state.mono() };
    let routes = Routes {
        local: availability(Route::Local, &inputs),
        time_pass: availability(Route::TimePass, &inputs),
        metered: availability(Route::Metered, &inputs),
    };
    AiOverview {
        local: LocalView {
            url: state.ai.local().base_url().to_owned(),
            running: cache.local_running,
            version: cache.local_version.clone(),
            models: cache.local_models.clone(),
        },
        gateway: GatewayView { setup: connections.models.clone(), state: gateway, models: cache.remote_models.clone() },
        signed_in: state.signed_in(),
        routes,
    }
}

#[tauri::command]
pub async fn ai_overview(state: State<'_, Arc<AppState>>) -> Result<AiOverview, CmdError> {
    if !state.ai.cache().refreshed {
        refresh(&state).await;
    }
    Ok(overview(&state))
}

#[tauri::command]
pub async fn ai_refresh(state: State<'_, Arc<AppState>>) -> Result<AiOverview, CmdError> {
    state.reload_connections();
    // SC-62's retry: Refresh after "can't reach sign-in" asks the identity service again.
    state.identity.retry_if_unreachable(&state).await;
    refresh(&state).await;
    if state.signed_in() {
        state.account.refresh_entitlements(&state).await;
    }
    Ok(overview(&state))
}

/// Starts one answer and returns its request id at once; events arrive on `on_event`.
#[tauri::command]
pub async fn ai_chat(app: AppHandle, route: String, model: String, prompt: String, on_event: Channel<ModelEvent>) -> Result<String, CmdError> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(CmdError::new("invalid_request"));
    }
    let (plan, tools) = plan_for(&state, &route, &model)?;
    // D-068: the local courtesy ceiling refuses a paid request before it is sent; local and
    // time-pass requests never consult it.
    crate::spending::enforce(&state, &route, &model, &prompt)?;
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }];

    let id = uuid::Uuid::new_v4().to_string();
    let cancel = state.ai.begin_request(&id);
    let done_id = id.clone();
    let turn = ChatTurn { request_id: id.clone(), route: plan, model, messages, tools };
    tauri::async_runtime::spawn(async move {
        let send = |event: ModelEvent| {
            let _ = on_event.send(event);
        };
        chat::run_turn(&state, turn, &send, cancel).await;
        state.ai.end_request(&done_id);
    });
    Ok(id)
}

/// Stops an answer. Stopping one that has already ended does nothing.
#[tauri::command]
pub fn ai_cancel(state: State<'_, Arc<AppState>>, request_id: String) {
    if let Some(cancel) = state.ai.running.lock().unwrap_or_else(|p| p.into_inner()).get(&request_id) {
        cancel.notify_one();
    }
}

/// One row of the usage list, with no prompt or answer text (D-017, NFR-PRIV-1).
#[derive(Clone, Debug, Serialize)]
pub struct UsageRecordView {
    pub id: String,
    pub request_id: String,
    pub round: u32,
    pub route: UsageRoute,
    pub requested_model: String,
    pub served_model: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub reported_cost_micro: Option<i64>,
    pub server_cost_micro: Option<i64>,
    pub request_state: RequestState,
    pub settlement: Settlement,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub finish_reason: Option<String>,
}

impl From<UsageRecord> for UsageRecordView {
    fn from(record: UsageRecord) -> Self {
        UsageRecordView {
            id: record.id,
            request_id: record.request_id,
            round: record.round,
            route: record.route,
            requested_model: record.requested_model,
            served_model: record.served_model,
            prompt_tokens: record.prompt_tokens,
            completion_tokens: record.completion_tokens,
            reported_cost_micro: record.reported_cost_micro,
            server_cost_micro: record.server_cost_micro,
            request_state: record.request_state,
            settlement: record.settlement,
            started_at: record.started_at,
            ended_at: record.ended_at,
            finish_reason: record.finish_reason,
        }
    }
}

/// The latest request rounds, newest first, as the panel's usage list shows them.
#[tauri::command]
pub fn usage_recent(
    state: State<'_, Arc<AppState>>,
    limit: usize,
    before: Option<i64>,
    before_id: Option<String>,
) -> Result<Vec<UsageRecordView>, CmdError> {
    recent_view(&state, limit, before, before_id.as_deref())
}

/// The command's body, apart from the Tauri handle so tests can drive it directly.
fn recent_view(state: &AppState, limit: usize, before: Option<i64>, before_id: Option<&str>) -> Result<Vec<UsageRecordView>, CmdError> {
    let Some(usage) = state.usage.as_ref() else {
        return Ok(Vec::new());
    };
    // A list, not an export: bound what one call can return.
    let limit = limit.clamp(1, 100);
    usage.recent(limit, before, before_id).map(|records| records.into_iter().map(UsageRecordView::from).collect()).map_err(|e| {
        warning!("could not list usage records: {e}");
        CmdError::new("internal")
    })
}

#[cfg(any(test, feature = "scenarios"))]
impl Ai {
    /// The remote list as the last refresh left it, for the shell's own tests and scenarios.
    pub(crate) fn cached_remote_models(&self) -> Vec<RemoteModel> {
        self.cache().remote_models.clone()
    }
}

#[cfg(test)]
impl Ai {
    /// The local list as the last refresh left it, for the shell's own tests.
    pub(crate) fn cached_local_models(&self) -> Vec<LocalModel> {
        self.cache().local_models.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use buddy_usage::{NewRecord, Observed, RequestState, Settlement, UsageRoute};
    use std::path::PathBuf;

    /// A loopback address nothing listens on: none of these tests sends a model request.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-models-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn vendor_names_are_caught_in_any_spelling() {
        for text in ["openrouter/auto", "OpenRouter: Auto Router", "Open Router", "open-router", "STRIPE"] {
            assert!(names_a_vendor(text), "{text}");
        }
        // The project's brand set includes the local runtime's cloud vendor too: a cause or a
        // model name may not carry it into the interface (.scripts/gates/check-ui-brands.mjs).
        assert!(names_a_vendor("ollama/cloud-model"), "ollama/cloud-model");
        assert!(names_a_vendor("Ollama Cloud"), "Ollama Cloud");
        for text in ["llama3.2:3b", "gpt-oss:120b-cloud", "Qwen3 Coder", "mistral/large"] {
            assert!(!names_a_vendor(text), "{text}");
        }
    }

    #[test]
    fn unknown_access_is_never_used() {
        let m = |access, parameters: Vec<String>| RemoteModel {
            id: "m".into(),
            name: "m".into(),
            access,
            context_length: None,
            prompt_per_million: None,
            completion_per_million: None,
            supported_parameters: parameters,
            input_modalities: Vec::new(),
        };
        assert_eq!(m(AccessClass::TimePass, Vec::new()).route(), Some(Route::TimePass));
        assert_eq!(m(AccessClass::Metered, Vec::new()).route(), Some(Route::Metered));
        assert_eq!(m(AccessClass::Unknown, Vec::new()).route(), None);
    }

    /// D-018: only a model whose list entry names `tools` is offered the registry.
    #[test]
    fn tools_are_offered_only_when_the_list_entry_names_them() {
        let m = |parameters: Vec<String>| RemoteModel {
            id: "m".into(),
            name: "m".into(),
            access: AccessClass::Metered,
            context_length: None,
            prompt_per_million: None,
            completion_per_million: None,
            supported_parameters: parameters,
            input_modalities: Vec::new(),
        };
        assert!(m(vec!["tools".into(), "temperature".into()]).supports_tools());
        assert!(!m(vec!["temperature".into()]).supports_tools());
        assert!(!m(Vec::new()).supports_tools());
    }

    #[tokio::test]
    async fn usage_recent_lists_newest_first_without_text() {
        let dir = TempDir::new();
        let state =
            AppState::with_ai(dir.paths(), None, Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap();
        let store = state.usage.as_ref().expect("a usage store");
        for (request, started) in [("old-request", 100_i64), ("new-request", 200_i64)] {
            let id = store
                .begin(NewRecord {
                    request_id: request.into(),
                    round: 0,
                    route: UsageRoute::Metered,
                    requested_model: "asked-model".into(),
                    started_at: started,
                })
                .unwrap();
            store
                .observe(
                    &id,
                    &Observed {
                        accepted: true,
                        generation_id: Some(format!("gen-{request}")),
                        served_model: Some("served-model".into()),
                        prompt_tokens: Some(11),
                        completion_tokens: Some(7),
                        reported_cost_micro: Some(350),
                    },
                )
                .unwrap();
            store.close(&id, RequestState::Completed, Some("stop"), started + 1).unwrap();
        }

        let views = recent_view(&state, 10, None, None).unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].request_id, "new-request", "newest first");
        assert_eq!(views[1].request_id, "old-request");
        assert_eq!((views[0].prompt_tokens, views[0].completion_tokens), (Some(11), Some(7)));
        assert_eq!(views[0].reported_cost_micro, Some(350));
        assert_eq!(views[0].served_model.as_deref(), Some("served-model"));
        assert_eq!(views[0].request_state, RequestState::Completed);
        assert_eq!(views[0].settlement, Settlement::Reported);

        // The cursor starts below a `started_at`, so a list can be paged.
        let older = recent_view(&state, 10, Some(200), None).unwrap();
        assert_eq!(older.len(), 1);
        assert_eq!(older[0].request_id, "old-request");

        // No prompt and no answer: exactly the contract's identifiers and numbers.
        let value = serde_json::to_value(&views[0]).unwrap();
        let mut keys: Vec<&str> = value.as_object().expect("an object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "completion_tokens",
                "ended_at",
                "finish_reason",
                "id",
                "prompt_tokens",
                "reported_cost_micro",
                "request_id",
                "request_state",
                "requested_model",
                "round",
                "route",
                "served_model",
                "server_cost_micro",
                "settlement",
                "started_at",
            ]
        );
        for forbidden in ["text", "content", "answer", "prompt", "words"] {
            assert!(!keys.contains(&forbidden), "no words in the usage list: {forbidden} in {keys:?}");
        }
    }
}
