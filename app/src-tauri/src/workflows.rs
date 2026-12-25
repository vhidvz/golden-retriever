//! Workflows: recording app routines, saving manual-step routines and replaying them with
//! visible step-by-step verification.
//!
//! Replay is deliberately conservative: an OpenApp step must actually bring the application to
//! the front within 30 seconds, a Manual step waits for the person's Continue or Abort (15
//! minutes), and accessible Activate/TypeText steps are refused visibly until the accessibility
//! sense exists. No coordinates, keystrokes or clipboard content are ever recorded.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::senses::accessibility::{self, ControlTarget, MAX_TEXT_CHARS};
use buddy_core::workflow::{Workflow, WorkflowDraft, WorkflowStep, Workflows};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::State;

/// A manual step waits up to fifteen minutes for the person.
pub const MANUAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// An application step must reach the front within thirty seconds.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(100);
const MAX_STEPS: usize = 8;
const MAX_APP_CHARS: usize = 120;
const MAX_NOTE_CHARS: usize = 240;

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplayStatus {
    #[default]
    Idle,
    Running,
    WaitingManual,
    Done,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ReplayView {
    pub active: bool,
    pub status: ReplayStatus,
    pub workflow_id: Option<u64>,
    pub workflow_name: Option<String>,
    pub step_index: u32,
    pub total_steps: u32,
    pub current: Option<WorkflowStep>,
    /// A stable code when the replay failed or stopped; never raw OS or tool text.
    pub error: Option<String>,
    /// True while this is a dry run: each target is checked and nothing is activated or
    /// typed (D-066).
    pub dry_run: bool,
}

impl Default for ReplayView {
    fn default() -> Self {
        ReplayView {
            active: false,
            status: ReplayStatus::Idle,
            workflow_id: None,
            workflow_name: None,
            step_index: 0,
            total_steps: 0,
            current: None,
            error: None,
            dry_run: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RecordingView {
    pub name: String,
    pub apps: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkflowsView {
    pub workflows: Vec<Workflow>,
    /// Drafts prepared from watched routine shapes, waiting for review (D-066).
    pub drafts: Vec<WorkflowDraft>,
    pub recording: Option<RecordingView>,
    pub replay: ReplayView,
}

type Launcher = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

#[derive(Default)]
struct Runtime {
    view: ReplayView,
    decision: Option<bool>,
}

/// The replay state and the injectable launcher for tests. Workflows themselves live in the
/// simulation's persistent mind.
#[derive(Default)]
pub struct WorkflowsHost {
    runtime: Mutex<Runtime>,
    launcher: Mutex<Option<Launcher>>,
}

impl WorkflowsHost {
    pub fn new() -> WorkflowsHost {
        WorkflowsHost::default()
    }

    pub fn replay(&self) -> ReplayView {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner()).view.clone()
    }

    pub fn is_active(&self) -> bool {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner()).view.active
    }

    #[cfg(test)]
    pub(crate) fn set_launcher_for_test(&self, launcher: impl Fn(&str) -> Result<(), String> + Send + Sync + 'static) {
        *self.launcher.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(launcher));
    }

    pub(crate) fn launch(&self, app: &str) -> Result<(), String> {
        let injected = self.launcher.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(launcher) = injected {
            return launcher(app);
        }
        let found = crate::skills::platform::find_app(app).ok_or_else(|| "not_an_application".to_string())?;
        crate::skills::platform::launch_app(&found).map_err(|error| error.code.to_string())
    }

    fn begin(&self, workflow: &Workflow, dry_run: bool) -> bool {
        let mut runtime = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        if runtime.view.active {
            return false;
        }
        runtime.decision = None;
        runtime.view = ReplayView {
            active: true,
            status: ReplayStatus::Running,
            workflow_id: Some(workflow.id),
            workflow_name: Some(workflow.name.clone()),
            step_index: 0,
            total_steps: workflow.steps.len() as u32,
            current: None,
            error: None,
            dry_run,
        };
        true
    }

    fn set_current(&self, index: u32, step: WorkflowStep, status: ReplayStatus) {
        let mut runtime = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        runtime.decision = None;
        runtime.view.step_index = index;
        runtime.view.current = Some(step);
        runtime.view.status = status;
    }

    fn set_status(&self, status: ReplayStatus) {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner()).view.status = status;
    }

    fn should_stop(&self) -> bool {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner()).decision == Some(false)
    }

    fn take_decision(&self) -> Option<bool> {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner()).decision.take()
    }

    fn finish(&self, ok: bool, error: Option<String>) {
        let mut runtime = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        runtime.view.active = false;
        runtime.view.current = None;
        runtime.view.status = if ok {
            ReplayStatus::Done
        } else if error.as_deref() == Some("stopped") {
            ReplayStatus::Stopped
        } else {
            ReplayStatus::Failed
        };
        runtime.view.error = error;
    }

    /// The person answered Continue for the waiting manual step.
    fn continue_manual(&self) -> bool {
        let mut runtime = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        if runtime.view.active && runtime.view.status == ReplayStatus::WaitingManual && runtime.decision.is_none() {
            runtime.decision = Some(true);
            true
        } else {
            false
        }
    }

    /// Stops the active replay; the task marks the workflow failed with `stopped`.
    pub(crate) fn stop(&self) -> bool {
        let mut runtime = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        if !runtime.view.active {
            return false;
        }
        runtime.decision = Some(false);
        true
    }
}

fn view(state: &AppState) -> WorkflowsView {
    WorkflowsView {
        workflows: state.life.workflows(),
        drafts: state.life.workflow_drafts(),
        recording: state.life.recording_progress().map(|(name, apps)| RecordingView { name, apps }),
        replay: state.workflows.replay(),
    }
}

/// The privacy/desktop gate shared by every replay step, re-read while a replay runs so a
/// privacy toggle or a sense turning off stops it instead of acting.
fn replay_allowed(state: &AppState) -> Result<(), &'static str> {
    let settings = state.life.settings();
    if settings.privacy_mode {
        Err("privacy_on")
    } else if !settings.senses.desktop {
        Err("desktop_sense_off")
    } else {
        Ok(())
    }
}

/// The accessible-step gate: the stop decision, an optional 30-second deadline, privacy, the
/// desktop sense and the accessibility sense.
fn step_allowed(state: &Arc<AppState>, deadline: Instant, check_deadline: bool) -> Result<(), &'static str> {
    if state.workflows.should_stop() {
        return Err("stopped");
    }
    if check_deadline && Instant::now() >= deadline {
        return Err("step_timeout");
    }
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err("privacy_on");
    }
    if !settings.senses.desktop {
        return Err("desktop_sense_off");
    }
    if !settings.senses.accessibility {
        return Err("accessibility_off");
    }
    Ok(())
}

async fn wait_for_app(state: &Arc<AppState>, expected: &str) -> Result<bool, &'static str> {
    let started = Instant::now();
    loop {
        if state.workflows.should_stop() {
            return Ok(false);
        }
        replay_allowed(state)?;
        let platform = state.senses.platform();
        let found = tokio::task::spawn_blocking(move || platform.focus_app()).await.unwrap_or(None);
        if found.as_deref().is_some_and(|found| accessibility::app_matches(expected, found)) {
            return Ok(true);
        }
        if started.elapsed() >= STEP_TIMEOUT {
            return Err("step_timeout");
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Waits for one accessible control to appear under the expected, allowed foreground
/// application, inside the step timeout, without acting on it. The dry run uses this to
/// check each target (D-066).
async fn locate_accessible(state: &Arc<AppState>, target: &ControlTarget, deadline: Instant) -> Result<(), &'static str> {
    let mut last_unavailable = false;
    loop {
        step_allowed(state, deadline, false)?;
        if Instant::now() >= deadline {
            return Err(if last_unavailable { "accessibility_unavailable" } else { "control_not_found" });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let platform = state.senses.platform();
        let probe_target = target.clone();
        let gate = Arc::clone(state);
        let probe = tokio::task::spawn_blocking(move || -> Result<Option<accessibility::AccessibleControl>, &'static str> {
            let check = move || step_allowed(&gate, deadline, true);
            check()?;
            let Some(foreground) = platform.foreground() else { return Err("unknown_target") };
            accessibility::guard_target(&foreground.app, &foreground.title)?;
            if !accessibility::app_matches(&probe_target.app, &foreground.app) {
                return Err("wrong_app");
            }
            platform.find_control(&probe_target, &check)
        });
        let result = match tokio::time::timeout(remaining, probe).await {
            Ok(joined) => joined.map_err(|_| "accessibility_unavailable")?,
            Err(_) => return Err(if last_unavailable { "accessibility_unavailable" } else { "step_timeout" }),
        };
        match result {
            Ok(Some(_)) => return Ok(()),
            Ok(None) | Err("control_not_found") => {}
            // A restarted or briefly unavailable accessibility bus is retried until the bound.
            Err("accessibility_unavailable") => last_unavailable = true,
            Err(code) => return Err(code),
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Waits for one accessible control, then performs its semantic action (activate or text
/// replacement) within the step timeout. The platform confirms the semantic event; no names
/// or text are logged.
pub(crate) async fn run_accessible(state: &Arc<AppState>, target: &ControlTarget, text: Option<&str>) -> Result<(), &'static str> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    locate_accessible(state, target, deadline).await?;
    step_allowed(state, deadline, true)?;
    let platform = state.senses.platform();
    let target = target.clone();
    let typing = text.is_some();
    let text = text.map(str::to_string);
    let gate = Arc::clone(state);
    let action = tokio::task::spawn_blocking(move || -> Result<accessibility::ControlOutcome, &'static str> {
        let check = move || step_allowed(&gate, deadline, true);
        check()?;
        if let Some(text) = text { platform.set_control_text(&target, &text, &check) } else { platform.activate_control(&target, &check) }
    });
    let outcome = action.await.map_err(|_| "accessibility_unavailable")??;
    // A stop or sense change during the last action still fails the replay visibly.
    step_allowed(state, deadline, false)?;
    let expected = if typing { "text_set" } else { "activated" };
    if outcome.event == expected { Ok(()) } else { Err("action_failed") }
}

/// Replays one workflow: each OpenApp step launches and must come to the front; each Manual
/// step waits for Continue or Abort; each accessible step waits for its control and confirms
/// its semantic event.
pub(crate) async fn run_replay(state: Arc<AppState>, workflow: Workflow, dry_run: bool) {
    let mut error: Option<String> = None;
    for (index, step) in workflow.steps.iter().enumerate() {
        if state.workflows.should_stop() {
            error = Some("stopped".into());
            break;
        }
        if let Err(code) = replay_allowed(&state) {
            error = Some(code.into());
            break;
        }
        match step {
            WorkflowStep::OpenApp { app } => {
                state.workflows.set_current(index as u32, step.clone(), ReplayStatus::Running);
                if let Err(code) = state.workflows.launch(app) {
                    warning!("workflow {} open_app {app}: {code}", workflow.id);
                    error = Some(code);
                    break;
                }
                match wait_for_app(&state, app).await {
                    Ok(true) => {}
                    Ok(false) => {
                        error = Some("stopped".into());
                        break;
                    }
                    Err(code) => {
                        error = Some(code.into());
                        break;
                    }
                }
            }
            WorkflowStep::Manual { .. } if dry_run => {
                state.workflows.set_current(index as u32, step.clone(), ReplayStatus::Running);
            }
            WorkflowStep::Manual { .. } => {
                state.workflows.set_current(index as u32, step.clone(), ReplayStatus::WaitingManual);
                let started = Instant::now();
                loop {
                    if state.workflows.should_stop() {
                        error = Some("stopped".into());
                        break;
                    }
                    if let Err(code) = replay_allowed(&state) {
                        error = Some(code.into());
                        break;
                    }
                    if let Some(answer) = state.workflows.take_decision() {
                        if !answer {
                            error = Some("stopped".into());
                        }
                        break;
                    }
                    if started.elapsed() >= MANUAL_TIMEOUT {
                        error = Some("manual_timeout".into());
                        break;
                    }
                    tokio::time::sleep(POLL).await;
                }
                if error.is_some() {
                    break;
                }
                state.workflows.set_status(ReplayStatus::Running);
            }
            WorkflowStep::Activate { app, frame, role, name } => {
                state.workflows.set_current(index as u32, step.clone(), ReplayStatus::Running);
                let target = ControlTarget { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() };
                let result = if dry_run {
                    let deadline = Instant::now() + STEP_TIMEOUT;
                    locate_accessible(&state, &target, deadline).await
                } else {
                    run_accessible(&state, &target, None).await
                };
                if let Err(code) = result {
                    error = Some(code.into());
                    break;
                }
            }
            WorkflowStep::TypeText { app, frame, role, name, text } => {
                state.workflows.set_current(index as u32, step.clone(), ReplayStatus::Running);
                let target = ControlTarget { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() };
                let result = if dry_run {
                    let deadline = Instant::now() + STEP_TIMEOUT;
                    locate_accessible(&state, &target, deadline).await
                } else {
                    run_accessible(&state, &target, Some(text)).await
                };
                if let Err(code) = result {
                    error = Some(code.into());
                    break;
                }
            }
        }
    }
    if !dry_run
        && error.is_none()
        && let Some(outcome) = workflow.outcome.as_ref().filter(|outcome| outcome.check_foreground)
    {
        let expected = outcome.app.clone();
        let platform = state.senses.platform();
        let found = tokio::task::spawn_blocking(move || platform.focus_app()).await.unwrap_or(None);
        if !found.as_deref().is_some_and(|found| accessibility::app_matches(&expected, found)) {
            error = Some("outcome_not_met".into());
        }
    }
    let ok = error.is_none();
    if dry_run {
        info!("workflow {} dry run: {}", workflow.id, if ok { "targets found" } else { "failed" });
        let stopped = error.as_deref() == Some("stopped");
        state.workflows.finish(ok, error);
        if !stopped {
            state.life.task_done(ok);
        }
        return;
    }
    state.life.workflow_outcome(workflow.id, ok, error.clone());
    state.life.journal("workflow_replayed", &serde_json::json!({ "id": workflow.id, "ok": ok, "error": error }));
    if ok {
        info!("workflow {} replayed", workflow.id);
    }
    let stopped = error.as_deref() == Some("stopped");
    state.workflows.finish(ok, error);
    if !stopped {
        state.life.task_done(ok);
    }
}

fn clean_name(name: &str) -> Result<String, &'static str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        return Err("invalid_request");
    }
    Ok(name.to_string())
}

/// Validates a typed routine from the page: two to eight steps, app and manual steps only,
/// app-only routines need at least two distinct applications, and no coordinates/keystrokes.
pub(crate) fn clean_steps(steps: Vec<WorkflowStep>) -> Result<Vec<WorkflowStep>, &'static str> {
    if steps.len() < 2 || steps.len() > MAX_STEPS {
        return Err("workflow_too_short");
    }
    let mut clean = Vec::with_capacity(steps.len());
    for step in steps {
        match step {
            WorkflowStep::OpenApp { app } => {
                let app = app.trim();
                if app.is_empty() || app.chars().count() > MAX_APP_CHARS || app.chars().any(char::is_control) {
                    return Err("invalid_request");
                }
                clean.push(WorkflowStep::OpenApp { app: app.to_string() });
            }
            WorkflowStep::Manual { app, note } => {
                let app = app.trim();
                let note = note.trim();
                if app.is_empty()
                    || note.is_empty()
                    || app.chars().count() > MAX_APP_CHARS
                    || note.chars().count() > MAX_NOTE_CHARS
                    || app.chars().any(char::is_control)
                    || note.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                {
                    return Err("invalid_request");
                }
                clean.push(WorkflowStep::Manual { app: app.to_string(), note: note.to_string() });
            }
            WorkflowStep::Activate { app, frame, role, name } => {
                let target = ControlTarget { app, frame, role, name };
                accessibility::validate_target(&target, false)?;
                clean.push(WorkflowStep::Activate {
                    app: target.app.trim().to_string(),
                    frame: target.frame.trim().to_string(),
                    role: target.role.trim().to_string(),
                    name: target.name.trim().to_string(),
                });
            }
            WorkflowStep::TypeText { app, frame, role, name, text } => {
                let target = ControlTarget { app, frame, role, name };
                accessibility::validate_target(&target, true)?;
                if text.is_empty() {
                    return Err("workflow_text_missing");
                }
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("invalid_request");
                }
                clean.push(WorkflowStep::TypeText {
                    app: target.app.trim().to_string(),
                    frame: target.frame.trim().to_string(),
                    role: target.role.trim().to_string(),
                    name: target.name.trim().to_string(),
                    text,
                });
            }
        }
    }
    if clean.iter().all(|step| matches!(step, WorkflowStep::OpenApp { .. })) {
        let mut apps: Vec<String> = clean
            .iter()
            .filter_map(|step| match step {
                WorkflowStep::OpenApp { app } => Some(app.to_lowercase()),
                _ => None,
            })
            .collect();
        apps.sort();
        apps.dedup();
        if apps.len() < 2 {
            return Err("workflow_too_short");
        }
    }
    Ok(clean)
}

/// Validates a replay request and starts it in the background. Returns the stable error code
/// the interface words (`unknown_workflow`, `accessibility_off`, `accessibility_unavailable`,
/// `privacy_on`, `desktop_sense_off`, `workflow_busy`).
pub(crate) fn begin_replay(state: &Arc<AppState>, id: u64, dry_run: bool) -> Result<Workflow, &'static str> {
    let workflow = state.life.workflow(id).ok_or("unknown_workflow")?;
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err("privacy_on");
    }
    if !settings.senses.desktop {
        return Err("desktop_sense_off");
    }
    if Workflows::needs_accessibility(&workflow) {
        if !settings.senses.accessibility {
            return Err("accessibility_off");
        }
        if !state.senses.platform().accessibility_available() {
            return Err("accessibility_unavailable");
        }
    }
    if !state.workflows.begin(&workflow, dry_run) {
        return Err("workflow_busy");
    }
    let state_clone = Arc::clone(state);
    let running = workflow.clone();
    // Tauri's runtime is usable from a sync command (which runs on the main thread); a bare
    // `tokio::spawn` there panics with "no reactor running".
    tauri::async_runtime::spawn(async move {
        run_replay(state_clone, running, dry_run).await;
    });
    Ok(workflow)
}

fn start_replay(state: &Arc<AppState>, id: u64) -> Result<WorkflowsView, CmdError> {
    begin_replay(state, id, false).map_err(CmdError::new)?;
    Ok(view(state))
}

fn start_dry_run(state: &Arc<AppState>, id: u64) -> Result<WorkflowsView, CmdError> {
    begin_replay(state, id, true).map_err(CmdError::new)?;
    Ok(view(state))
}

/// Starts a replay for the `replay_workflow` skill after the skill's policy and approval have
/// been settled; the replay itself records its outcome and history in the host.
pub(crate) fn start_replay_for_skill(state: &Arc<AppState>, id: u64) -> Result<Workflow, &'static str> {
    begin_replay(state, id, false)
}

/// A stable fingerprint of a routine's identity and steps, used to keep a skill approval bound
/// to exactly the routine the person saw. An edit between the ask and the yes changes it.
pub(crate) fn workflow_fingerprint(workflow: &Workflow) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    workflow.name.hash(&mut hasher);
    workflow.steps.len().hash(&mut hasher);
    if let Ok(steps) = serde_json::to_string(&workflow.steps) {
        steps.hash(&mut hasher);
    }
    if let Some(outcome) = &workflow.outcome {
        outcome.app.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

fn record_start_in(state: &AppState, name: &str) -> Result<WorkflowsView, CmdError> {
    let name = clean_name(name).map_err(CmdError::new)?;
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err(CmdError::new("privacy_on"));
    }
    if !settings.senses.desktop {
        return Err(CmdError::new("desktop_sense_off"));
    }
    if state.life.recording_progress().is_some() {
        return Err(CmdError::new("workflow_busy"));
    }
    let platform = state.senses.platform();
    let start_app = platform.focus_app();
    state.life.start_workflow_recording(&name, start_app.as_deref()).map_err(|error| {
        warning!("could not start recording a workflow: {error:#}");
        CmdError::new("internal")
    })?;
    Ok(view(state))
}

fn record_stop_in(state: &AppState) -> Result<WorkflowsView, CmdError> {
    if state.life.recording_progress().is_none() {
        return Err(CmdError::new("workflow_not_recording"));
    }
    match state.life.stop_workflow_recording() {
        Ok(workflow) => {
            state.life.journal("workflow_recorded", &serde_json::json!({ "id": workflow.id, "steps": workflow.steps.len() }));
            Ok(view(state))
        }
        Err(error) => {
            let message = error.to_string();
            if message.contains("at least") {
                Err(CmdError::new("workflow_too_short"))
            } else {
                warning!("could not save the recorded workflow: {error:#}");
                Err(CmdError::new("internal"))
            }
        }
    }
}

fn save_in(state: &AppState, name: &str, steps: Vec<WorkflowStep>) -> Result<WorkflowsView, CmdError> {
    let name = clean_name(name).map_err(CmdError::new)?;
    let steps = clean_steps(steps).map_err(CmdError::new)?;
    let workflow = state.life.record_workflow_steps(&name, steps).map_err(|error| {
        warning!("could not save workflow {name:?}: {error:#}");
        CmdError::new("invalid_request")
    })?;
    state.life.journal("workflow_saved", &serde_json::json!({ "id": workflow.id, "steps": workflow.steps.len() }));
    Ok(view(state))
}

fn update_in(state: &AppState, id: u64, name: &str, steps: Vec<WorkflowStep>) -> Result<WorkflowsView, CmdError> {
    let name = clean_name(name).map_err(CmdError::new)?;
    let steps = clean_steps(steps).map_err(CmdError::new)?;
    if state.workflows.is_active() && state.workflows.replay().workflow_id == Some(id) {
        return Err(CmdError::new("workflow_busy"));
    }
    if state.life.workflow(id).is_none() {
        return Err(CmdError::new("unknown_workflow"));
    }
    state.life.update_workflow_steps(id, &name, steps).map_err(|error| {
        warning!("could not update workflow {id}: {error:#}");
        CmdError::new("invalid_request")
    })?;
    state.life.journal("workflow_updated", &serde_json::json!({ "id": id }));
    Ok(view(state))
}

fn delete_in(state: &AppState, id: u64) -> Result<WorkflowsView, CmdError> {
    if state.workflows.is_active() && state.workflows.replay().workflow_id == Some(id) {
        return Err(CmdError::new("workflow_busy"));
    }
    let removed = state.life.delete_workflow(id).map_err(|error| {
        warning!("could not delete workflow {id}: {error:#}");
        CmdError::new("internal")
    })?;
    if !removed {
        return Err(CmdError::new("unknown_workflow"));
    }
    state.life.journal("workflow_deleted", &serde_json::json!({ "id": id }));
    Ok(view(state))
}

#[tauri::command]
pub fn workflows_state(state: State<'_, Arc<AppState>>) -> WorkflowsView {
    view(&state)
}

#[tauri::command]
pub fn workflow_record_start(state: State<'_, Arc<AppState>>, name: String) -> Result<WorkflowsView, CmdError> {
    record_start_in(&state, &name)
}

#[tauri::command]
pub fn workflow_record_stop(state: State<'_, Arc<AppState>>) -> Result<WorkflowsView, CmdError> {
    record_stop_in(&state)
}

#[tauri::command]
pub fn workflow_record_cancel(state: State<'_, Arc<AppState>>) -> Result<WorkflowsView, CmdError> {
    state.life.cancel_workflow_recording();
    Ok(view(&state))
}

#[tauri::command]
pub fn workflow_save(state: State<'_, Arc<AppState>>, name: String, steps: Vec<WorkflowStep>) -> Result<WorkflowsView, CmdError> {
    save_in(&state, &name, steps)
}

#[tauri::command]
pub fn workflow_update(state: State<'_, Arc<AppState>>, id: u64, name: String, steps: Vec<WorkflowStep>) -> Result<WorkflowsView, CmdError> {
    update_in(&state, id, &name, steps)
}

#[tauri::command]
pub fn workflow_delete(state: State<'_, Arc<AppState>>, id: u64) -> Result<WorkflowsView, CmdError> {
    delete_in(&state, id)
}

#[tauri::command]
pub fn workflow_replay(state: State<'_, Arc<AppState>>, id: u64) -> Result<WorkflowsView, CmdError> {
    let state_arc = Arc::clone(&state);
    start_replay(&state_arc, id)
}

/// Checks each target of a routine without activating or typing anything (D-066); the
/// person starts the live replay afterwards when ready.
#[tauri::command]
pub fn workflow_dry_run(state: State<'_, Arc<AppState>>, id: u64) -> Result<WorkflowsView, CmdError> {
    let state_arc = Arc::clone(&state);
    start_dry_run(&state_arc, id)
}

/// Removes a draft prepared from a watched routine.
#[tauri::command]
pub fn workflow_draft_dismiss(state: State<'_, Arc<AppState>>, id: u64) -> Result<WorkflowsView, CmdError> {
    state.life.dismiss_workflow_draft(id);
    Ok(view(&state))
}

#[tauri::command]
pub fn workflow_replay_continue(state: State<'_, Arc<AppState>>) -> Result<WorkflowsView, CmdError> {
    if !state.workflows.continue_manual() {
        return Err(CmdError::new("no_waiting_step"));
    }
    Ok(view(&state))
}

#[tauri::command]
pub fn workflow_replay_abort(state: State<'_, Arc<AppState>>) -> Result<WorkflowsView, CmdError> {
    if !state.workflows.stop() {
        return Err(CmdError::new("no_replay"));
    }
    Ok(view(&state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::senses::Platform;
    use crate::senses::capture::{CameraFrame, Foreground, ScreenFrame};
    use crate::senses::plan::DesktopAction;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-workflows-{}", uuid::Uuid::new_v4()));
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

    fn state() -> (TempDir, Arc<AppState>) {
        let dir = TempDir::new();
        let state = Arc::new(AppState::new(dir.paths(), None).unwrap());
        (dir, state)
    }

    struct FocusPlatform {
        current: Arc<Mutex<Option<String>>>,
    }
    impl Platform for FocusPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            None
        }
        fn focus_app(&self) -> Option<String> {
            self.current.lock().unwrap_or_else(|p| p.into_inner()).clone()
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
    }

    /// A fake accessibility edge for replay tests: a foreground window, zero or more
    /// controls, and the actions performed.
    struct AccessPlatform {
        foreground: Mutex<Foreground>,
        controls: Vec<accessibility::AccessibleControl>,
        available: bool,
        activated: Mutex<Vec<ControlTarget>>,
        typed: Mutex<Vec<(ControlTarget, String)>>,
    }

    impl AccessPlatform {
        fn new(app: &str, title: &str, controls: Vec<accessibility::AccessibleControl>) -> Arc<AccessPlatform> {
            Arc::new(AccessPlatform {
                foreground: Mutex::new(Foreground { app: app.into(), title: title.into() }),
                controls,
                available: true,
                activated: Mutex::new(Vec::new()),
                typed: Mutex::new(Vec::new()),
            })
        }
    }

    impl Platform for AccessPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            Some(self.foreground.lock().unwrap_or_else(|p| p.into_inner()).clone())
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
            self.available
        }
        fn focused_control(
            &self,
            read_text: bool,
            check: accessibility::Check<'_>,
        ) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
            check()?;
            Ok(self.controls.first().cloned().map(|mut control| {
                if !read_text {
                    control.text = None;
                }
                control
            }))
        }
        fn find_control(
            &self,
            target: &ControlTarget,
            check: accessibility::Check<'_>,
        ) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
            check()?;
            Ok(self.controls.iter().find(|control| accessibility::target_matches(control, target)).cloned())
        }
        fn activate_control(&self, target: &ControlTarget, check: accessibility::Check<'_>) -> Result<accessibility::ControlOutcome, &'static str> {
            check()?;
            self.activated.lock().unwrap_or_else(|p| p.into_inner()).push(target.clone());
            Ok(accessibility::ControlOutcome { event: "activated" })
        }
        fn set_control_text(
            &self,
            target: &ControlTarget,
            text: &str,
            check: accessibility::Check<'_>,
        ) -> Result<accessibility::ControlOutcome, &'static str> {
            check()?;
            self.typed.lock().unwrap_or_else(|p| p.into_inner()).push((target.clone(), text.to_string()));
            Ok(accessibility::ControlOutcome { event: "text_set" })
        }
    }

    async fn wait_idle(state: &AppState) {
        for _ in 0..200 {
            if !state.workflows.is_active() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the replay never ended");
    }

    #[test]
    fn a_saved_workflow_lists_inspects_persists_and_deletes() {
        let (_dir, state) = state();
        let steps =
            vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::Manual { app: "editor".into(), note: "Open the notes file".into() }];
        let view = save_in(&state, " Morning ", steps).unwrap();
        assert_eq!(view.workflows.len(), 1);
        let workflow = &view.workflows[0];
        assert_eq!(workflow.name, "Morning");
        assert_eq!(workflow.steps.len(), 2);
        assert!(workflow.steps.iter().any(|s| matches!(s, WorkflowStep::Manual { note, .. } if note == "Open the notes file")));
        let export = state.life.export(state.now_unix()).unwrap();
        assert!(export.to_string().contains("Open the notes file"), "the typed route is in the export");
        let deleted = delete_in(&state, workflow.id).unwrap();
        assert!(deleted.workflows.is_empty());
        assert_eq!(delete_in(&state, workflow.id).unwrap_err().code, "unknown_workflow");
    }

    #[test]
    fn an_app_only_routine_needs_two_distinct_apps_and_accessible_steps_are_validated() {
        assert_eq!(clean_steps(vec![WorkflowStep::OpenApp { app: "terminal".into() }]).unwrap_err(), "workflow_too_short");
        assert_eq!(
            clean_steps(vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "terminal".into() },]).unwrap_err(),
            "workflow_too_short"
        );
        assert_eq!(
            clean_steps(vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "editor".into() },]).unwrap().len(),
            2
        );
        assert_eq!(
            clean_steps(vec![
                WorkflowStep::Manual { app: "editor".into(), note: "Type it yourself".into() },
                WorkflowStep::Manual { app: "editor".into(), note: "Close it".into() },
            ])
            .unwrap()
            .len(),
            2
        );
        let accessible = clean_steps(vec![
            WorkflowStep::OpenApp { app: "editor".into() },
            WorkflowStep::Activate { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: "Save".into() },
            WorkflowStep::TypeText { app: "editor".into(), frame: "Notes".into(), role: "text".into(), name: "Title".into(), text: "Morning".into() },
        ])
        .unwrap();
        assert_eq!(accessible.len(), 3);
        assert!(matches!(accessible[1], WorkflowStep::Activate { .. }));
        assert!(matches!(&accessible[2], WorkflowStep::TypeText { text, .. } if text == "Morning"));
        assert_eq!(
            clean_steps(vec![
                WorkflowStep::Manual { app: "editor".into(), note: "x".repeat(241) },
                WorkflowStep::Manual { app: "editor".into(), note: "Done".into() },
            ])
            .unwrap_err(),
            "invalid_request"
        );
        // Passwords are refused at save time, and an empty or oversized field is invalid.
        assert_eq!(
            clean_steps(vec![
                WorkflowStep::OpenApp { app: "editor".into() },
                WorkflowStep::TypeText {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "password text".into(),
                    name: "Password".into(),
                    text: "secret".into(),
                },
            ])
            .unwrap_err(),
            "invalid_request"
        );
        assert_eq!(
            clean_steps(vec![
                WorkflowStep::OpenApp { app: "editor".into() },
                WorkflowStep::Activate { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: " ".into() },
            ])
            .unwrap_err(),
            "invalid_request"
        );
        assert_eq!(
            clean_steps(vec![
                WorkflowStep::OpenApp { app: "editor".into() },
                WorkflowStep::TypeText {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "text".into(),
                    name: "Title".into(),
                    text: "x".repeat(2001),
                },
            ])
            .unwrap_err(),
            "invalid_request"
        );
    }

    #[test]
    fn recording_start_refuses_privacy_and_off_desktop_sense_and_a_short_stop_is_refused() {
        let (_dir, state) = state();
        state.life.update_settings(|s| s.privacy_mode = true).unwrap();
        assert_eq!(record_start_in(&state, "Morning").unwrap_err().code, "privacy_on");
        state
            .life
            .update_settings(|s| {
                s.privacy_mode = false;
                s.senses.desktop = false;
            })
            .unwrap();
        assert_eq!(record_start_in(&state, "Morning").unwrap_err().code, "desktop_sense_off");
        state.life.update_settings(|s| s.senses.desktop = true).unwrap();
        record_start_in(&state, "Morning").unwrap();
        assert_eq!(record_start_in(&state, "Other").unwrap_err().code, "workflow_busy");
        assert_eq!(record_stop_in(&state).unwrap_err().code, "workflow_too_short");
        assert!(view(&state).recording.is_none());
    }

    #[test]
    fn replay_refuses_privacy_mode_and_the_off_desktop_sense() {
        let (_dir, state) = state();
        let saved =
            save_in(&state, "Two apps", vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "editor".into() }])
                .unwrap();
        let id = saved.workflows[0].id;
        state.life.update_settings(|s| s.privacy_mode = true).unwrap();
        assert_eq!(start_replay(&state, id).unwrap_err().code, "privacy_on");
        state
            .life
            .update_settings(|s| {
                s.privacy_mode = false;
                s.senses.desktop = false;
            })
            .unwrap();
        assert_eq!(start_replay(&state, id).unwrap_err().code, "desktop_sense_off");
        assert!(!state.workflows.is_active());
    }

    #[tokio::test]
    async fn an_open_app_replay_launches_and_verifies_the_foreground_app() {
        let (_dir, state) = state();
        let saved_view =
            save_in(&state, "Two apps", vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "editor".into() }])
                .unwrap();
        let id = saved_view.workflows[0].id;
        let current = Arc::new(Mutex::new(None));
        state.senses.set_platform(Arc::new(FocusPlatform { current: Arc::clone(&current) }));
        let launched = Arc::new(Mutex::new(Vec::<String>::new()));
        let launched_clone = Arc::clone(&launched);
        let current_clone = Arc::clone(&current);
        state.workflows.set_launcher_for_test(move |app| {
            launched_clone.lock().unwrap_or_else(|p| p.into_inner()).push(app.to_string());
            *current_clone.lock().unwrap_or_else(|p| p.into_inner()) = Some(app.to_string());
            Ok(())
        });
        start_replay(&state, id).unwrap();
        wait_idle(&state).await;
        assert_eq!(launched.lock().unwrap().as_slice(), ["terminal", "editor"]);
        let finished = state.workflows.replay();
        assert_eq!(finished.status, ReplayStatus::Done);
        assert_eq!(finished.error, None);
        let saved = view(&state).workflows;
        assert_eq!(saved[0].runs, 1);
        assert_eq!(saved[0].successes, 1);
        assert_eq!(saved[0].failures, 0);
        assert!(saved[0].last_run.is_some());
    }

    #[tokio::test]
    async fn accessible_steps_need_the_sense_and_replay_with_verified_events() {
        let (_dir, state) = state();
        let saved = save_in(
            &state,
            "Accessible",
            vec![
                WorkflowStep::Activate { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: "Save".into() },
                WorkflowStep::TypeText {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "text".into(),
                    name: "Title".into(),
                    text: "Morning notes".into(),
                },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;

        // The accessibility sense is off by default; the replay refuses before starting.
        assert_eq!(start_replay(&state, id).unwrap_err().code, "accessibility_off");
        state.life.update_settings(|s| s.senses.accessibility = true).unwrap();
        // A sense on a machine without an accessibility tree refuses visibly.
        let mut unavailable = AccessPlatform::new("editor", "Notes", Vec::new());
        Arc::get_mut(&mut unavailable).expect("sole owner").available = false;
        state.senses.set_platform(unavailable);
        assert_eq!(start_replay(&state, id).unwrap_err().code, "accessibility_unavailable");

        let controls = vec![
            accessibility::AccessibleControl {
                app: "editor".into(),
                frame: "Notes".into(),
                role: "button".into(),
                name: "Save".into(),
                editable: false,
                secure: false,
                text: None,
            },
            accessibility::AccessibleControl {
                app: "editor".into(),
                frame: "Notes".into(),
                role: "text".into(),
                name: "Title".into(),
                editable: true,
                secure: false,
                text: Some("".into()),
            },
        ];
        let platform = AccessPlatform::new("editor", "Notes", controls);
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        start_replay(&state, id).unwrap();
        wait_idle(&state).await;
        let finished = state.workflows.replay();
        assert_eq!(finished.status, ReplayStatus::Done, "{:?}", finished.error);
        assert_eq!(finished.error, None);
        let activated = platform.activated.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(activated.len(), 1);
        assert_eq!((activated[0].role.as_str(), activated[0].name.as_str()), ("button", "Save"));
        let typed = platform.typed.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(typed.len(), 1);
        assert_eq!((typed[0].0.name.as_str(), typed[0].1.as_str()), ("Title", "Morning notes"));
        assert_eq!(view(&state).workflows[0].successes, 1);
    }

    #[tokio::test]
    async fn a_dry_run_checks_each_target_without_acting_and_leaves_no_history() {
        let (_dir, state) = state();
        state.life.update_settings(|s| s.senses.accessibility = true).unwrap();
        let saved = save_in(
            &state,
            "Checked",
            vec![
                WorkflowStep::Activate { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: "Save".into() },
                WorkflowStep::Manual { app: "editor".into(), note: "Check it".into() },
                WorkflowStep::TypeText {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "text".into(),
                    name: "Title".into(),
                    text: "Morning".into(),
                },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;
        let controls = vec![
            accessibility::AccessibleControl {
                app: "editor".into(),
                frame: "Notes".into(),
                role: "button".into(),
                name: "Save".into(),
                editable: false,
                secure: false,
                text: None,
            },
            accessibility::AccessibleControl {
                app: "editor".into(),
                frame: "Notes".into(),
                role: "text".into(),
                name: "Title".into(),
                editable: true,
                secure: false,
                text: Some(String::new()),
            },
        ];
        let platform = AccessPlatform::new("editor", "Notes", controls);
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        start_dry_run(&state, id).unwrap();
        wait_idle(&state).await;
        let finished = state.workflows.replay();
        assert_eq!(finished.status, ReplayStatus::Done, "{:?}", finished.error);
        assert!(finished.dry_run, "the finished view still says it was a dry run");
        assert!(platform.activated.lock().unwrap_or_else(|p| p.into_inner()).is_empty(), "a dry run activates nothing");
        assert!(platform.typed.lock().unwrap_or_else(|p| p.into_inner()).is_empty(), "a dry run types nothing");
        let workflow = view(&state).workflows.into_iter().find(|workflow| workflow.id == id).unwrap();
        assert_eq!((workflow.runs, workflow.successes, workflow.failures), (0, 0, 0), "a check is not a replay");
    }

    #[tokio::test]
    async fn privacy_during_an_accessible_replay_stops_it_before_acting() {
        let (_dir, state) = state();
        state.life.update_settings(|s| s.senses.accessibility = true).unwrap();
        let saved = save_in(
            &state,
            "Waiting",
            vec![
                WorkflowStep::Activate { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: "Save".into() },
                WorkflowStep::TypeText {
                    app: "editor".into(),
                    frame: "Notes".into(),
                    role: "text".into(),
                    name: "Title".into(),
                    text: "Morning".into(),
                },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;
        let platform = AccessPlatform::new("editor", "Notes", Vec::new());
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        start_replay(&state, id).unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(state.workflows.is_active(), "the replay is waiting for its control");
        state.life.apply_for_test(buddy_core::Command::Privacy(true));
        wait_idle(&state).await;
        let failed = state.workflows.replay();
        assert_eq!(failed.status, ReplayStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("privacy_on"));
        assert!(platform.activated.lock().unwrap().is_empty(), "nothing ran after privacy turned on");
        assert!(platform.typed.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_accessible_replay_refuses_a_sensitive_foreground_and_a_missing_control() {
        let (_dir, state) = state();
        state.life.update_settings(|s| s.senses.accessibility = true).unwrap();
        let saved = save_in(
            &state,
            "Blocked",
            vec![
                WorkflowStep::Activate { app: "editor".into(), frame: "Terminal".into(), role: "button".into(), name: "Save".into() },
                WorkflowStep::Activate { app: "editor".into(), frame: "Terminal".into(), role: "button".into(), name: "Cancel".into() },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;
        // A terminal in front is refused by the sensitive-target gate even if a control name matches.
        let platform = AccessPlatform::new("gnome-terminal", "Terminal", vec![]);
        state.senses.set_platform(Arc::clone(&platform) as Arc<dyn Platform>);
        start_replay(&state, id).unwrap();
        wait_idle(&state).await;
        let failed = state.workflows.replay();
        assert_eq!(failed.status, ReplayStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("blocked_target"));
        assert!(platform.activated.lock().unwrap().is_empty(), "nothing was activated");
    }

    #[tokio::test]
    async fn a_manual_step_waits_for_continue_and_abort_stops_the_replay() {
        let (_dir, state) = state();
        let saved_view = save_in(
            &state,
            "Manual",
            vec![
                WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                WorkflowStep::Manual { app: "browser".into(), note: "Do B".into() },
            ],
        )
        .unwrap();
        let id = saved_view.workflows[0].id;
        // The manual routine ends in the browser; the platform reports it in front.
        let current = Arc::new(Mutex::new(Some("browser".to_string())));
        state.senses.set_platform(Arc::new(FocusPlatform { current }));
        start_replay(&state, id).unwrap();
        for _ in 0..100 {
            if state.workflows.replay().status == ReplayStatus::WaitingManual {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state.workflows.replay().status, ReplayStatus::WaitingManual);
        assert!(state.workflows.continue_manual());
        for _ in 0..100 {
            if state.workflows.replay().status == ReplayStatus::WaitingManual && state.workflows.replay().step_index == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(state.workflows.replay().step_index, 1);
        assert!(state.workflows.stop());
        wait_idle(&state).await;
        assert_eq!(state.workflows.replay().status, ReplayStatus::Stopped);
        let saved = view(&state).workflows;
        assert_eq!((saved[0].runs, saved[0].successes, saved[0].failures), (1, 0, 1));
        assert!(!state.workflows.continue_manual(), "no manual step is waiting after the stop");
    }

    #[test]
    fn replay_launches_from_a_sync_command_context_without_a_tokio_reactor() {
        let (_dir, state) = state();
        let saved = save_in(
            &state,
            "Manual",
            vec![
                WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                WorkflowStep::Manual { app: "terminal".into(), note: "Do B".into() },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;
        // A Tauri sync command runs outside any Tokio context; starting must still work.
        start_replay(&state, id).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.workflows.replay().status != ReplayStatus::WaitingManual {
            assert!(Instant::now() < deadline, "the replay never reached its manual step");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(state.workflows.stop());
        let deadline = Instant::now() + Duration::from_secs(3);
        while state.workflows.is_active() {
            assert!(Instant::now() < deadline, "the stopped replay never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(state.workflows.replay().status, ReplayStatus::Stopped);
    }

    #[test]
    fn a_saved_routine_is_edited_with_its_history_kept() {
        let (_dir, state) = state();
        let saved =
            save_in(&state, "First", vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "editor".into() }]).unwrap();
        let id = saved.workflows[0].id;
        state.life.workflow_outcome(id, true, None);
        let updated = update_in(
            &state,
            id,
            " Second ",
            vec![WorkflowStep::Manual { app: "terminal".into(), note: "Run the build".into() }, WorkflowStep::OpenApp { app: "browser".into() }],
        )
        .unwrap();
        let workflow = &updated.workflows[0];
        assert_eq!(workflow.id, id);
        assert_eq!(workflow.name, "Second");
        assert_eq!((workflow.runs, workflow.successes), (1, 1));
        assert_eq!(workflow.outcome.as_ref().unwrap().app, "browser");
        assert_eq!(workflow.context.apps, vec!["terminal", "browser"]);
        assert_eq!(
            update_in(&state, 999, "X", vec![WorkflowStep::OpenApp { app: "a".into() }, WorkflowStep::OpenApp { app: "b".into() }]).unwrap_err().code,
            "unknown_workflow"
        );
        assert_eq!(
            update_in(&state, id, "X", vec![WorkflowStep::OpenApp { app: "a".into() }]).unwrap_err().code,
            "workflow_too_short",
            "an app-only routine still needs two different apps"
        );
    }

    #[tokio::test]
    async fn a_replay_that_does_not_end_in_the_intended_app_fails_visibly() {
        let (_dir, app_state) = state();
        let saved = save_in(
            &app_state,
            "Manual ending",
            vec![
                WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                WorkflowStep::Manual { app: "browser".into(), note: "Do B".into() },
            ],
        )
        .unwrap();
        let id = saved.workflows[0].id;
        // The person finishes the steps but the foreground is another app (terminal).
        let current = Arc::new(Mutex::new(Some("terminal".to_string())));
        app_state.senses.set_platform(Arc::new(FocusPlatform { current }));
        start_replay(&app_state, id).unwrap();
        for _ in 0..100 {
            if app_state.workflows.replay().status == ReplayStatus::WaitingManual {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app_state.workflows.continue_manual());
        for _ in 0..100 {
            if app_state.workflows.replay().status == ReplayStatus::WaitingManual && app_state.workflows.replay().step_index == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app_state.workflows.continue_manual());
        wait_idle(&app_state).await;
        let finished = app_state.workflows.replay();
        assert_eq!(finished.status, ReplayStatus::Failed);
        assert_eq!(finished.error.as_deref(), Some("outcome_not_met"));
        let rows = view(&app_state).workflows;
        assert_eq!((rows[0].failures, rows[0].history.len()), (1, 1));
    }
}
