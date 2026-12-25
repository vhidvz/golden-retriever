//! The Senses page's commands, the voice transcription loop and the background supervisor.

use super::accessibility;
use super::agent;
use super::glance::{GlanceDecision, GlanceScheduler};
use super::plan::{self, Sensitivity};
use super::system::SystemSensor;
use super::{AgentState, FocusedControlView, ModelChoice, SensesView, SystemView};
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
        "spending_ceiling" => "spending_ceiling",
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
            // Ask the runtime about every local model at once; asking one by one made the
            // first Senses visit wait several seconds on a machine with many models.
            let names: Vec<String> = models::cached_local_models(state).into_iter().map(|model| model.name).collect();
            let local = state.ai.local();
            let answers = futures_util::future::join_all(names.into_iter().map(|name| {
                let local = local.clone();
                async move {
                    let capabilities = local.capabilities(&name).await.unwrap_or_default();
                    (name, capabilities)
                }
            }))
            .await;
            map.extend(answers);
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
    let accessibility_on = !settings.privacy_mode && settings.senses.desktop && settings.senses.accessibility;
    let context_on = !settings.privacy_mode && settings.senses.desktop && settings.senses.context;
    let signals = build_signals_view(state, &settings, accessibility_on);
    SensesView {
        senses: settings.senses.clone(),
        system: SystemView::from(&state.senses.system_reading()),
        last_glance: state.life.last_glance(),
        presence: state.senses.presence(),
        focused_control: if accessibility_on { state.senses.focused_control() } else { None },
        context_note: if context_on { state.life.last_context() } else { None },
        privacy: settings.privacy_mode,
        desktop_control: settings.desktop_control,
        desktop_listen: settings.desktop_listen,
        pet_talk: state.senses.pet_talk_open(),
        pet_talk_reply: state.senses.pet_talk_reply(),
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
        rewind: state.senses.rewind_view(),
        signals,
        audio_level: runtime.audio_level,
        audio_active: runtime.audio_active,
        audio_error: runtime.audio_error,
        capabilities: caps,
        vision_models,
        audio_models,
    }
}

fn build_signals_view(state: &AppState, settings: &buddy_core::Settings, accessibility_on: bool) -> super::signals::SignalsView {
    let desktop_on = !settings.privacy_mode && settings.senses.desktop;
    let mut availability = state.senses.signal_availability();
    availability.accessibility_activation = state.senses.hardware_caps(false).accessibility;
    // The sources without an honest listener on this build stay false.
    availability.shortcuts = false;
    availability.menu = false;
    availability.file_ops = false;
    availability.notifications = false;
    availability.overview = false;
    let learned = state
        .life
        .signal_learned()
        .into_iter()
        .map(|shape| {
            let auto_run = state.life.signal_may_auto_run(&shape.key);
            super::signals::SignalShapeView::from_core(&shape, auto_run)
        })
        .collect();
    let answers = state
        .life
        .signal_answers()
        .into_iter()
        .map(|answer| {
            let auto_run = state.life.signal_may_auto_run(&answer.key);
            super::signals::SignalAnswerView::from_core(&answer, auto_run)
        })
        .collect();
    super::signals::SignalsView { desktop_on, accessibility_on, availability, learned, answers }
}

async fn vision_target(state: &AppState) -> Result<(Route, String), CmdError> {
    models::ensure_refreshed(state).await;
    let settings = state.life.settings();
    let route_name = if settings.vision_route == "remote" { "remote" } else { "local" };
    let (route, _) = models::plan_for(state, route_name, &settings.vision_model)?;
    Ok((route, settings.vision_model.clone()))
}

/// Installs the small GNOME Shell extension or KWin script that forwards only the focused
/// application name and pid over the session bus; the helper never sends titles or contents.
#[tauri::command]
pub fn senses_focus_helper_install(kind: String) -> Result<String, CmdError> {
    super::capture::install_focus_helper(&kind).map_err(CmdError::new)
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
    if !on && (source == "context" || source == "desktop") {
        state.life.clear_context_note();
    }
    if !on && (source == "accessibility" || source == "desktop") {
        state.senses.clear_focused_control();
        state.senses.reset_activation();
    }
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

/// Forgets the screen glance and the typing note now; privacy mode does the same.
#[tauri::command]
pub fn senses_clear_observations(state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    state.life.clear_observations();
    state.senses.reset_activation();
    Ok(build_view(&state))
}

/// Takes a standing answer or "never" off a learned signal shape (OQ-32). The shape and its
/// counts stay; only the automatic-run eligibility goes away.
#[tauri::command]
pub fn senses_signal_revoke(state: State<'_, Arc<AppState>>, key: String) -> Result<SensesView, CmdError> {
    if key.is_empty() || key.chars().count() > 4096 {
        return Err(CmdError::new("invalid_request"));
    }
    state.life.revoke_signal_answer(&key);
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
        && settings.senses.desktop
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

/// Opens or cancels the pet-to-talk window from the Senses page (D-064). A refusal is the
/// error code the page words in one line.
#[tauri::command]
pub fn pet_talk_toggle(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<SensesView, CmdError> {
    crate::pet_talk::open_or_cancel(&state, &app).map_err(CmdError::new)?;
    Ok(build_view(&state))
}

/// Rewinds the last desktop task: restores typed fields whose old value was known, brings
/// the previous window back, and takes back a skill change made during the task (D-069).
#[tauri::command]
pub async fn desktop_rewind(state: State<'_, Arc<AppState>>) -> Result<super::rewind::RewindResultView, CmdError> {
    let state_arc = Arc::clone(&state);
    tokio::task::spawn_blocking(move || super::rewind::run(&state_arc)).await.map_err(|_| CmdError::new("internal"))?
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

/// Watches the focused accessible control and the focused editable text for the context
/// sense (FR-SENSE-6/8). Nothing is read while privacy is on or the desktop sense is off; the
/// context also needs its own switch and is cleared when it or the accessibility sense is off.
/// Only the semantic note (app, kind, word and character counts) reaches the simulation; the
/// text itself stays in this loop's memory for one comparison and is dropped.
pub async fn accessibility_loop(state: Arc<AppState>) {
    let mut last_note: Option<u64> = None;
    loop {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        accessibility_tick(&state, &mut last_note).await;
    }
}

/// One sample of the accessibility/context loop, split out so a test can drive it once.
async fn accessibility_tick(state: &Arc<AppState>, last_note: &mut Option<u64>) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let settings = state.life.settings();
    let allowed = !settings.privacy_mode && settings.senses.desktop;
    let want_focus = allowed && settings.senses.accessibility;
    let want_context = allowed && settings.senses.context;
    if !want_focus && !want_context {
        state.senses.clear_focused_control();
        state.senses.reset_activation();
        state.life.clear_context_note();
        state.watch.lock().unwrap_or_else(|p| p.into_inner()).reset();
        *last_note = None;
        return;
    }
    let platform = state.senses.platform();
    let gate = Arc::clone(state);
    let sample = tokio::task::spawn_blocking(move || {
        let check = move || -> Result<(), &'static str> {
            let current = gate.life.settings();
            if current.privacy_mode {
                Err("privacy_on")
            } else if !current.senses.desktop {
                Err("desktop_sense_off")
            } else {
                Ok(())
            }
        };
        let app = platform.focus_app();
        // Only the context sense asks the adapter to read the field's text.
        let control = platform.focused_control(want_context, &check);
        (app, control)
    })
    .await;
    let (app, control_result) = match sample {
        Ok(pair) => pair,
        Err(_) => (None, Err("accessibility_unavailable")),
    };
    let blocked = matches!(control_result, Err("blocked_target"));
    let control = control_result.as_ref().ok().and_then(|control| control.as_ref());
    // Watching routine shapes (D-066): semantic app switches and edited allowed fields. It
    // needs both the accessibility and the typing context senses; a field's text is read only
    // while the context sense is on, and is hashed and dropped in the tracker. A refused
    // window feeds nothing.
    if want_focus && want_context {
        let now = crate::life::now();
        let finished = {
            let mut tracker = state.watch.lock().unwrap_or_else(|p| p.into_inner());
            tracker.sample(crate::watch::Sample {
                app: if blocked { None } else { app.as_deref() },
                control: if blocked { None } else { control },
                now,
            })
        };
        for shape in finished {
            state.life.learn_workflow_shape(shape);
        }
    } else {
        state.watch.lock().unwrap_or_else(|p| p.into_inner()).reset();
    }
    let Some(control) = control else {
        state.senses.clear_focused_control();
        state.senses.reset_activation();
        state.life.clear_context_note();
        *last_note = None;
        return;
    };
    if want_focus {
        if let Some(step) = state.senses.observe_activation(Some(control)) {
            state.life.observe_signal(step);
        }
        state.senses.set_focused_control(Some(FocusedControlView {
            app: control.app.clone(),
            role: control.role.clone(),
            name: control.name.clone(),
        }));
    } else {
        state.senses.clear_focused_control();
        state.senses.reset_activation();
    }
    if want_context && let Some((kind, words, chars)) = accessibility::context_sample(control) {
        let mut hasher = DefaultHasher::new();
        control.app.hash(&mut hasher);
        control.name.hash(&mut hasher);
        control.text.as_deref().unwrap_or("").hash(&mut hasher);
        let digest = hasher.finish();
        if *last_note != Some(digest) {
            state.life.sense_typing(&control.app, kind, words, chars);
            *last_note = Some(digest);
        }
    } else {
        state.life.clear_context_note();
        *last_note = None;
    }
}

/// What one pointer signal tick produced.
pub(crate) enum SignalsTick {
    /// Privacy is on or the desktop sense is off: nothing was read and the live buffer was cleared.
    Off,
    /// The desktop sense is on but this session has no pointer source; the signal is unavailable.
    Unavailable,
    /// A sample was read; the events are for the renderer (usually empty).
    Sampled(Vec<crate::life::RendererEvent>),
}

/// One tick of the pointer/click signal listener: reads only while the desktop sense is on and
/// privacy is off, turns a newly pressed button into a coarse click step and never keeps
/// coordinates or a click history. Split out so tests drive fake platforms without a display.
pub(crate) async fn signals_tick(state: &Arc<AppState>, sensor: &mut super::signals::ClickSensor) -> SignalsTick {
    let settings = state.life.settings();
    if settings.privacy_mode || !settings.senses.desktop {
        sensor.reset();
        state.senses.set_pointer_click_available(false);
        state.life.pause_signals();
        return SignalsTick::Off;
    }
    let platform = state.senses.platform();
    let sample = tokio::task::spawn_blocking(move || platform.pointer_sample()).await.ok().flatten();
    let Some(sample) = sample else {
        sensor.reset();
        state.senses.set_pointer_click_available(false);
        return SignalsTick::Unavailable;
    };
    state.senses.set_pointer_click_available(true);
    match sensor.observe(&sample) {
        Some(step) => SignalsTick::Sampled(state.life.observe_signal(step)),
        None => SignalsTick::Sampled(Vec::new()),
    }
}

/// Polls the pointer for coarse clicks while the desktop sense is on and privacy is off.
/// Linux X11/XWayland reads QueryPointer on the root window; a session with no source reports
/// the signal unavailable once instead of guessing. Accessibility activations are fed from the
/// existing AT-SPI sample in [`accessibility_tick`].
pub async fn signals_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut sensor = super::signals::ClickSensor::new();
    let mut warned_unavailable = false;
    loop {
        tokio::time::sleep(Duration::from_millis(120)).await;
        match signals_tick(&state, &mut sensor).await {
            SignalsTick::Off => warned_unavailable = false,
            SignalsTick::Unavailable => {
                if !warned_unavailable {
                    warning!("pointer and click signals are unavailable on this session");
                    warned_unavailable = true;
                }
            }
            SignalsTick::Sampled(events) => {
                warned_unavailable = false;
                crate::life::emit_all(&handle, events);
            }
        }
    }
}

/// Keeps capture and the agent consistent with the settings as privacy and senses change.
pub async fn supervisor(state: Arc<AppState>, handle: AppHandle) {
    let mut pet_talk_was_open = false;
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let settings = state.life.settings();
        if settings.privacy_mode || !settings.senses.desktop {
            state.workflows.stop();
        }
        state.senses.sync();
        // A window closed by privacy, quiet, the microphone switch or a timeout clears the
        // overlay's listening cue too (D-064).
        let pet_talk_open = state.senses.pet_talk_open();
        if pet_talk_was_open && !pet_talk_open {
            crate::life::pet_talk_listening(&handle, 0.0);
        }
        pet_talk_was_open = pet_talk_open;
    }
}

/// Watches the focused application for the habit engine, at most once a second.
///
/// It reads nothing while privacy mode is on or the desktop sense is off (FR-SENSE-8), and
/// resets its last app so turning the sense back on reports the current app once.
pub async fn focus_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut sensor = super::desktop::FocusSensor::new();
    let mut last_fullscreen: Option<bool> = None;
    loop {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let settings = state.life.settings();
        let allowed = !settings.privacy_mode && settings.senses.desktop;
        let accessibility_fallback = settings.senses.accessibility && !settings.privacy_mode;
        let (app, fullscreen) = if allowed {
            let platform = state.senses.platform();
            tokio::task::spawn_blocking(move || {
                let app = platform.focus_app().or_else(|| if accessibility_fallback { super::accessibility::focused_app() } else { None });
                (app, platform.fullscreen())
            })
            .await
            .unwrap_or((None, None))
        } else {
            last_fullscreen = None;
            (None, None)
        };
        if let Some(app) = sensor.poll(allowed, || app) {
            let events = state.life.sense_focus(&app);
            crate::life::emit_all(&handle, events);
        }
        if let Some(on) = fullscreen
            && last_fullscreen != Some(on)
        {
            last_fullscreen = Some(on);
            crate::life::emit_all(&handle, state.life.sense_fullscreen(on));
        }
        if allowed && let Some((_habit, offered)) = state.life.take_standing_offer() {
            let opener = crate::ports::AppOpener::new(handle.clone());
            crate::notices::open_offered_app(&state, &offered, &opener);
        }
    }
}

fn handle_transcript(state: &Arc<AppState>, text: &str, seq: u64, handle: &AppHandle) {
    state.senses.set_last_heard(Some(text.to_string()));
    if let Some(generation) = state.senses.take_pet_talk(seq) {
        // Pet to talk (D-064): this utterance is addressed to him without his name. The cue
        // ends now; his own vocabulary answers first and a local interpreter handles the
        // rest, off the loop.
        crate::life::pet_talk_listening(handle, 0.0);
        let state = Arc::clone(state);
        let text = text.to_string();
        let handle = handle.clone();
        tauri::async_runtime::spawn(async move {
            let opener = crate::ports::AppOpener::new(handle);
            crate::pet_talk::handle_utterance(&state, &text, &opener, generation).await;
        });
        return;
    }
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
pub async fn voice_loop(state: Arc<AppState>, handle: AppHandle) {
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let settings = state.life.settings();
        if settings.privacy_mode || !settings.senses.microphone {
            state.senses.clear_utterances();
            continue;
        }
        let Some((seq, wav)) = state.senses.take_utterance() else { continue };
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
        match state.ai.local().transcribe(&settings.audio_model, wav).await {
            Ok(text) => {
                if let (Some(store), Some(id)) = (&state.usage, &usage_id)
                    && let Err(error) = store.close(id, RequestState::Completed, Some("stop"), state.now_unix())
                {
                    warning!("could not record transcription usage: {error}");
                }
                let text = text.trim().to_string();
                if !text.is_empty() {
                    state.senses.clear_audio_error();
                    handle_transcript(&state, &text, seq, &handle);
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
                if state.senses.take_pet_talk(seq).is_some() {
                    // The person asked to talk and the capture or model failed: the cue
                    // ends and one plain line joins the Senses page's own error.
                    crate::life::pet_talk_listening(&handle, 0.0);
                    state.life.notice_error(code);
                }
            }
        }
    }
}

/// The system sense: once a second while enabled, read idle time, lock state and load and
/// hand the changes to the simulation. While privacy is on or the sense is off nothing is
/// read and the last reading is cleared (FR-SENSE-8).
pub async fn system_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut sensor = SystemSensor::new();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let settings = state.life.settings();
        let allowed = !settings.privacy_mode && settings.senses.system;
        if !allowed {
            sensor.reset();
            state.senses.clear_system_reading();
            continue;
        }
        let platform = state.senses.platform();
        let reading = tokio::task::spawn_blocking(move || platform.system_reading()).await.unwrap_or_default();
        state.senses.set_system_reading(reading.clone());
        let stimuli = sensor.poll(&reading);
        if !stimuli.is_empty() {
            let events = state.life.sense_system(stimuli);
            crate::life::emit_all(&handle, events);
        }
    }
}

/// Movement-only camera presence (FR-SENSE-4): while the camera sense is on and privacy is
/// off, read a coarse luminance grid every two seconds, compare it in memory, and hand only a
/// presence change to the simulation. The camera is closed between samples and no frame is
/// stored, sent or shown. Switching the sense off or privacy on resets the detector.
pub async fn presence_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut detector = super::presence::MotionPresence::new();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let settings = state.life.settings();
        if settings.privacy_mode || !settings.senses.camera {
            detector.reset();
            state.senses.set_presence(None);
            continue;
        }
        let platform = state.senses.platform();
        let grid = tokio::task::spawn_blocking(move || platform.presence_grid()).await.unwrap_or_else(|_| Err("camera task failed".into()));
        match grid {
            Ok(grid) => {
                let now = crate::life::now();
                let change = detector.sample(&grid, now);
                state.senses.set_presence(Some(detector.present()));
                if let Some(here) = change {
                    let events = state.life.sense_presence(here);
                    crate::life::emit_all(&handle, events);
                }
            }
            Err(_) => {
                detector.reset();
                state.senses.set_presence(None);
            }
        }
    }
}

/// Takes one automatic glance through the free local vision model and hands its summary to
/// the simulation. The frame is dropped after the model call; nothing is stored. Returns the
/// summary and the renderer events, or why the glance was skipped.
pub(crate) async fn glance_capture(state: &Arc<AppState>) -> Result<Option<(String, Vec<crate::life::RendererEvent>)>, &'static str> {
    let settings = state.life.settings();
    if settings.privacy_mode || !settings.senses.screen || !settings.senses.glances {
        return Err("off");
    }
    // Background glances are local-only: they never spend credit or a pass on the person's behalf.
    if settings.vision_route != "local" {
        return Err("local_only");
    }
    let platform = state.senses.platform();
    let screen = tokio::task::spawn_blocking(move || platform.capture_screen()).await.map_err(|_| "capture")?.map_err(|error| {
        warning!("glance capture failed: {error}");
        "capture"
    })?;
    let prompt = "In one short sentence, say what application is open and what the person seems to be doing. Do not include names, addresses, messages, passwords or any other personal details. Do not speculate.";
    // Privacy or a sense switch turning off during the model call stops the request at once.
    let cancel = Arc::new(tokio::sync::Notify::new());
    let watch_state = Arc::clone(state);
    let watch_cancel = Arc::clone(&cancel);
    let watcher = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let current = watch_state.life.settings();
            if current.privacy_mode || !current.senses.screen || !current.senses.glances {
                watch_cancel.notify_waiters();
                watch_cancel.notify_one();
                break;
            }
        }
    });
    let described = agent::describe_with_cancel(state, Route::Local, &settings.vision_model, prompt, vec![screen.jpeg_base64], cancel).await;
    watcher.abort();
    let summary = match described {
        Ok(text) => text,
        Err(code) => {
            let current = state.life.settings();
            if current.privacy_mode || !current.senses.screen || !current.senses.glances {
                return Err("off");
            }
            warning!("glance model failed: {code}");
            return Err("model");
        }
    };
    let summary: String = summary.trim().chars().take(500).collect();
    if summary.is_empty() {
        return Ok(None);
    }
    // The switches could have changed while the model answered; privacy wins.
    let settings = state.life.settings();
    if settings.privacy_mode || !settings.senses.screen || !settings.senses.glances {
        return Err("off");
    }
    let events = state.life.sense_glance(&summary);
    Ok(Some((summary, events)))
}

/// The automatic glance loop: five minutes after the sense is enabled, then at most one every
/// twenty minutes, skipped while away or ducked (FR-SENSE-3).
pub async fn glance_loop(state: Arc<AppState>, handle: AppHandle) {
    let mut schedule = GlanceScheduler::new();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let settings = state.life.settings();
        let enabled = !settings.privacy_mode && settings.senses.screen && settings.senses.glances;
        let status = state.life.status();
        let active = status.state.user_here && !status.state.ducked;
        if let GlanceDecision::Capture = schedule.poll(state.mono(), enabled, active) {
            match glance_capture(&state).await {
                Ok(Some((_summary, events))) => crate::life::emit_all(&handle, events),
                Ok(None) | Err("off") | Err("local_only") => {}
                Err(code) => crate::log::info!("automatic glance skipped: {code}"),
            }
        }
    }
}

/// A test-only view reader so the rewind tests can inspect the Senses view without a Tauri
/// handle.
#[cfg(test)]
pub(crate) fn senses_view_for_test(state: &AppState) -> SensesView {
    build_view(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::ports::FakeClock;
    use crate::senses::Platform;
    use crate::senses::capture::{CameraFrame, Foreground, ScreenFrame};
    use crate::senses::plan::DesktopAction;
    use crate::senses::system::SystemReading;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;

    struct GlancePlatform;

    impl Platform for GlancePlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Ok(ScreenFrame { jpeg_base64: "AAAA".into(), image_width: 100, image_height: 100, screen_width: 100, screen_height: 100 })
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("no camera".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            None
        }
        fn execute(&self, _action: &DesktopAction, _cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            Ok(())
        }
        fn release(&self) {}
        fn screen_available(&self) -> bool {
            true
        }
        fn camera_available(&self) -> bool {
            false
        }
    }

    struct AccessibilityPlatform {
        control: std::sync::Mutex<Option<crate::senses::accessibility::AccessibleControl>>,
        reads: std::sync::atomic::AtomicUsize,
        text_reads: std::sync::atomic::AtomicUsize,
    }

    impl AccessibilityPlatform {
        fn new(text: &str) -> Arc<AccessibilityPlatform> {
            Arc::new(AccessibilityPlatform {
                control: std::sync::Mutex::new(Some(crate::senses::accessibility::AccessibleControl {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "text".into(),
                    name: "Title".into(),
                    editable: true,
                    secure: false,
                    text: Some(text.into()),
                })),
                reads: std::sync::atomic::AtomicUsize::new(0),
                text_reads: std::sync::atomic::AtomicUsize::new(0),
            })
        }
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn text_reads(&self) -> usize {
            self.text_reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl Platform for AccessibilityPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            Some(Foreground { app: "editor".into(), title: "Notes".into() })
        }
        fn focus_app(&self) -> Option<String> {
            Some("editor".into())
        }
        fn execute(&self, _action: &DesktopAction, _cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            Ok(())
        }
        fn release(&self) {}
        fn screen_available(&self) -> bool {
            false
        }
        fn camera_available(&self) -> bool {
            false
        }
        fn accessibility_available(&self) -> bool {
            true
        }
        fn focused_control(
            &self,
            read_text: bool,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<Option<crate::senses::accessibility::AccessibleControl>, &'static str> {
            check()?;
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let control = self.control.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if read_text {
                if control.is_some() {
                    self.text_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                Ok(control)
            } else {
                Ok(control.map(|mut control| {
                    control.text = None;
                    control
                }))
            }
        }
    }

    fn glance_reply(content: &str) -> Reply {
        let escaped = content.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        let first = format!("{{\"message\":{{\"role\":\"assistant\",\"content\":\"{escaped}\"}},\"done\":false}}\n");
        let last = "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n";
        Reply::stream("application/x-ndjson", &[first.as_str(), last])
    }

    #[tokio::test]
    async fn an_automatic_glance_uses_the_local_model_and_keeps_only_the_summary() {
        let dir = TempDir::new();
        let stub = Stub::start(vec![glance_reply("A browser is open.")]).await;
        let state = Arc::new(
            AppState::with_ai(dir.paths(), None, crate::models::Ai::with_local_url(&stub.base), Arc::new(FakeClock::new(1_700_000_000, 0.0)))
                .unwrap(),
        );
        save_settings(&state, |settings| {
            settings.senses.screen = true;
            settings.senses.glances = true;
            settings.vision_route = "local".into();
            settings.vision_model = "gemma4:e4b".into();
        })
        .unwrap();
        state.senses.set_platform(Arc::new(GlancePlatform));

        let (summary, events) = glance_capture(&state).await.expect("a glance").expect("a summary");
        assert_eq!(summary, "A browser is open.");
        assert!(!events.is_empty(), "the summary makes him look up");
        assert_eq!(build_view(&state).last_glance.as_deref(), Some("A browser is open."));
        let requests = stub.requests();
        assert_eq!(requests.len(), 1, "one local vision request");
        assert!(requests[0].body_text().contains("AAAA"), "the frame reaches the local model as an image");
        assert_eq!(state.senses.runtime_view().last_error, None);

        // The remote route is never used for a background glance: no spending without a person's action.
        save_settings(&state, |settings| settings.vision_route = "remote".into()).unwrap();
        assert_eq!(glance_capture(&state).await.unwrap_err(), "local_only");
        // Privacy refuses before any capture or model call.
        save_settings(&state, |settings| settings.privacy_mode = true).unwrap();
        assert_eq!(glance_capture(&state).await.unwrap_err(), "off");
    }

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

    #[test]
    fn the_senses_view_reports_pet_talk_and_privacy_clears_it() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        save_settings(&state, |settings| settings.senses.microphone = true).unwrap();
        state.senses.open_pet_talk(crate::senses::PET_TALK_WINDOW);
        state.senses.set_pet_talk_reply(Some("An answer".into()));
        let view = build_view(&state);
        assert!(view.pet_talk);
        assert_eq!(view.pet_talk_reply.as_deref(), Some("An answer"));

        save_settings(&state, |settings| settings.privacy_mode = true).unwrap();
        state.senses.sync();
        let view = build_view(&state);
        assert!(!view.pet_talk, "privacy closes the window");
        assert_eq!(view.pet_talk_reply, None, "privacy clears the answer from memory");
    }

    #[test]
    fn the_senses_view_reports_system_and_glance_without_leaking_after_privacy() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        save_settings(&state, |settings| {
            settings.senses.screen = true;
            settings.senses.glances = true;
            settings.senses.system = true;
        })
        .unwrap();
        state.senses.set_system_reading(SystemReading { idle_secs: Some(12.0), locked: Some(false), load: Some(0.42) });
        let events = state.life.sense_glance("a browser is open");
        assert!(!events.is_empty(), "a glance makes him look up");
        let view = build_view(&state);
        assert_eq!(view.system, SystemView { idle_secs: Some(12), locked: Some(false), load_percent: Some(42) });
        assert_eq!(view.last_glance.as_deref(), Some("a browser is open"));

        state.life.apply_for_test(buddy_core::Command::Privacy(true));
        state.senses.sync();
        let view = build_view(&state);
        assert_eq!(view.system, SystemView::default(), "privacy clears the system reading from the view");
        assert_eq!(view.last_glance, None, "privacy clears the glance");
    }

    #[test]
    fn a_glance_without_the_glances_or_screen_switch_is_ignored() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        save_settings(&state, |settings| {
            settings.senses.screen = true;
            settings.senses.glances = false;
        })
        .unwrap();
        assert!(state.life.sense_glance("a browser").is_empty());
        assert_eq!(build_view(&state).last_glance, None);
        save_settings(&state, |settings| {
            settings.senses.screen = false;
            settings.senses.glances = true;
        })
        .unwrap();
        assert!(state.life.sense_glance("a browser").is_empty());
    }

    struct BlockedPlatform;

    impl Platform for BlockedPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            Some(Foreground { app: "gnome-terminal".into(), title: "Terminal".into() })
        }
        fn focus_app(&self) -> Option<String> {
            Some("gnome-terminal".into())
        }
        fn execute(&self, _action: &DesktopAction, _cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            Ok(())
        }
        fn release(&self) {}
        fn screen_available(&self) -> bool {
            false
        }
        fn camera_available(&self) -> bool {
            false
        }
        fn accessibility_available(&self) -> bool {
            true
        }
        fn focused_control(
            &self,
            _read_text: bool,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<Option<crate::senses::accessibility::AccessibleControl>, &'static str> {
            check()?;
            let Some(foreground) = self.foreground() else { return Err("unknown_target") };
            crate::senses::accessibility::guard_target(&foreground.app, &foreground.title)?;
            Err("blocked_target")
        }
    }

    #[tokio::test]
    async fn the_accessibility_tick_feeds_nothing_from_a_refused_window_and_needs_both_senses() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        state.senses.set_platform(Arc::new(BlockedPlatform) as Arc<dyn Platform>);
        save_settings(&state, |settings| {
            settings.senses.accessibility = true;
            settings.senses.context = true;
        })
        .unwrap();
        let mut last_note = None;
        accessibility_tick(&state, &mut last_note).await;
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.watch.lock().unwrap_or_else(|p| p.into_inner()).pending_len(), 0, "a terminal feeds nothing");
        // With the context sense off, allowed typing is not watched either.
        let platform = AccessibilityPlatform::new("");
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        save_settings(&state, |settings| settings.senses.context = false).unwrap();
        accessibility_tick(&state, &mut last_note).await;
        *platform.control.lock().unwrap() = Some(crate::senses::accessibility::AccessibleControl {
            app: "editor".into(),
            frame: "Notes".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("hello".into()),
        });
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.watch.lock().unwrap_or_else(|p| p.into_inner()).pending_len(), 0, "the context sense gates the watch");
    }

    #[tokio::test]
    async fn the_accessibility_tick_watches_allowed_typing_and_privacy_clears_it() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        let platform = AccessibilityPlatform::new("");
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        save_settings(&state, |settings| {
            settings.senses.accessibility = true;
            settings.senses.context = true;
        })
        .unwrap();
        let mut last_note = None;
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.watch.lock().unwrap_or_else(|p| p.into_inner()).pending_len(), 0, "no typing yet");
        *platform.control.lock().unwrap() = Some(crate::senses::accessibility::AccessibleControl {
            app: "editor".into(),
            frame: "Notes".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("hello".into()),
        });
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(
            state.watch.lock().unwrap_or_else(|p| p.into_inner()).pending_len(),
            2,
            "the opened app and the edited field became pending semantic steps"
        );
        save_settings(&state, |settings| settings.privacy_mode = true).unwrap();
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.watch.lock().unwrap_or_else(|p| p.into_inner()).pending_len(), 0, "privacy clears the watched shape");
    }

    #[tokio::test]
    async fn the_accessibility_tick_shows_a_semantic_note_never_text_and_clears_when_off() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        let platform = AccessibilityPlatform::new("This is a sentence about the dog.");
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        save_settings(&state, |settings| {
            settings.senses.accessibility = true;
            settings.senses.context = true;
        })
        .unwrap();
        let mut last_note = None;
        accessibility_tick(&state, &mut last_note).await;
        let view = build_view(&state);
        assert_eq!(view.focused_control, Some(FocusedControlView { app: "editor".into(), role: "text".into(), name: "Title".into() }));
        let note = view.context_note.as_ref().expect("a context note");
        assert_eq!((note.app.as_str(), note.kind.as_str(), note.words, note.chars), ("editor", "prose", 7, 33));
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("This is a sentence"), "the field's text never reaches the view: {json}");
        let export = state.life.export(state.now_unix()).unwrap().to_string();
        assert!(!export.contains("This is a sentence"), "the context text is never exported");
        assert!(!export.contains("focused_control") && !export.contains("context_note"), "neither note is stored at all");

        // Changing the focused text changes the note's kind and counts (and refreshes it).
        *platform.control.lock().unwrap() = Some(crate::senses::accessibility::AccessibleControl {
            app: "editor".into(),
            frame: "Notes".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("https://example.org/docs".into()),
        });
        accessibility_tick(&state, &mut last_note).await;
        let note = build_view(&state).context_note.expect("the updated note");
        assert_eq!((note.kind.as_str(), note.words, note.chars), ("url", 1, 24));

        // With the Context sense off but Accessibility on, the control is still shown and the
        // adapter is asked not to read the field's text at all.
        assert_eq!(platform.text_reads(), 2, "each context sample read the text once");
        save_settings(&state, |settings| settings.senses.context = false).unwrap();
        *platform.control.lock().unwrap() = Some(crate::senses::accessibility::AccessibleControl {
            app: "editor".into(),
            frame: "Notes".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("Secret-ish text".into()),
        });
        accessibility_tick(&state, &mut last_note).await;
        let view = build_view(&state);
        assert!(view.focused_control.is_some(), "the focused control still shows");
        assert!(view.context_note.is_none(), "no typing note while the context sense is off");
        assert_eq!(platform.text_reads(), 2, "the field's text was not read while the context sense is off");

        // Privacy mode stops every read and clears both the focused control and the note.
        let before = platform.reads();
        state.life.apply_for_test(buddy_core::Command::Privacy(true));
        accessibility_tick(&state, &mut last_note).await;
        let view = build_view(&state);
        assert_eq!(platform.reads(), before, "no OS read while privacy is on");
        assert!(view.focused_control.is_none() && view.context_note.is_none());

        // With privacy off but the desktop sense off, nothing is read or kept either.
        save_settings(&state, |settings| {
            settings.privacy_mode = false;
            settings.senses.desktop = false;
        })
        .unwrap();
        state.life.clear_observations();
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(platform.reads(), before, "no OS read while the desktop sense is off");
        assert!(build_view(&state).context_note.is_none());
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

    struct SignalPlatform {
        pointer: std::sync::Mutex<Option<crate::senses::signals::PointerSample>>,
        control: std::sync::Mutex<Option<crate::senses::accessibility::AccessibleControl>>,
        pointer_reads: std::sync::atomic::AtomicUsize,
        control_reads: std::sync::atomic::AtomicUsize,
    }

    impl SignalPlatform {
        fn new() -> Arc<SignalPlatform> {
            Arc::new(SignalPlatform {
                pointer: std::sync::Mutex::new(None),
                control: std::sync::Mutex::new(None),
                pointer_reads: std::sync::atomic::AtomicUsize::new(0),
                control_reads: std::sync::atomic::AtomicUsize::new(0),
            })
        }
        fn set_pointer(&self, sample: Option<crate::senses::signals::PointerSample>) {
            *self.pointer.lock().unwrap_or_else(|p| p.into_inner()) = sample;
        }
        fn set_control(&self, control: Option<crate::senses::accessibility::AccessibleControl>) {
            *self.control.lock().unwrap_or_else(|p| p.into_inner()) = control;
        }
        fn pointer_reads(&self) -> usize {
            self.pointer_reads.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn control_reads(&self) -> usize {
            self.control_reads.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn control(app: &str, role: &str, name: &str, secure: bool) -> crate::senses::accessibility::AccessibleControl {
        crate::senses::accessibility::AccessibleControl {
            app: app.into(),
            frame: "Notes".into(),
            role: role.into(),
            name: name.into(),
            editable: role.contains("text"),
            secure,
            text: Some("secret field text".into()),
        }
    }

    impl Platform for SignalPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            Some(Foreground { app: "editor".into(), title: "Notes".into() })
        }
        fn focus_app(&self) -> Option<String> {
            Some("editor".into())
        }
        fn pointer_sample(&self) -> Option<crate::senses::signals::PointerSample> {
            self.pointer_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            *self.pointer.lock().unwrap_or_else(|p| p.into_inner())
        }
        fn execute(&self, _action: &DesktopAction, _cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            Ok(())
        }
        fn release(&self) {}
        fn screen_available(&self) -> bool {
            false
        }
        fn camera_available(&self) -> bool {
            false
        }
        fn accessibility_available(&self) -> bool {
            true
        }
        fn focused_control(
            &self,
            read_text: bool,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<Option<crate::senses::accessibility::AccessibleControl>, &'static str> {
            check()?;
            self.control_reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let control = self.control.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if read_text {
                Ok(control)
            } else {
                Ok(control.map(|mut control| {
                    control.text = None;
                    control
                }))
            }
        }
    }

    fn pointer_sample(x: i32, y: i32, buttons: u8) -> crate::senses::signals::PointerSample {
        crate::senses::signals::PointerSample { x, y, width: 1600, height: 900, buttons }
    }

    #[tokio::test]
    async fn pointer_clicks_are_gated_coarse_and_report_unavailable_honestly() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        let platform = SignalPlatform::new();
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        let mut sensor = crate::senses::signals::ClickSensor::new();

        // No pointer source: the signal is reported unavailable, never guessed at.
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Unavailable));
        let view = build_view(&state);
        assert!(view.signals.desktop_on);
        assert!(!view.signals.availability.pointer_click);
        assert!(!view.signals.availability.shortcuts && !view.signals.availability.menu);
        assert!(!view.signals.availability.file_ops && !view.signals.availability.notifications && !view.signals.availability.overview);

        // A source exists: the first sample is the baseline, the next press becomes one coarse click.
        platform.set_pointer(Some(pointer_sample(1234, 567, 0)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        assert!(build_view(&state).signals.availability.pointer_click);
        platform.set_pointer(Some(pointer_sample(1234, 567, 1)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        assert_eq!(state.life.tracked_signals_for_test(), 0, "one step is not a shape yet");

        // Privacy stops the read at once and clears the live buffer.
        let before = platform.pointer_reads();
        state.life.apply_for_test(buddy_core::Command::Privacy(true));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Off));
        assert_eq!(platform.pointer_reads(), before, "privacy never touches the pointer");
        assert!(!build_view(&state).signals.desktop_on);

        // Re-enabling starts a fresh sequence: the pre-privacy step never joins the next one.
        state.life.apply_for_test(buddy_core::Command::Privacy(false));
        platform.set_pointer(Some(pointer_sample(0, 0, 0)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        platform.set_pointer(Some(pointer_sample(1599, 899, 4)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        assert_eq!(state.life.tracked_signals_for_test(), 0, "privacy cleared the live buffer");

        // A second click after release records the first shape.
        platform.set_pointer(Some(pointer_sample(0, 0, 0)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        platform.set_pointer(Some(pointer_sample(10, 10, 1)));
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Sampled(_)));
        assert_eq!(state.life.tracked_signals_for_test(), 1);
        let mut export = state.life.export(state.now_unix()).unwrap();
        // Timestamps and random personality floats can contain any short digit string by chance;
        // remove those volatile fields, then scan everything else so a leak anywhere still fails.
        fn strip_volatile(value: &mut serde_json::Value) {
            if let Some(map) = value.as_object_mut() {
                for key in ["exported_at", "ts", "born_at", "last_seen", "last_day", "personality"] {
                    map.remove(key);
                }
                for child in map.values_mut() {
                    strip_volatile(child);
                }
            } else if let Some(list) = value.as_array_mut() {
                for child in list {
                    strip_volatile(child);
                }
            }
        }
        strip_volatile(&mut export);
        let text = export.to_string();
        assert!(!text.contains("1599") && !text.contains("899") && !text.contains("1234"), "raw pointer coordinates are never stored: {text}");
        assert!(text.contains("15:8") && text.contains("0:0"), "only the coarse cells are kept: {text}");

        // The desktop sense off stops the read too, with the off state shown.
        let before = platform.pointer_reads();
        save_settings(&state, |settings| settings.senses.desktop = false).unwrap();
        assert!(matches!(signals_tick(&state, &mut sensor).await, SignalsTick::Off));
        assert_eq!(platform.pointer_reads(), before, "the desktop sense off never reads the pointer");
        let view = build_view(&state);
        assert!(!view.signals.desktop_on && !view.signals.availability.pointer_click);
    }

    #[tokio::test]
    async fn accessibility_activations_feed_content_free_shapes_only_while_enabled() {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        let platform = SignalPlatform::new();
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        save_settings(&state, |settings| settings.senses.accessibility = true).unwrap();

        platform.set_control(Some(control("editor", "push button", "Save Document", false)));
        let mut last_note = None;
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.life.tracked_signals_for_test(), 0, "one activation is not a shape yet");
        platform.set_control(Some(control("editor", "button", "Open Document", false)));
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.life.tracked_signals_for_test(), 1);
        let view = build_view(&state);
        assert!(view.signals.desktop_on && view.signals.accessibility_on);
        assert!(view.signals.availability.accessibility_activation);
        let export = state.life.export(state.now_unix()).unwrap().to_string();
        assert!(
            !export.contains("Save Document") && !export.contains("Open Document") && !export.contains("secret field text"),
            "no raw accessible name or field text is stored: {export}"
        );
        assert!(export.contains("accessibility_activation"), "the shape keeps only app, role and name hash: {export}");

        // A secure control never becomes an activation shape.
        platform.set_control(Some(control("editor", "password text", "Password", true)));
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.life.tracked_signals_for_test(), 1, "password controls are skipped");

        // Privacy turns the listener off and never reads the control.
        let reads = platform.control_reads();
        state.life.apply_for_test(buddy_core::Command::Privacy(true));
        platform.set_control(Some(control("editor", "button", "Delete Document", false)));
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(platform.control_reads(), reads, "privacy never reads the control");
        assert_eq!(state.life.tracked_signals_for_test(), 1);
        let view = build_view(&state);
        assert!(!view.signals.desktop_on && !view.signals.accessibility_on);

        // With the accessibility sense off, a changed control feeds nothing.
        save_settings(&state, |settings| {
            settings.privacy_mode = false;
            settings.senses.accessibility = false;
        })
        .unwrap();
        platform.set_control(Some(control("editor", "button", "Delete Document", false)));
        accessibility_tick(&state, &mut last_note).await;
        assert_eq!(state.life.tracked_signals_for_test(), 1);
        assert!(!build_view(&state).signals.accessibility_on);
    }

    #[test]
    fn learned_signal_shapes_persist_and_only_safe_standing_answers_auto_run() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let safe_steps = [buddy_core::CoarseStep::opened_app("gnome-text-editor"), buddy_core::CoarseStep::opened_app("gnome-calculator")];
        let base = 1_000_000.0;
        for occurrence in 0..5u32 {
            let day = if occurrence == 4 { 86_400.0 } else { 0.0 };
            let at = base + day + f64::from(occurrence) * 300.0;
            for (index, step) in safe_steps.iter().enumerate() {
                state.life.observe_signal_at_for_test(step.clone(), at + index as f64);
            }
        }
        let safe = state.life.signal_learned().into_iter().find(|shape| shape.steps == safe_steps).expect("the safe shape is a habit");
        assert_eq!((safe.times, safe.days), (5, 2));
        assert!(state.life.answer_signal(&safe.key, buddy_core::Answer::Always));
        assert!(state.life.signal_may_auto_run(&safe.key));
        let view = build_view(&state);
        assert_eq!(view.signals.learned.len(), 1);
        assert!(view.signals.learned[0].auto_run && view.signals.learned[0].safe_reversible);
        assert_eq!(view.signals.answers.len(), 1);
        assert!(view.signals.answers[0].auto_run);

        // The learned shape and its standing answer survive reopening the computer.
        let key = safe.key.clone();
        drop(state);
        let state = AppState::new(dir.paths(), None).unwrap();
        let persisted = state.life.signal_learned().into_iter().find(|shape| shape.key == key).expect("persisted shape");
        assert_eq!((persisted.times, persisted.days), (5, 2));
        assert!(persisted.standing_yes);
        assert!(state.life.signal_may_auto_run(&key));

        // An unsafe click shape always asks, even with a standing yes.
        let unsafe_steps = [buddy_core::CoarseStep::opened_app("gnome-text-editor"), buddy_core::CoarseStep::click(1, "0:0")];
        let unsafe_base = base + 200_000.0;
        for occurrence in 0..5u32 {
            let day = if occurrence == 4 { 86_400.0 } else { 0.0 };
            let at = unsafe_base + day + f64::from(occurrence) * 300.0;
            for (index, step) in unsafe_steps.iter().enumerate() {
                state.life.observe_signal_at_for_test(step.clone(), at + index as f64);
            }
        }
        let unsafe_shape = state.life.signal_learned().into_iter().find(|shape| shape.steps == unsafe_steps).expect("the click shape is a habit");
        assert!(!unsafe_shape.safe_reversible);
        assert!(state.life.answer_signal(&unsafe_shape.key, buddy_core::Answer::Always));
        assert!(!state.life.signal_may_auto_run(&unsafe_shape.key), "a standing yes never covers a click shape");
        let view = build_view(&state);
        assert!(!view.signals.learned.iter().find(|shape| shape.key == unsafe_shape.key).unwrap().auto_run);

        // Revoking takes the standing answer away; the shape and its counts stay.
        assert!(state.life.revoke_signal_answer(&key));
        assert!(!state.life.signal_may_auto_run(&key));
        assert!(state.life.signal_learned().iter().any(|shape| shape.key == key && !shape.standing_yes));
        assert!(state.life.signal_answers().iter().all(|answer| answer.key != key));
        let view = build_view(&state);
        assert!(!view.signals.learned.iter().find(|shape| shape.key == key).unwrap().auto_run);
        assert!(!state.life.answer_signal("missing-shape", buddy_core::Answer::Always));
    }
}
