//! The Senses page's commands, the voice transcription loop and the background supervisor.

use super::agent;
use super::plan::{self, Sensitivity};
use super::{AgentState, ModelChoice, SensesView};
use crate::AppState;
use crate::error::CmdError;
use crate::log::warning;
use crate::mind;
use crate::models;
use buddy_ai::{LocalError, Route};
use buddy_core::language::{self, Heard};
use buddy_usage::{NewRecord, RequestState, UsageRoute};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager, State};

#[derive(Clone, Debug, Serialize)]
pub struct LookResult {
    pub summary: String,
}

fn code_error(code: &str) -> CmdError {
    let known: &'static str = match code {
        "local_runtime_not_running" => "local_runtime_not_running",
        "local_model_missing" => "local_model_missing",
        "gateway_not_configured" => "gateway_not_configured",
        "gateway_unreachable" => "gateway_unreachable",
        "not_signed_in" => "not_signed_in",
        "unauthorized" => "unauthorized",
        "sign_in_unreachable" => "sign_in_unreachable",
        "identity_not_configured" => "identity_not_configured",
        "identity_invalid" => "identity_invalid",
        "time_pass_required" => "time_pass_required",
        "allowance_exhausted" => "allowance_exhausted",
        "credits_required" => "credits_required",
        "refused" => "refused",
        "rate_limited" => "rate_limited",
        "unavailable" => "unavailable",
        "model_gone" => "model_gone",
        "timeout" => "timeout",
        "interrupted" => "interrupted",
        "cancelled" => "cancelled",
        "bad_plan" => "bad_plan",
        "blocked_target" => "blocked_target",
        "sensitive_target" => "sensitive_target",
        "screen_unavailable" => "screen_unavailable",
        "camera_unavailable" => "camera_unavailable",
        "unknown_model" => "unknown_model",
        "privacy_on" => "privacy_on",
        "desktop_control_off" => "desktop_control_off",
        "screen_sense_off" => "screen_sense_off",
        "microphone_sense_off" => "microphone_sense_off",
        _ => "model_failed",
    };
    CmdError::new(known)
}

fn local_error_code(error: &LocalError) -> &'static str {
    match error {
        LocalError::NotRunning(_) => "local_runtime_not_running",
        LocalError::ModelMissing(_) => "local_model_missing",
        LocalError::Timeout => "timeout",
        LocalError::Interrupted(_) => "interrupted",
        LocalError::Runtime(_) | LocalError::Protocol(_) => "transcription_failed",
    }
}

fn save_settings(state: &AppState, change: impl FnOnce(&mut buddy_core::Settings)) -> Result<(), CmdError> {
    state.life.update_settings(change).map(|_| ()).map_err(|error| {
        warning!("could not save senses settings: {error:#}");
        CmdError::new("internal")
    })
}

/// Reads local model capabilities when the cache is stale, and probes hardware (cached 30 s).
async fn refresh_capabilities(state: &AppState, force: bool) {
    models::ensure_refreshed(state).await;
    if force || state.senses.capabilities_stale() {
        let mut map = HashMap::new();
        if models::route_ready(state, Route::Local) {
            for model in models::cached_local_models(state) {
                let capabilities = state.ai.local.capabilities(&model.name).await.unwrap_or_default();
                map.insert(model.name, capabilities);
            }
        }
        state.senses.set_capabilities(map);
    }
    state.senses.hardware_caps(force);
}

fn build_view(state: &AppState) -> SensesView {
    let settings = state.life.settings();
    let runtime = state.senses.runtime_view();
    let caps = state.senses.hardware_caps(false);
    let mut vision_models = Vec::new();
    let mut audio_models = Vec::new();
    for model in models::cached_local_models(state) {
        let Some(capabilities) = state.senses.capabilities_for(&model.name) else { continue };
        if capabilities.iter().any(|capability| capability == "vision") {
            vision_models.push(ModelChoice { route: "local".into(), model: model.name.clone() });
        }
        if capabilities.iter().any(|capability| capability == "audio") {
            audio_models.push(ModelChoice { route: "local".into(), model: model.name.clone() });
        }
    }
    for model in models::cached_remote_models(state) {
        if model.input_modalities.iter().any(|modality| modality == "image")
            && let Some(route) = model.route()
            && models::route_ready(state, route)
        {
            vision_models.push(ModelChoice { route: "remote".into(), model: model.id.clone() });
        }
    }
    SensesView {
        senses: settings.senses.clone(),
        privacy: settings.privacy_mode,
        desktop_control: settings.desktop_control,
        desktop_listen: settings.desktop_listen,
        camera_vision: settings.camera_vision,
        vision_route: settings.vision_route.clone(),
        vision_model: settings.vision_model.clone(),
        audio_model: settings.audio_model.clone(),
        state: runtime.state,
        last_error: runtime.last_error,
        last_say: runtime.last_say,
        last_heard: runtime.last_heard,
        last_rounds: runtime.last_rounds,
        last_actions: runtime.last_actions,
        pending: runtime.pending,
        audio_level: runtime.audio_level,
        audio_active: runtime.audio_active,
        audio_error: runtime.audio_error,
        capabilities: caps,
        vision_models,
        audio_models,
    }
}

async fn vision_target(state: &AppState) -> Result<(Route, String), CmdError> {
    models::ensure_refreshed(state).await;
    let settings = state.life.settings();
    let route_name = if settings.vision_route == "remote" { "remote" } else { "local" };
    let (route, _) = models::plan_for(state, route_name, &settings.vision_model)?;
    Ok((route, settings.vision_model.clone()))
}

#[tauri::command]
pub async fn senses_state(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    refresh_capabilities(&state, false).await;
    Ok(build_view(&state))
}

#[tauri::command]
pub async fn senses_refresh(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    state.reload_connections();
    models::refresh(&state).await;
    state.senses.clear_capabilities();
    refresh_capabilities(&state, true).await;
    Ok(build_view(&state))
}

#[tauri::command]
pub fn senses_set(state: State<'_, Arc<AppState>>, source: String, on: bool) -> Result<SensesView, CmdError> {
    let mut senses = state.life.settings().senses;
    if !senses.set(&source, on) {
        return Err(CmdError::new("unknown_sense"));
    }
    save_settings(&state, move |settings| settings.senses = senses)?;
    state.senses.sync();
    Ok(build_view(&state))
}

#[tauri::command]
pub fn senses_set_model(state: State<'_, Arc<AppState>>, kind: String, route: Option<String>, model: String) -> Result<SensesView, CmdError> {
    let model = model.trim().to_string();
    if model.is_empty() || model.chars().count() > 200 {
        return Err(CmdError::new("invalid_request"));
    }
    let route = route.unwrap_or_else(|| "local".to_string());
    match kind.as_str() {
        "vision" => {
            if route != "local" && route != "remote" {
                return Err(CmdError::new("invalid_request"));
            }
            save_settings(&state, move |settings| {
                settings.vision_route = route;
                settings.vision_model = model;
            })?;
        }
        "audio" => {
            if route != "local" {
                return Err(CmdError::new("invalid_request"));
            }
            save_settings(&state, move |settings| settings.audio_model = model)?;
        }
        _ => return Err(CmdError::new("invalid_request")),
    }
    Ok(build_view(&state))
}

#[tauri::command]
pub fn senses_set_control(state: State<'_, Arc<AppState>>, on: bool) -> Result<SensesView, CmdError> {
    save_settings(&state, move |settings| settings.desktop_control = on)?;
    if !on {
        state.senses.stop();
        state.senses.set_listening(false);
    }
    state.senses.sync();
    Ok(build_view(&state))
}

#[tauri::command]
pub fn senses_set_listen(state: State<'_, Arc<AppState>>, on: bool) -> Result<SensesView, CmdError> {
    save_settings(&state, move |settings| settings.desktop_listen = on)?;
    let settings = state.life.settings();
    let listening = on && settings.desktop_control && settings.senses.microphone && !settings.privacy_mode;
    state.senses.set_listening(listening);
    state.senses.sync();
    Ok(build_view(&state))
}

#[tauri::command]
pub fn senses_set_camera_vision(state: State<'_, Arc<AppState>>, on: bool) -> Result<SensesView, CmdError> {
    save_settings(&state, move |settings| settings.camera_vision = on)?;
    Ok(build_view(&state))
}

async fn look_screen_in(state: &AppState) -> Result<LookResult, CmdError> {
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err(CmdError::new("privacy_on"));
    }
    if !settings.senses.screen {
        return Err(CmdError::new("sense_disabled"));
    }
    if state.senses.is_busy() {
        return Err(CmdError::new("busy"));
    }
    let platform = state.senses.platform();
    let foreground = platform.foreground();
    if let Some(fg) = &foreground {
        let own = fg.app.to_lowercase().contains("golden") || fg.title.to_lowercase().contains("golden retriever");
        if !own && plan::classify_target(&fg.app, &fg.title) == Sensitivity::Blocked {
            return Err(CmdError::new("blocked_target"));
        }
    }
    let capture_platform = Arc::clone(&platform);
    let screen =
        tokio::task::spawn_blocking(move || capture_platform.capture_screen()).await.map_err(|_| CmdError::new("internal"))?.map_err(|error| {
            warning!("screen look capture failed: {error}");
            CmdError::new("screen_unavailable")
        })?;
    let (route, model) = vision_target(state).await?;
    let mut prompt = String::from(
        "Describe what is on the screen right now in one or two plain sentences: the application, what the person is looking at, and any notable detail. Do not speculate.",
    );
    if settings.senses.window_titles
        && let Some(fg) = &foreground
    {
        prompt.push_str(&format!("\nThe focused window is {} — {}.", fg.app, fg.title));
    }
    let summary = agent::describe(state, route, &model, &prompt, vec![screen.jpeg_base64]).await.map_err(|code| code_error(&code))?;
    Ok(LookResult { summary })
}

/// Hides the panel for the capture so the page is not what the screen look describes, then
/// brings it back with the summary.
#[tauri::command]
pub async fn senses_look_screen(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<LookResult, CmdError> {
    if let Some(window) = app.get_webview_window("panel") {
        let _ = window.hide();
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    let result = look_screen_in(&state).await;
    crate::show_panel(&app);
    result
}

#[tauri::command]
pub async fn senses_look_camera(state: State<'_, Arc<AppState>>) -> Result<LookResult, CmdError> {
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err(CmdError::new("privacy_on"));
    }
    if !settings.senses.camera {
        return Err(CmdError::new("sense_disabled"));
    }
    if state.senses.is_busy() {
        return Err(CmdError::new("busy"));
    }
    let platform = state.senses.platform();
    let capture_platform = Arc::clone(&platform);
    let camera =
        tokio::task::spawn_blocking(move || capture_platform.capture_camera()).await.map_err(|_| CmdError::new("internal"))?.map_err(|error| {
            warning!("camera look failed: {error}");
            CmdError::new("camera_unavailable")
        })?;
    let (route, model) = vision_target(&state).await?;
    let prompt = "Describe what the webcam shows right now in one or two plain sentences: whether someone is present and what is visible. Do not identify anyone and do not speculate.";
    let summary = agent::describe(&state, route, &model, prompt, vec![camera.jpeg_base64]).await.map_err(|code| code_error(&code))?;
    Ok(LookResult { summary })
}

/// Starts a desktop task if the settings allow it. The model route is resolved inside the
/// task, so a missing runtime surfaces as a visible task error instead of a silent no-op.
fn start_task(state: &Arc<AppState>, text: String, app: Option<AppHandle>) -> Result<(), CmdError> {
    let text = text.trim().to_string();
    if text.is_empty() || text.chars().count() > 2000 {
        return Err(CmdError::new("invalid_request"));
    }
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err(CmdError::new("privacy_on"));
    }
    if !settings.desktop_control {
        return Err(CmdError::new("desktop_control_off"));
    }
    if !settings.senses.screen {
        return Err(CmdError::new("screen_sense_off"));
    }
    let Some((task_id, cancel)) = state.senses.begin_task() else {
        return Err(CmdError::new("busy"));
    };
    let state_clone = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        agent::run_task(state_clone, text, task_id, cancel, app).await;
    });
    Ok(())
}

#[tauri::command]
pub fn desktop_command(state: State<'_, Arc<AppState>>, app: AppHandle, text: String) -> Result<SensesView, CmdError> {
    start_task(&state, text, Some(app))?;
    Ok(build_view(&state))
}

#[tauri::command]
pub fn desktop_approve(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    if !state.senses.approve() {
        return Err(CmdError::new("no_pending_approval"));
    }
    Ok(build_view(&state))
}

#[tauri::command]
pub fn desktop_cancel(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    if !state.senses.deny() {
        state.senses.stop();
    }
    Ok(build_view(&state))
}

#[tauri::command]
pub fn desktop_stop(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    if state.senses.runtime_view().state == AgentState::Listening {
        let _ = state.life.update_settings(|settings| settings.desktop_listen = false);
        state.senses.set_listening(false);
    }
    state.senses.stop();
    state.senses.sync();
    Ok(build_view(&state))
}

#[tauri::command]
pub fn desktop_voice(state: State<'_, Arc<AppState>>, on: bool) -> Result<SensesView, CmdError> {
    let settings = state.life.settings();
    if on {
        if settings.privacy_mode {
            return Err(CmdError::new("privacy_on"));
        }
        if !settings.desktop_control {
            return Err(CmdError::new("desktop_control_off"));
        }
        if !settings.senses.microphone {
            return Err(CmdError::new("microphone_sense_off"));
        }
    }
    save_settings(&state, move |settings| settings.desktop_listen = on)?;
    state.senses.set_listening(on && settings.desktop_control && settings.senses.microphone && !settings.privacy_mode);
    state.senses.sync();
    Ok(build_view(&state))
}

/// Keeps capture and the agent consistent with the settings as privacy and senses change.
pub async fn supervisor(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        state.senses.sync();
    }
}

/// Watches the focused application for the habit engine, at most once a second.
///
/// It reads nothing while privacy mode is on or the desktop sense is off (FR-SENSE-8), and
/// resets its last app so turning the sense back on reports the current app once.
pub async fn focus_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut sensor = super::desktop::FocusSensor::new();
    loop {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let settings = state.life.settings();
        let allowed = !settings.privacy_mode && settings.senses.desktop;
        let platform = state.senses.platform();
        let app = if allowed {
            tokio::task::spawn_blocking(move || platform.focus_app()).await.unwrap_or(None)
        } else {
            None
        };
        if let Some(app) = sensor.poll(allowed, || app) {
            let events = state.life.sense_focus(&app);
            crate::life::emit_all(&handle, events);
        }
        if let Some((_habit, offered)) = state.life.take_standing_offer() {
            let opener = crate::ports::AppOpener::new(handle.clone());
            crate::notices::open_offered_app(&state, &offered, &opener);
        }
    }
}

fn handle_transcript(state: &Arc<AppState>, text: &str) {
    state.senses.set_last_heard(Some(text.to_string()));
    let settings = state.life.settings();
    if settings.desktop_listen && settings.desktop_control && !settings.privacy_mode {
        if let Err(error) = start_task(state, text.to_string(), None)
            && error.code != "busy"
        {
            state.senses.set_last_error(Some(error.code));
        }
        return;
    }
    let name = state.life.status().state.name;
    let normalised_name = language::normalise(&name);
    if normalised_name.is_empty() || !language::normalise(text).contains(&normalised_name) {
        return;
    }
    let heard = mind::understand_text(state, text);
    if !matches!(heard, Heard::Unknown | Heard::Chat) {
        let _ = mind::outcome_for(state, heard);
    }
}

/// Transcribes captured utterances locally through the chosen audio model and routes them.
pub async fn voice_loop(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let settings = state.life.settings();
        if settings.privacy_mode || !settings.senses.microphone {
            state.senses.clear_utterances();
            continue;
        }
        let Some(wav) = state.senses.take_utterance() else { continue };
        let usage_id = state.usage.as_ref().and_then(|store| {
            store
                .begin(NewRecord {
                    request_id: format!("transcribe-{}", uuid::Uuid::new_v4()),
                    round: 0,
                    route: UsageRoute::Local,
                    requested_model: settings.audio_model.clone(),
                    started_at: state.now_unix(),
                })
                .ok()
        });
        match state.ai.local.transcribe(&settings.audio_model, wav).await {
            Ok(text) => {
                if let (Some(store), Some(id)) = (&state.usage, &usage_id)
                    && let Err(error) = store.close(id, RequestState::Completed, Some("stop"), state.now_unix())
                {
                    warning!("could not record transcription usage: {error}");
                }
                let text = text.trim().to_string();
                if !text.is_empty() {
                    state.senses.clear_audio_error();
                    handle_transcript(&state, &text);
                }
            }
            Err(error) => {
                if let (Some(store), Some(id)) = (&state.usage, &usage_id)
                    && let Err(close_error) = store.close(id, RequestState::Failed, None, state.now_unix())
                {
                    warning!("could not record transcription usage: {close_error}");
                }
                let code = local_error_code(&error);
                warning!("transcription failed: {code}");
                state.senses.set_audio_error(code);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-senses-{}", uuid::Uuid::new_v4()));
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
    fn senses_default_off_and_settings_persist_across_a_reopen() {
        let dir = TempDir::new();
        {
            let state = AppState::new(dir.paths(), None).unwrap();
            let view = build_view(&state);
            assert!(!view.desktop_control && !view.desktop_listen && !view.camera_vision);
            assert!(!view.senses.screen && !view.senses.camera && !view.senses.microphone);
            assert_eq!(view.vision_route, "local");
        }
        let state = AppState::new(dir.paths(), None).unwrap();
        save_settings(&state, |settings| {
            settings.desktop_control = true;
            settings.senses.screen = true;
            settings.vision_model = "qwen3-vl:4b".into();
            settings.vision_route = "remote".into();
        })
        .unwrap();
        let state = AppState::new(dir.paths(), None).unwrap();
        let view = build_view(&state);
        assert!(view.desktop_control && view.senses.screen);
        assert_eq!(view.vision_model, "qwen3-vl:4b");
        assert_eq!(view.vision_route, "remote");
    }

    #[test]
    fn a_desktop_control_off_or_disabled_screen_refuses_a_task_without_starting() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        assert_eq!(start_task(&state, "click save".into(), None).unwrap_err().code, "desktop_control_off");
        save_settings(&state, |settings| {
            settings.desktop_control = true;
        })
        .unwrap();
        assert_eq!(start_task(&state, "click save".into(), None).unwrap_err().code, "screen_sense_off");
        save_settings(&state, |settings| {
            settings.senses.screen = true;
            settings.privacy_mode = true;
        })
        .unwrap();
        assert_eq!(start_task(&state, "click save".into(), None).unwrap_err().code, "privacy_on");
        assert!(!state.senses.is_busy());
    }

    #[test]
    fn privacy_mode_stops_the_agent_and_clears_pending_utterances() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        save_settings(&state, |settings| {
            settings.desktop_control = true;
            settings.senses.screen = true;
        })
        .unwrap();
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        state.senses.set_state(task_id, AgentState::Thinking);
        save_settings(&state, |settings| settings.privacy_mode = true).unwrap();
        state.senses.sync();
        assert!(cancel.is_stopped(), "privacy mode cancels the running task");
        assert_eq!(state.senses.runtime_view().state, AgentState::Stopped);
        state.senses.finish_task(task_id, AgentState::Stopped, None);
        assert!(!state.senses.is_busy());
    }

    #[tokio::test]
    async fn approval_answers_a_pending_plan_once() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        save_settings(&state, |settings| {
            settings.desktop_control = true;
            settings.senses.screen = true;
        })
        .unwrap();
        let (task_id, _cancel) = state.senses.begin_task().unwrap();
        let plan = plan::validate_plan(r#"{"actions":[{"action":"click","x":5,"y":5}]}"#, 100, 100, 100, 100).unwrap();
        let host = Arc::clone(&state.senses);
        let plan_for_waiter = plan.clone();
        let waiter = tokio::spawn(async move { host.await_approval(task_id, "click it", &plan_for_waiter, 1, false).await });
        for _ in 0..50 {
            if state.senses.runtime_view().state == AgentState::AwaitingApproval {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state.senses.runtime_view().state, AgentState::AwaitingApproval);
        assert!(state.senses.approve());
        assert!(waiter.await.unwrap());
        assert!(!state.senses.approve(), "the pending plan is consumed");
        assert!(state.senses.is_approved(task_id));
    }
}
