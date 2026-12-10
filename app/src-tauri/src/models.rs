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
use buddy_ai::{AccessInputs, Availability, GatewayState, LocalModel, LocalRuntime, LocalState, ModelEvent, Route, availability};
use gateway_models::{AccessClass, ChatMessage, ModelRecord};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tokio::sync::Notify;

/// The longest prompt the test box sends; the conversation engine will have its own limits.
const MAX_PROMPT_CHARS: usize = 8_000;

#[derive(Default)]
struct Cache {
    refreshed: bool,
    local_running: Option<bool>,
    local_version: Option<String>,
    local_models: Vec<LocalModel>,
    gateway_state: Option<GatewayState>,
    remote_models: Vec<RemoteModel>,
}

pub struct Ai {
    pub local: LocalRuntime,
    cache: Mutex<Cache>,
    running: Mutex<HashMap<String, Arc<Notify>>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemoteModel {
    pub id: String,
    pub name: String,
    pub access: AccessClass,
    pub context_length: Option<u64>,
    pub prompt_per_million: Option<f64>,
    pub completion_per_million: Option<f64>,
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
    squeezed.contains("openrouter") || squeezed.contains("stripe")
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
        })
    }

    /// `None` for an access class this version does not know: listed, never used.
    fn route(&self) -> Option<Route> {
        match self.access {
            AccessClass::TimePass => Some(Route::TimePass),
            AccessClass::Metered => Some(Route::Metered),
            AccessClass::Unknown => None,
        }
    }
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
        Ai { local, cache: Mutex::new(Cache::default()), running: Mutex::new(HashMap::new()) }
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

async fn refresh(state: &AppState) {
    let ai = &state.ai;
    let (version, models) = tokio::join!(ai.local.version(), ai.local.models());
    let connections = state.connections();
    let remote = match &connections.model_gateway {
        Some(gateway) => Some(gateway.list_models().await),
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
            cache.remote_models.clear();
        }
        Some(Ok(records)) => {
            cache.gateway_state = Some(GatewayState::Reachable);
            cache.remote_models = records.into_iter().filter_map(RemoteModel::from_record).collect();
        }
        Some(Err(e)) => {
            warning!("model list failed: {:?} {}", e.kind, e.detail);
            // A configured gateway that answered with an error is reachable; only a
            // transport failure is "unreachable".
            let reachable = e.status.is_some();
            cache.gateway_state = Some(if reachable { GatewayState::Reachable } else { GatewayState::Unreachable });
            cache.remote_models.clear();
        }
    }
}

fn overview(state: &AppState) -> AiOverview {
    let connections = state.connections();
    let gateway = state.ai.gateway_state(&connections.models);
    let entitlements = state.account.entitlements();
    let cache = state.ai.cache();
    let local = if cache.local_running == Some(true) { LocalState::Running } else { LocalState::NotRunning };
    let inputs = AccessInputs { local, gateway, signed_in: state.session.is_some(), entitlements: &entitlements, monotonic_now: state.mono() };
    let routes = Routes {
        local: availability(Route::Local, &inputs),
        time_pass: availability(Route::TimePass, &inputs),
        metered: availability(Route::Metered, &inputs),
    };
    AiOverview {
        local: LocalView {
            url: state.ai.local.base_url().to_owned(),
            running: cache.local_running,
            version: cache.local_version.clone(),
            models: cache.local_models.clone(),
        },
        gateway: GatewayView { setup: connections.models.clone(), state: gateway, models: cache.remote_models.clone() },
        signed_in: state.session.is_some(),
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
    refresh(&state).await;
    if state.session.is_some() {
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
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None }];
    let plan = match route.as_str() {
        "local" => {
            let cache = state.ai.cache();
            match cache.local_models.iter().find(|m| m.name == model) {
                // A cloud model the local runtime lists is not free: it is not on this route.
                Some(m) if !m.remote => Route::Local,
                _ => return Err(CmdError::new("unknown_model")),
            }
        }
        "remote" => {
            let cache = state.ai.cache();
            match cache.remote_models.iter().find(|m| m.id == model) {
                Some(m) => m.route().ok_or(CmdError::new("refused"))?,
                None => return Err(CmdError::new("unknown_model")),
            }
        }
        _ => return Err(CmdError::new("internal")),
    };

    let id = uuid::Uuid::new_v4().to_string();
    let cancel = Arc::new(Notify::new());
    state.ai.running.lock().unwrap_or_else(|p| p.into_inner()).insert(id.clone(), Arc::clone(&cancel));
    let done_id = id.clone();
    let turn = ChatTurn { request_id: id.clone(), route: plan, model, messages };
    tauri::async_runtime::spawn(async move {
        let send = |event: ModelEvent| {
            let _ = on_event.send(event);
        };
        chat::run_turn(&state, turn, &send, cancel).await;
        state.ai.running.lock().unwrap_or_else(|p| p.into_inner()).remove(&done_id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_names_are_caught_in_any_spelling() {
        for text in ["openrouter/auto", "OpenRouter: Auto Router", "Open Router", "open-router", "STRIPE"] {
            assert!(names_a_vendor(text), "{text}");
        }
        for text in ["llama3.2:3b", "gpt-oss:120b-cloud", "Qwen3 Coder", "mistral/large"] {
            assert!(!names_a_vendor(text), "{text}");
        }
    }

    #[test]
    fn unknown_access_is_never_used() {
        let m = |access| RemoteModel {
            id: "m".into(),
            name: "m".into(),
            access,
            context_length: None,
            prompt_per_million: None,
            completion_per_million: None,
        };
        assert_eq!(m(AccessClass::TimePass).route(), Some(Route::TimePass));
        assert_eq!(m(AccessClass::Metered).route(), Some(Route::Metered));
        assert_eq!(m(AccessClass::Unknown).route(), None);
    }
}
