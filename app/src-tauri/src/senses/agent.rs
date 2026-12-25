//! The vision-guided desktop agent: capture, plan, ask, act, repeat.
//!
//! One task runs up to [`plan::MAX_ROUNDS`] rounds. Each round captures the primary screen
//! (and optionally a camera frame), asks the chosen vision model — local runtime or the
//! configured model gateway, never anything else — for one JSON plan, validates it, asks the
//! person once before any changing action (again for a risky target), and executes it.
//! Stop, privacy mode, a blocked target, an unchanged screen or a bad plan end the task
//! visibly. No request text, transcript, typed text or screen content is journaled.

use super::plan::{self, DesktopAction, MAX_ROUNDS, Sensitivity};
use super::rewind::{self, RewindPlan};
use super::{AgentState, Platform, SensesHost, TaskCancel};
use crate::AppState;
use crate::chat::{self, ChatTurn};
use crate::log::warning;
use buddy_ai::{FailureCode, ModelEvent, Route};
use gateway_models::ChatMessage;
use serde_json::json;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager};

struct ModelFailure {
    code: String,
    stopped: bool,
}

fn failure_code(code: FailureCode) -> String {
    serde_json::to_value(code).ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_else(|| "internal".to_string())
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Where an action leaves the pointer, when it moves it. `None` for actions that leave the
/// pointer where it was (typing, keys, scrolling without a position, waiting).
fn pointer_target(action: &DesktopAction) -> Option<(i32, i32)> {
    match action {
        DesktopAction::Move { x, y }
        | DesktopAction::Click { x, y, .. }
        | DesktopAction::DoubleClick { x, y }
        | DesktopAction::RightClick { x, y } => Some((*x as i32, *y as i32)),
        DesktopAction::Drag { to_x, to_y, .. } => Some((*to_x as i32, *to_y as i32)),
        DesktopAction::Scroll { x: Some(x), y: Some(y), .. } => Some((*x as i32, *y as i32)),
        _ => None,
    }
}

/// Tracks the pointer the agent itself has left behind. When the person moves the mouse
/// during a task, the position differs and the task stops (roadmap: physical-takeover
/// behaviour without a low-level hook). An unreadable pointer is never treated as a move.
struct PointerTrack {
    expected: Mutex<Option<(i32, i32)>>,
}

impl PointerTrack {
    fn start(platform: &dyn Platform) -> Self {
        Self { expected: Mutex::new(platform.pointer_position()) }
    }

    fn reset(&self, platform: &dyn Platform) {
        *self.expected.lock().unwrap_or_else(|p| p.into_inner()) = platform.pointer_position();
    }

    fn after_action(&self, action: &DesktopAction) {
        let mut expected = self.expected.lock().unwrap_or_else(|p| p.into_inner());
        if expected.is_some()
            && let Some(target) = pointer_target(action)
        {
            *expected = Some(target);
        }
    }

    fn moved(&self, platform: &dyn Platform) -> bool {
        let expected = *self.expected.lock().unwrap_or_else(|p| p.into_inner());
        let Some(expected) = expected else { return false };
        let Some(actual) = platform.pointer_position() else { return false };
        (actual.0 - expected.0).abs() > 1 || (actual.1 - expected.1).abs() > 1
    }
}

async fn sleep_cancellable(ms: u64, cancel: &(dyn Fn() -> bool + Send + Sync)) -> bool {
    let mut remaining = ms;
    while remaining > 0 {
        if cancel() {
            return false;
        }
        let step = remaining.min(50);
        tokio::time::sleep(Duration::from_millis(step)).await;
        remaining -= step;
    }
    !cancel()
}

fn hide_panel(app: &Option<AppHandle>) {
    if let Some(app) = app
        && let Some(window) = app.get_webview_window("panel")
    {
        let _ = window.hide();
    }
}

fn show_panel(app: &Option<AppHandle>) {
    if let Some(app) = app {
        crate::show_panel(app);
    }
}

/// The prompt for one planning round: what the model sees, the request, the action schema,
/// previous rounds and any rejection reason.
fn build_prompt(
    request: &str,
    round: u32,
    history: &[String],
    screen: &super::capture::ScreenFrame,
    camera_included: bool,
    foreground: Option<&super::capture::Foreground>,
    show_title: bool,
) -> String {
    let fg = match foreground {
        Some(fg) if show_title && !fg.title.is_empty() => format!("{} — {}", fg.app, fg.title),
        Some(fg) => fg.app.clone(),
        None => "unknown".to_string(),
    };
    let mut prompt = String::new();
    prompt.push_str(
        "You are a careful desktop assistant controlling the person's computer like a normal mouse and keyboard.\n\
         The first attached image is the current screen. \
         Reply with ONE JSON object and nothing else (no markdown, no prose outside it):\n\
         {\"say\":\"short note for the person\",\"confidence\":\"sure\",\"actions\":[{\"action\":\"click\",\"x\":0,\"y\":0}]}\n\
         `confidence` is your plain own-certainty word: \"sure\" or \"not_sure\", never a percentage.\n\
         At most 4 actions per reply. Coordinates are pixels in the attached screen image; \
         the image is width x height given below. Actions:\n\
         - move {x,y}\n\
         - click {x,y,button?:left|middle|right,count?:1|2}\n\
         - double_click {x,y}\n\
         - right_click {x,y}\n\
         - drag {from_x,from_y,to_x,to_y,button?}\n\
         - scroll {x?,y?,dx?,dy?} (pixels; positive dy scrolls down)\n\
         - type {text} (up to 2000 characters)\n\
         - key {key} (enter, tab, esc, backspace, delete, arrows, home, end, pageup, pagedown, f1..f12, a letter/digit)\n\
         - hotkey {keys:[\"ctrl\",\"c\"]} (modifiers then one key)\n\
         - wait {ms} (1..5000)\n\
         - done {say?}\n\
         - ask {question}\n\
         Do one small step at a time and use done when the request is finished or ask when you need the person.\n",
    );
    prompt.push_str(&format!(
        "Image: {}x{} px; screen: {}x{} px.\n",
        screen.image_width, screen.image_height, screen.screen_width, screen.screen_height
    ));
    prompt.push_str(&format!("Foreground window: {fg}\n"));
    if camera_included {
        prompt.push_str("The second attached image is the person's webcam.\n");
    }
    prompt.push_str(&format!("Request: {}\n", request.trim()));
    if round > 1 && !history.is_empty() {
        prompt.push_str("Previous rounds:\n");
        for line in history {
            prompt.push_str(line);
            prompt.push('\n');
        }
    }
    prompt
}

async fn ask_model(
    state: &AppState,
    route: Route,
    model: &str,
    prompt: &str,
    images: Vec<String>,
    cancel: Arc<tokio::sync::Notify>,
    request_id: &str,
) -> Result<String, ModelFailure> {
    if route == Route::Metered
        && let Err(error) = crate::spending::enforce(state, "remote", model, prompt)
    {
        return Err(ModelFailure { code: error.code.to_string(), stopped: false });
    }
    let messages = vec![ChatMessage { role: "user".into(), content: prompt.to_owned(), tool_calls: Vec::new(), tool_call_id: None, images }];
    let turn = ChatTurn { request_id: request_id.to_owned(), route, model: model.to_owned(), messages, tools: false };
    let answer = std::sync::Mutex::new(String::new());
    let failed = std::sync::Mutex::new(None::<FailureCode>);
    let send = |event: ModelEvent| match event {
        ModelEvent::Delta { text } => answer.lock().unwrap_or_else(|p| p.into_inner()).push_str(&text),
        ModelEvent::Failed { code, .. } => *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(code),
        _ => {}
    };
    chat::run_turn(state, turn, &send, cancel).await;
    if let Some(code) = failed.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let stopped = matches!(code, FailureCode::Cancelled);
        return Err(ModelFailure { code: failure_code(code), stopped });
    }
    let text = answer.into_inner().unwrap_or_else(|p| p.into_inner()).clone();
    Ok(text)
}

/// One image-description request through the same route, usage recording and cancellation
/// path as a plan round. Used by the screen and camera look commands.
pub(crate) async fn describe(state: &AppState, route: Route, model: &str, prompt: &str, images: Vec<String>) -> Result<String, String> {
    describe_with_cancel(state, route, model, prompt, images, Arc::new(tokio::sync::Notify::new())).await
}

/// The same description request with the caller's cancellation signal, so a background glance
/// stops at once when privacy turns on or its sense is switched off mid-call.
pub(crate) async fn describe_with_cancel(
    state: &AppState,
    route: Route,
    model: &str,
    prompt: &str,
    images: Vec<String>,
    cancel: Arc<tokio::sync::Notify>,
) -> Result<String, String> {
    let id = uuid::Uuid::new_v4().to_string();
    ask_model(state, route, model, prompt, images, cancel, &id).await.map_err(|failure| failure.code)
}

fn outcome_code(state: AgentState, error: &Option<String>) -> &'static str {
    if let Some(code) = error {
        return match code.as_str() {
            "privacy_on" => "privacy_on",
            "desktop_control_off" => "desktop_control_off",
            "screen_sense_off" => "screen_sense_off",
            "screen_unavailable" => "screen_unavailable",
            "blocked_target" => "blocked_target",
            "sensitive_target" => "sensitive_target",
            "bad_plan" => "bad_plan",
            "action_failed" => "action_failed",
            "no_progress" => "no_progress",
            "round_limit" => "round_limit",
            "unknown_model" => "unknown_model",
            "spending_ceiling" => "spending_ceiling",
            "mouse_moved" => "mouse_moved",
            _ => "model_failed",
        };
    }
    match state {
        AgentState::Done => "done",
        AgentState::Stopped => "stopped",
        AgentState::Error => "error",
        _ => "done",
    }
}

/// Runs one desktop task. The task id and cancellation token come from
/// [`SensesHost::begin_task`]; the final state is written even on every failure path.
pub async fn run_task(state: Arc<AppState>, request: String, task_id: u64, cancel: Arc<TaskCancel>, app: Option<AppHandle>) {
    let host = Arc::clone(&state.senses);
    let platform = host.platform();
    let skill_generation = state.skills.undo_generation();
    let mut rewind = RewindPlan::default();
    let (outcome, error, rounds, actions) = run_inner(&state, &host, &platform, &request, task_id, &cancel, &app, &mut rewind).await;
    platform.release();
    show_panel(&app);
    let plan = if rewind.changed {
        let generation = state.skills.undo_generation();
        if generation != skill_generation && state.skills.can_undo() {
            rewind.skill_generation = Some(generation);
        }
        Some(rewind)
    } else {
        None
    };
    host.finish_task_with_rewind(task_id, outcome, error.clone(), plan);
    let code = outcome_code(outcome, &error);
    state.life.journal("desktop_task", &json!({ "outcome": code, "rounds": rounds, "actions": actions }));
    match outcome {
        AgentState::Done if error.is_none() => state.life.task_done(true),
        AgentState::Error => state.life.task_done(false),
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    state: &Arc<AppState>,
    host: &Arc<SensesHost>,
    platform: &Arc<dyn Platform>,
    request: &str,
    task_id: u64,
    cancel: &Arc<TaskCancel>,
    app: &Option<AppHandle>,
    rewind: &mut RewindPlan,
) -> (AgentState, Option<String>, u32, usize) {
    let settings = state.life.settings();
    if settings.privacy_mode {
        return (AgentState::Stopped, Some("privacy_on".into()), 0, 0);
    }
    if !settings.desktop_control {
        return (AgentState::Error, Some("desktop_control_off".into()), 0, 0);
    }
    if !settings.senses.screen {
        return (AgentState::Error, Some("screen_sense_off".into()), 0, 0);
    }
    crate::models::ensure_refreshed(state).await;
    let settings = state.life.settings();
    let route_name = if settings.vision_route == "remote" { "remote" } else { "local" };
    let model = settings.vision_model.clone();
    let (route, _) = match crate::models::plan_for(state, route_name, &model) {
        Ok(plan) => plan,
        Err(error) => return (AgentState::Error, Some(error.code.to_string()), 0, 0),
    };
    hide_panel(app);
    if app.is_some() {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let pointer = PointerTrack::start(platform.as_ref());
    let mut rounds = 0;
    let mut actions_run = 0usize;
    let mut history: Vec<String> = Vec::new();
    let mut last_screen: Option<u64> = None;
    let mut unchanged_rounds = 0u32;
    let mut executed_kinds: Vec<String> = Vec::new();
    for round in 1..=MAX_ROUNDS {
        rounds = round;
        host.set_round(round);
        if cancel.is_stopped() {
            return (AgentState::Stopped, None, rounds, actions_run);
        }
        let settings = state.life.settings();
        if settings.privacy_mode {
            return (AgentState::Stopped, Some("privacy_on".into()), rounds, actions_run);
        }
        if !settings.desktop_control {
            return (AgentState::Stopped, Some("desktop_control_off".into()), rounds, actions_run);
        }
        if !settings.senses.screen {
            return (AgentState::Error, Some("screen_sense_off".into()), rounds, actions_run);
        }
        if pointer.moved(platform.as_ref()) {
            return (AgentState::Stopped, Some("mouse_moved".into()), rounds, actions_run);
        }
        let screen = match platform.capture_screen() {
            Ok(frame) => frame,
            Err(error) => {
                warning!("desktop screen capture failed: {error}");
                return (AgentState::Error, Some("screen_unavailable".into()), rounds, actions_run);
            }
        };
        let foreground = platform.foreground();
        let sensitivity = foreground.as_ref().map(|fg| plan::classify_target(&fg.app, &fg.title)).unwrap_or(Sensitivity::Normal);
        if sensitivity == Sensitivity::Blocked {
            return (AgentState::Error, Some("blocked_target".into()), rounds, actions_run);
        }
        let risky = sensitivity == Sensitivity::Risky;
        let fingerprint = hash_text(&screen.jpeg_base64);
        if last_screen == Some(fingerprint) {
            unchanged_rounds += 1;
        } else {
            unchanged_rounds = 0;
        }
        last_screen = Some(fingerprint);
        if unchanged_rounds >= 2 {
            return (AgentState::Error, Some("no_progress".into()), rounds, actions_run);
        }
        let mut images = vec![screen.jpeg_base64.clone()];
        if settings.camera_vision
            && settings.senses.camera
            && platform.camera_available()
            && let Ok(camera) = platform.capture_camera()
        {
            images.push(camera.jpeg_base64);
        }
        let titles_allowed = settings.senses.window_titles && settings.senses.desktop;
        let base_prompt = build_prompt(request, round, &history, &screen, images.len() > 1, foreground.as_ref(), titles_allowed);
        let mut prompt = base_prompt.clone();
        let mut plan = None;
        for attempt in 1..=2 {
            let text = match ask_model(
                state,
                route,
                &model,
                &prompt,
                images.clone(),
                Arc::clone(&cancel.notify),
                &format!("desktop-{task_id}-{round}-{attempt}"),
            )
            .await
            {
                Ok(text) => text,
                Err(failure) => {
                    if failure.stopped || cancel.is_stopped() {
                        return (AgentState::Stopped, None, rounds, actions_run);
                    }
                    return (AgentState::Error, Some(failure.code), rounds, actions_run);
                }
            };
            if pointer.moved(platform.as_ref()) {
                return (AgentState::Stopped, Some("mouse_moved".into()), rounds, actions_run);
            }
            match plan::validate_plan(&text, screen.image_width, screen.image_height, screen.screen_width, screen.screen_height) {
                Ok(parsed) => {
                    plan = Some(parsed);
                    break;
                }
                Err(error) if attempt == 1 => {
                    warning!("desktop plan rejected ({})", error.code);
                    prompt = format!("{base_prompt}\n\nYour previous answer was rejected: {}. Reply again with one valid JSON object.", error.detail);
                }
                Err(error) => {
                    warning!("desktop plan rejected twice ({})", error.code);
                    return (AgentState::Error, Some("bad_plan".into()), rounds, actions_run);
                }
            }
        }
        let plan = plan.expect("a validated plan was produced");
        if let Some(say) = &plan.say {
            host.set_last_say(Some(say.clone()));
        }
        if let Some(DesktopAction::Ask { question }) = plan.actions.iter().find(|action| matches!(action, DesktopAction::Ask { .. })) {
            host.set_last_say(Some(question.clone()));
            return (AgentState::Done, None, rounds, actions_run);
        }
        if plan::needs_approval(&plan) && (risky || !host.is_approved(task_id)) {
            show_panel(app);
            let approved = host.await_approval(task_id, request, &plan, round, risky).await;
            if !approved {
                return (AgentState::Stopped, None, rounds, actions_run);
            }
            hide_panel(app);
            if app.is_some() {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
            // The person's approval click may have moved the pointer; the agent starts its
            // own pointer watch from where it is now.
            pointer.reset(platform.as_ref());
        }
        host.set_state(task_id, AgentState::Executing);
        let mut done_say: Option<String> = None;
        let mut ask_question: Option<String> = None;
        let mut stopped = false;
        let mouse_moved = AtomicBool::new(false);
        let cancel_check = || {
            if cancel.is_stopped() {
                return true;
            }
            let settings = state.life.settings();
            if settings.privacy_mode || !settings.desktop_control || !settings.senses.screen {
                return true;
            }
            if pointer.moved(platform.as_ref()) {
                mouse_moved.store(true, Ordering::SeqCst);
                return true;
            }
            false
        };
        for action in &plan.actions {
            if cancel_check() {
                stopped = true;
                break;
            }
            match action {
                DesktopAction::Done { say } => {
                    done_say = say.clone().or_else(|| plan.say.clone());
                    break;
                }
                DesktopAction::Ask { question } => {
                    ask_question = Some(question.clone());
                    break;
                }
                DesktopAction::Wait { ms } => {
                    if !sleep_cancellable(*ms, &cancel_check).await {
                        stopped = true;
                        break;
                    }
                }
                _ => {
                    let changing = !matches!(action, DesktopAction::Move { .. });
                    if changing && !rewind.foreground_checked {
                        rewind.foreground_checked = true;
                        rewind.foreground = platform.foreground().filter(|foreground| !rewind::own_window(foreground));
                    }
                    let pending_field = if matches!(action, DesktopAction::Type { .. }) {
                        let settings = state.life.settings();
                        if settings.senses.desktop && settings.senses.accessibility && settings.senses.context && !settings.privacy_mode {
                            let check = || {
                                let current = state.life.settings();
                                if cancel_check() {
                                    Err("stopped")
                                } else if current.privacy_mode {
                                    Err("privacy_on")
                                } else if !current.desktop_control {
                                    Err("desktop_control_off")
                                } else if !current.senses.desktop {
                                    Err("desktop_sense_off")
                                } else if !current.senses.accessibility {
                                    Err("accessibility_off")
                                } else if !current.senses.context {
                                    Err("context_off")
                                } else {
                                    Ok(())
                                }
                            };
                            rewind::field_before_type(platform.as_ref(), &check)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let current = platform.foreground().map(|fg| plan::classify_target(&fg.app, &fg.title)).unwrap_or(Sensitivity::Normal);
                    if current == Sensitivity::Blocked {
                        return (AgentState::Error, Some("blocked_target".into()), rounds, actions_run);
                    }
                    if current == Sensitivity::Risky && !risky {
                        return (AgentState::Error, Some("sensitive_target".into()), rounds, actions_run);
                    }
                    if let Err(error) = platform.execute(action, &cancel_check) {
                        if error == "stopped" || cancel_check() {
                            if mouse_moved.load(Ordering::SeqCst) {
                                return (AgentState::Stopped, Some("mouse_moved".into()), rounds, actions_run);
                            }
                            stopped = true;
                            break;
                        }
                        warning!("desktop action failed: {error}");
                        return (AgentState::Error, Some("action_failed".into()), rounds, actions_run);
                    }
                    pointer.after_action(action);
                    actions_run += 1;
                    if changing {
                        rewind.changed = true;
                        match action {
                            DesktopAction::Type { .. } => match pending_field {
                                Some(field) => rewind.fields.push(field),
                                None => rewind.typed_unknown = true,
                            },
                            DesktopAction::Click { .. }
                            | DesktopAction::DoubleClick { .. }
                            | DesktopAction::RightClick { .. }
                            | DesktopAction::Drag { .. }
                            | DesktopAction::Scroll { .. }
                            | DesktopAction::Key { .. }
                            | DesktopAction::Hotkey { .. } => rewind.irreversible = true,
                            _ => {}
                        }
                    }
                    let kind = plan::action_kind(action).to_string();
                    executed_kinds.push(kind.clone());
                    host.set_last_actions(executed_kinds.clone());
                    if !sleep_cancellable(120, &cancel_check).await {
                        stopped = true;
                        break;
                    }
                }
            }
        }
        host.set_state(task_id, AgentState::Thinking);
        if let Some(question) = ask_question {
            host.set_last_say(Some(question));
            return (AgentState::Done, None, rounds, actions_run);
        }
        if stopped {
            if mouse_moved.load(Ordering::SeqCst) {
                return (AgentState::Stopped, Some("mouse_moved".into()), rounds, actions_run);
            }
            return (AgentState::Stopped, None, rounds, actions_run);
        }
        if let Some(say) = done_say {
            host.set_last_say(Some(say));
            return (AgentState::Done, None, rounds, actions_run);
        }
        let actions_json = serde_json::to_string(&plan.actions).unwrap_or_default();
        let line: String = format!("Round {round}: actions {actions_json}").chars().take(2000).collect();
        history.push(line);
    }
    (AgentState::Error, Some("round_limit".into()), rounds, actions_run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::senses::capture::{CameraFrame, Foreground, ScreenFrame};
    use crate::senses::plan::{ClickButton, DesktopAction};
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-agent-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct FakePlatform {
        foreground: Mutex<Option<Foreground>>,
        actions: Mutex<Vec<DesktopAction>>,
        released: AtomicUsize,
        camera: bool,
        control: Mutex<Option<crate::senses::accessibility::AccessibleControl>>,
        focused_reads: AtomicUsize,
        set_calls: Mutex<Vec<(crate::senses::accessibility::ControlTarget, String)>>,
        focus_calls: Mutex<Vec<(String, String)>>,
        pointer: Mutex<Option<(i32, i32)>>,
        /// When set, the person moves the pointer right after the next synthetic action.
        person_move_after_action: Mutex<Option<(i32, i32)>>,
    }

    impl FakePlatform {
        fn new(app: &str, title: &str) -> Arc<FakePlatform> {
            Arc::new(FakePlatform {
                foreground: Mutex::new(Some(Foreground { app: app.into(), title: title.into() })),
                actions: Mutex::new(Vec::new()),
                released: AtomicUsize::new(0),
                camera: false,
                control: Mutex::new(None),
                focused_reads: AtomicUsize::new(0),
                set_calls: Mutex::new(Vec::new()),
                focus_calls: Mutex::new(Vec::new()),
                pointer: Mutex::new(Some((0, 0))),
                person_move_after_action: Mutex::new(None),
            })
        }
        fn actions(&self) -> Vec<DesktopAction> {
            self.actions.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }
    }

    impl Platform for FakePlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Ok(ScreenFrame { jpeg_base64: "AAAA".into(), image_width: 100, image_height: 100, screen_width: 100, screen_height: 100 })
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            if self.camera { Ok(CameraFrame { jpeg_base64: "BBBB".into(), width: 64, height: 48 }) } else { Err("no camera".into()) }
        }
        fn foreground(&self) -> Option<Foreground> {
            self.foreground.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }
        fn pointer_position(&self) -> Option<(i32, i32)> {
            *self.pointer.lock().unwrap_or_else(|p| p.into_inner())
        }
        fn execute(&self, action: &DesktopAction, cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            if cancel() {
                return Err("stopped".into());
            }
            self.actions.lock().unwrap_or_else(|p| p.into_inner()).push(action.clone());
            let target = match action {
                DesktopAction::Move { x, y }
                | DesktopAction::Click { x, y, .. }
                | DesktopAction::DoubleClick { x, y }
                | DesktopAction::RightClick { x, y } => Some((*x as i32, *y as i32)),
                DesktopAction::Drag { to_x, to_y, .. } => Some((*to_x as i32, *to_y as i32)),
                DesktopAction::Scroll { x: Some(x), y: Some(y), .. } => Some((*x as i32, *y as i32)),
                _ => None,
            };
            if let Some(target) = target {
                *self.pointer.lock().unwrap_or_else(|p| p.into_inner()) = Some(target);
            }
            let person = *self.person_move_after_action.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(person) = person {
                *self.person_move_after_action.lock().unwrap_or_else(|p| p.into_inner()) = None;
                *self.pointer.lock().unwrap_or_else(|p| p.into_inner()) = Some(person);
            }
            Ok(())
        }
        fn release(&self) {
            self.released.fetch_add(1, Ordering::SeqCst);
        }
        fn screen_available(&self) -> bool {
            true
        }
        fn camera_available(&self) -> bool {
            self.camera
        }
        fn accessibility_available(&self) -> bool {
            true
        }
        fn focused_control(
            &self,
            _read_text: bool,
            _check: crate::senses::accessibility::Check<'_>,
        ) -> Result<Option<crate::senses::accessibility::AccessibleControl>, &'static str> {
            self.focused_reads.fetch_add(1, Ordering::SeqCst);
            Ok(self.control.lock().unwrap_or_else(|p| p.into_inner()).clone())
        }
        fn set_control_text(
            &self,
            target: &crate::senses::accessibility::ControlTarget,
            text: &str,
            _check: crate::senses::accessibility::Check<'_>,
        ) -> Result<crate::senses::accessibility::ControlOutcome, &'static str> {
            self.set_calls.lock().unwrap_or_else(|p| p.into_inner()).push((target.clone(), text.to_string()));
            Ok(crate::senses::accessibility::ControlOutcome { event: "text_set" })
        }
        fn focus_window(&self, app: &str, title: &str) -> Result<(), String> {
            self.focus_calls.lock().unwrap_or_else(|p| p.into_inner()).push((app.to_string(), title.to_string()));
            Ok(())
        }
    }

    fn state_with(platform: Arc<FakePlatform>, local_url: &str) -> (TempDir, Arc<AppState>) {
        let dir = TempDir::new();
        let state =
            AppState::with_ai(dir.paths(), None, crate::models::Ai::with_local_url(local_url), Arc::new(crate::ports::SystemClock::new())).unwrap();
        state
            .life
            .update_settings(|settings| {
                settings.desktop_control = true;
                settings.senses.screen = true;
                settings.vision_route = "local".into();
                settings.vision_model = "gemma4:e4b".into();
            })
            .unwrap();
        crate::models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        state.senses.set_platform(platform);
        (dir, Arc::new(state))
    }

    fn chat_reply(content: &str) -> Reply {
        let escaped = content.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
        let first = format!("{{\"message\":{{\"role\":\"assistant\",\"content\":\"{escaped}\"}},\"done\":false}}\n");
        let last = "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":10,\"eval_count\":5}\n";
        Reply::stream("application/x-ndjson", &[first.as_str(), last])
    }

    async fn wait_for_state(host: &SensesHost, wanted: AgentState) {
        for _ in 0..200 {
            if host.runtime_view().state == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("state never became {wanted:?}; it is {:?}", host.runtime_view().state);
    }

    #[tokio::test]
    async fn approval_runs_the_plan_and_a_second_round_finishes_it() {
        let stub = Stub::start(vec![
            chat_reply(r#"{"say":"Click Save","actions":[{"action":"click","x":50,"y":50}]}"#),
            chat_reply(r#"{"say":"All done","actions":[{"action":"done"}]}"#),
        ])
        .await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "click save".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        let pending = state.senses.runtime_view().pending.expect("a pending plan");
        assert_eq!(pending.request, "click save");
        assert_eq!(pending.actions, vec![DesktopAction::Click { x: 50.0, y: 50.0, button: ClickButton::Left, count: 1 }]);
        assert!(state.senses.approve(), "approval is accepted");
        handle.await.unwrap();
        assert_eq!(state.senses.runtime_view().state, AgentState::Done);
        assert_eq!(state.senses.runtime_view().last_say.as_deref(), Some("All done"));
        assert_eq!(platform.actions(), vec![DesktopAction::Click { x: 50.0, y: 50.0, button: ClickButton::Left, count: 1 }]);
        assert!(platform.released.load(Ordering::SeqCst) >= 1);
        let requests = stub.requests();
        assert_eq!(requests.len(), 2, "one planning request per round");
        let first: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(first["messages"][0]["images"][0], "AAAA");
        assert!(first["messages"][0]["content"].as_str().unwrap().contains("Image: 100x100 px; screen: 100x100 px."));
        let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert!(second["messages"][0]["content"].as_str().unwrap().contains("Previous rounds:"));
    }

    #[tokio::test]
    async fn moving_the_mouse_stops_the_task_before_its_next_action() {
        let stub = Stub::start(vec![chat_reply(
            r#"{"say":"Click two","actions":[{"action":"click","x":50,"y":50},{"action":"click","x":60,"y":60},{"action":"done"}]}"#,
        )])
        .await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        *platform.person_move_after_action.lock().unwrap_or_else(|p| p.into_inner()) = Some((90, 90));
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "click both".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        assert!(state.senses.approve());
        handle.await.unwrap();

        let runtime = state.senses.runtime_view();
        assert_eq!(runtime.state, AgentState::Stopped);
        assert_eq!(runtime.last_error.as_deref(), Some("mouse_moved"));
        assert_eq!(platform.actions().len(), 1, "the second action never ran after the person moved the mouse");
    }

    #[tokio::test]
    async fn a_sensitive_foreground_window_stops_before_any_model_call() {
        let platform = FakePlatform::new("1Password.exe", "Vault");
        let (_dir, state) = state_with(Arc::clone(&platform), "http://127.0.0.1:9");
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        run_task(Arc::clone(&state), "type the password".into(), task_id, cancel, None).await;
        let runtime = state.senses.runtime_view();
        assert_eq!(runtime.state, AgentState::Error);
        assert_eq!(runtime.last_error.as_deref(), Some("blocked_target"));
        assert!(platform.actions().is_empty());
        assert!(platform.released.load(Ordering::SeqCst) >= 1);
    }

    #[tokio::test]
    async fn a_bad_plan_is_retried_once_with_the_reason_then_fails_visibly() {
        let stub = Stub::start(vec![chat_reply("not json at all"), chat_reply(r#"{"actions":[{"action":"click","x":500,"y":5}]}"#)]).await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        run_task(Arc::clone(&state), "click it".into(), task_id, cancel, None).await;
        let runtime = state.senses.runtime_view();
        assert_eq!(runtime.state, AgentState::Error);
        assert_eq!(runtime.last_error.as_deref(), Some("bad_plan"));
        assert!(platform.actions().is_empty());
        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert!(second["messages"][0]["content"].as_str().unwrap().contains("previous answer was rejected"));
    }

    #[tokio::test]
    async fn denying_the_plan_executes_nothing() {
        let stub = Stub::start(vec![chat_reply(r#"{"actions":[{"action":"click","x":10,"y":10}]}"#)]).await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "click it".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        assert!(state.senses.deny());
        handle.await.unwrap();
        assert_eq!(state.senses.runtime_view().state, AgentState::Stopped);
        assert!(platform.actions().is_empty());
    }

    #[tokio::test]
    async fn typed_text_is_not_read_for_rewind_while_the_desktop_sense_is_off() {
        let stub = Stub::start(vec![chat_reply(r#"{"actions":[{"action":"type","text":"x"},{"action":"done","say":"ok"}]}"#)]).await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        *platform.control.lock().unwrap_or_else(|p| p.into_inner()) = Some(crate::senses::accessibility::AccessibleControl {
            app: "gnome-text-editor".into(),
            frame: "notes.txt".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("Old title".into()),
        });
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        state
            .life
            .update_settings(|settings| {
                settings.senses.desktop = false;
                settings.senses.accessibility = true;
                settings.senses.context = true;
            })
            .unwrap();
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "type a title".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        assert!(state.senses.approve());
        handle.await.unwrap();

        assert_eq!(platform.focused_reads.load(Ordering::SeqCst), 0, "no field text is read while the desktop sense is off");
        let view = state.senses.rewind_view().expect("the task still has a view");
        assert_eq!(view.field_count, 0);
        assert!(view.limits.contains(&"typed_without_old_value".to_string()), "{:?}", view.limits);
    }

    #[tokio::test]
    async fn a_desktop_task_past_the_spending_ceiling_stops_before_any_model_call() {
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        let stub = Stub::start(Vec::new()).await;
        let (_dir, state) = state_with(platform, &stub.base);
        state
            .life
            .update_settings(|settings| {
                settings.vision_route = "remote".into();
                settings.vision_model = "metered-x".into();
            })
            .unwrap();
        crate::models::seed_remote_models_for_test(&state, &[("metered-x", gateway_models::AccessClass::Metered, Some(1.5), Some(6.0))]);
        state
            .life
            .set_spending_ceiling(&crate::spending::SpendingCeiling { period: crate::spending::SpendingPeriod::Weekly, limit_micro: Some(0) })
            .unwrap();
        let (task_id, cancel) = state.senses.begin_task().unwrap();

        run_task(Arc::clone(&state), "click save".into(), task_id, cancel, None).await;

        let runtime = state.senses.runtime_view();
        assert_eq!(runtime.state, AgentState::Error);
        assert_eq!(runtime.last_error.as_deref(), Some("spending_ceiling"));
        assert!(stub.requests().is_empty(), "no model request is sent");
    }

    #[tokio::test]
    async fn privacy_mode_turned_on_during_the_task_stops_it() {
        let stub = Stub::start(vec![chat_reply(r#"{"actions":[{"action":"click","x":10,"y":10}]}"#)]).await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "click it".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        state.life.update_settings(|settings| settings.privacy_mode = true).unwrap();
        handle.await.unwrap();
        assert_eq!(state.senses.runtime_view().state, AgentState::Stopped);
        assert!(platform.actions().is_empty());
    }
    #[tokio::test]
    async fn a_task_records_a_typed_field_and_rewind_restores_it() {
        let stub = Stub::start(vec![chat_reply(
            r#"{"say":"Type it","confidence":"sure","actions":[{"action":"type","text":"new title"},{"action":"done","say":"Typed"}]}"#,
        )])
        .await;
        let platform = FakePlatform::new("gnome-text-editor", "notes.txt");
        *platform.control.lock().unwrap_or_else(|p| p.into_inner()) = Some(crate::senses::accessibility::AccessibleControl {
            app: "gnome-text-editor".into(),
            frame: "notes.txt".into(),
            role: "text".into(),
            name: "Title".into(),
            editable: true,
            secure: false,
            text: Some("Old title".into()),
        });
        let (_dir, state) = state_with(Arc::clone(&platform), &stub.base);
        state
            .life
            .update_settings(|settings| {
                settings.senses.accessibility = true;
                settings.senses.context = true;
            })
            .unwrap();
        let (task_id, cancel) = state.senses.begin_task().unwrap();
        let state_run = Arc::clone(&state);
        let handle = tokio::spawn(async move { run_task(state_run, "type a title".into(), task_id, cancel, None).await });
        wait_for_state(&state.senses, AgentState::AwaitingApproval).await;
        let pending = state.senses.runtime_view().pending.expect("a pending plan");
        assert_eq!(pending.confidence, crate::senses::plan::PlanConfidence::Sure);
        assert!(state.senses.approve());
        handle.await.unwrap();

        let runtime = state.senses.runtime_view();
        assert_eq!(runtime.state, AgentState::Done);
        let view = state.senses.rewind_view().expect("the task can be rewound");
        assert!(view.available);
        assert_eq!(view.field_count, 1);
        assert!(view.window_restorable);
        assert!(view.limits.is_empty(), "typing into a known field has no irreversible limit: {:?}", view.limits);
        let serialized = serde_json::to_string(&view).unwrap();
        assert!(!serialized.contains("Old title") && !serialized.contains("new title"), "no text in the view: {serialized}");

        let result = crate::senses::rewind::run(&state).unwrap();
        assert_eq!(result.restored_fields, 1);
        assert!(result.restored_window);
        let calls = platform.set_calls.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "Old title");
        assert!(state.senses.rewind_view().is_none(), "rewound once");
    }
}
