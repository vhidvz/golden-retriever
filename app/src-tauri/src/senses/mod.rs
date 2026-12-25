//! Desktop senses and control (D-042): screen/camera/microphone capture, a local voice
//! pipeline, and a vision-guided desktop agent with an approval gate and stop control.
//!
//! The shell owns every OS call. Pure rules live in [`plan`] and [`voice`]; capture, input,
//! audio and the agent loop are isolated here. Model calls go only through the existing
//! routes (local runtime or the configured model gateway); no other service is used.

pub mod accessibility;
pub mod agent;
pub mod audio;
pub mod capture;
pub mod commands;
pub mod desktop;
pub mod glance;
pub mod input;
pub mod plan;
pub mod presence;
pub mod rewind;
pub mod signals;
pub mod system;
pub mod voice;

use crate::life::Life;
use crate::log::warning;
use plan::{DesktopAction, Plan, PlanConfidence};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// How long a pending plan waits for an answer before it lapses.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);
/// How long one approval covers later rounds of the same task.
pub const APPROVED_TASK: Duration = Duration::from_secs(900);
/// How many finished utterances may wait for the transcription loop.
const MAX_PENDING_UTTERANCES: usize = 4;
/// How long a pet-to-talk window waits for the one utterance (D-064).
pub const PET_TALK_WINDOW: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Listening,
    Thinking,
    AwaitingApproval,
    Executing,
    Done,
    Stopped,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct PendingPlanView {
    pub request: String,
    pub round: u32,
    pub risky: bool,
    pub say: Option<String>,
    pub confidence: PlanConfidence,
    pub actions: Vec<DesktopAction>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelChoice {
    pub route: String,
    pub model: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SensesCapabilities {
    pub screen: bool,
    pub camera: bool,
    pub microphone: bool,
    pub accessibility: bool,
}

/// The focused control as the Senses page shows it: app, role and name only, never its text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FocusedControlView {
    pub app: String,
    pub role: String,
    pub name: String,
}

/// The system sense as the Senses page shows it: a short reading, never content.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SystemView {
    pub idle_secs: Option<u64>,
    pub locked: Option<bool>,
    pub load_percent: Option<u8>,
}

impl From<&system::SystemReading> for SystemView {
    fn from(reading: &system::SystemReading) -> SystemView {
        SystemView {
            idle_secs: reading.idle_secs.filter(|value| value.is_finite()).map(|value| value.max(0.0).round() as u64),
            locked: reading.locked,
            load_percent: reading.load.map(|value| (value.clamp(0.0, 1.0) * 100.0).round() as u8),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SensesView {
    pub senses: buddy_core::Senses,
    /// The last system reading while the system sense is on; all unknown otherwise.
    pub system: SystemView,
    /// The last screen glance summary while it is fresh (five minutes at most).
    pub last_glance: Option<String>,
    /// Movement-only camera presence while the camera sense is on; unknown otherwise.
    pub presence: Option<bool>,
    /// The focused accessible control while the accessibility sense is on; never its text.
    pub focused_control: Option<FocusedControlView>,
    /// The memory-only typing context note while fresh; never the field's text.
    pub context_note: Option<buddy_core::perception::ContextReport>,
    pub privacy: bool,
    pub desktop_control: bool,
    pub desktop_listen: bool,
    /// Whether a pet-to-talk one-utterance listening window is open now (D-064).
    pub pet_talk: bool,
    /// The local interpreter's last conversational answer for pet-to-talk, memory only.
    pub pet_talk_reply: Option<String>,
    pub camera_vision: bool,
    pub vision_route: String,
    pub vision_model: String,
    pub audio_model: String,
    pub state: AgentState,
    pub last_error: Option<String>,
    pub last_say: Option<String>,
    pub last_heard: Option<String>,
    pub last_rounds: u32,
    pub last_actions: Vec<String>,
    pub pending: Option<PendingPlanView>,
    /// What the last desktop task can still rewind (D-069): counts and limits only.
    pub rewind: Option<rewind::RewindView>,
    /// Content-free signal listeners, availability and learned shapes (OQ-32).
    pub signals: signals::SignalsView,
    pub audio_level: f64,
    pub audio_active: bool,
    pub audio_error: Option<String>,
    pub capabilities: SensesCapabilities,
    pub vision_models: Vec<ModelChoice>,
    pub audio_models: Vec<ModelChoice>,
}

/// The OS edge the senses and the agent need. RealPlatform calls xcap/nokhwa/enigo; tests
/// substitute a fake so the loop runs without a screen, camera or pointer.
pub trait Platform: Send + Sync {
    fn capture_screen(&self) -> Result<capture::ScreenFrame, String>;
    fn capture_camera(&self) -> Result<capture::CameraFrame, String>;
    fn foreground(&self) -> Option<capture::Foreground>;
    /// The current pointer position in screen pixels, when the platform can read it.
    /// `None` means "cannot tell", never "did not move".
    fn pointer_position(&self) -> Option<(i32, i32)> {
        None
    }
    /// One raw pointer reading for the content-free click signal (position, screen size and
    /// button bitmask). `None` means this platform/session has no honest source.
    fn pointer_sample(&self) -> Option<signals::PointerSample> {
        None
    }
    /// The focused application's name only, for the habit engine.
    fn focus_app(&self) -> Option<String> {
        self.foreground().map(|foreground| foreground.app)
    }
    fn execute(&self, action: &DesktopAction, cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String>;
    fn release(&self);
    fn screen_available(&self) -> bool;
    fn camera_available(&self) -> bool;
    /// Idle time, lock state and load; no content. A fake platform overrides this.
    fn system_reading(&self) -> system::SystemReading {
        system::read_platform()
    }
    /// Whether the focused application is full-screen; `None` when no reading is possible.
    fn fullscreen(&self) -> Option<bool> {
        None
    }
    /// A coarse luminance grid from the camera for movement-only presence; a fake platform
    /// overrides this.
    fn presence_grid(&self) -> Result<Vec<f32>, String> {
        Err("camera unavailable".into())
    }
    /// Whether an accessibility tree can be read and operated (FR-SENSE-6).
    fn accessibility_available(&self) -> bool {
        false
    }
    /// The focused accessible control. `read_text` is true only when the context sense is
    /// sampling, so the field's text is never read while that sense is off. `check` returns
    /// the stable code to stop with when replay is stopped, timed out or a sense turns off.
    fn focused_control(&self, _read_text: bool, _check: accessibility::Check<'_>) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
        Err("accessibility_unavailable")
    }
    /// Brings the named window back to the front (best effort, D-069); an unavailable
    /// platform reports it instead of guessing.
    fn focus_window(&self, _app: &str, _title: &str) -> Result<(), String> {
        Err("focus_unavailable".into())
    }
    /// A control by its semantic locator (app, frame, role, name); metadata only.
    fn find_control(
        &self,
        _target: &accessibility::ControlTarget,
        _check: accessibility::Check<'_>,
    ) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
        Err("accessibility_unavailable")
    }
    /// Performs the control's semantic activate/press/toggle/select action.
    fn activate_control(
        &self,
        _target: &accessibility::ControlTarget,
        _check: accessibility::Check<'_>,
    ) -> Result<accessibility::ControlOutcome, &'static str> {
        Err("accessibility_unavailable")
    }
    /// Replaces an editable control's text and confirms insertion.
    fn set_control_text(
        &self,
        _target: &accessibility::ControlTarget,
        _text: &str,
        _check: accessibility::Check<'_>,
    ) -> Result<accessibility::ControlOutcome, &'static str> {
        Err("accessibility_unavailable")
    }
}

pub struct RealPlatform;

impl Platform for RealPlatform {
    fn capture_screen(&self) -> Result<capture::ScreenFrame, String> {
        capture::capture_screen()
    }
    fn capture_camera(&self) -> Result<capture::CameraFrame, String> {
        capture::capture_camera()
    }
    fn foreground(&self) -> Option<capture::Foreground> {
        capture::foreground()
    }
    fn pointer_position(&self) -> Option<(i32, i32)> {
        input::pointer_position()
    }
    fn pointer_sample(&self) -> Option<signals::PointerSample> {
        signals::platform_pointer_sample()
    }
    fn focus_app(&self) -> Option<String> {
        capture::focus_app()
    }
    fn fullscreen(&self) -> Option<bool> {
        capture::fullscreen()
    }
    fn presence_grid(&self) -> Result<Vec<f32>, String> {
        capture::capture_camera_grid()
    }
    fn execute(&self, action: &DesktopAction, cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
        input::execute(action, cancel)
    }
    fn release(&self) {
        input::release_all();
    }
    fn screen_available(&self) -> bool {
        capture::screen_available()
    }
    fn camera_available(&self) -> bool {
        capture::camera_available()
    }
    fn accessibility_available(&self) -> bool {
        accessibility::available()
    }
    fn focus_window(&self, app: &str, title: &str) -> Result<(), String> {
        capture::focus_window(app, title)
    }
    fn focused_control(&self, read_text: bool, check: accessibility::Check<'_>) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
        accessibility::focused_control(read_text, check)
    }
    fn find_control(
        &self,
        target: &accessibility::ControlTarget,
        check: accessibility::Check<'_>,
    ) -> Result<Option<accessibility::AccessibleControl>, &'static str> {
        accessibility::find_control(target, check)
    }
    fn activate_control(
        &self,
        target: &accessibility::ControlTarget,
        check: accessibility::Check<'_>,
    ) -> Result<accessibility::ControlOutcome, &'static str> {
        accessibility::activate(target, check)
    }
    fn set_control_text(
        &self,
        target: &accessibility::ControlTarget,
        text: &str,
        check: accessibility::Check<'_>,
    ) -> Result<accessibility::ControlOutcome, &'static str> {
        accessibility::set_text(target, text, check)
    }
}

/// A task's cancellation token: a flag checked by the executor and a Notify that wakes the
/// model stream and the approval waiter.
pub struct TaskCancel {
    stopped: AtomicBool,
    pub notify: Arc<Notify>,
}

impl TaskCancel {
    pub fn new() -> Arc<TaskCancel> {
        Arc::new(TaskCancel { stopped: AtomicBool::new(false), notify: Arc::new(Notify::new()) })
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        self.notify.notify_one();
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Approved,
    Denied,
}

struct Pending {
    view: PendingPlanView,
}

struct Runtime {
    state: AgentState,
    last_error: Option<String>,
    last_say: Option<String>,
    last_heard: Option<String>,
    last_rounds: u32,
    last_actions: Vec<String>,
    pending: Option<Pending>,
    /// The last task's rewind plan, in memory only (D-069).
    rewind: Option<rewind::RewindPlan>,
    /// True while a rewind is restoring fields or focusing a window, so no new task starts
    /// concurrently and a second rewind is refused.
    rewinding: bool,
    decision: Option<Decision>,
    cancel: Option<Arc<TaskCancel>>,
    current_task: Option<u64>,
    busy: bool,
    approved_task: Option<u64>,
    approved_until: Option<Instant>,
    audio_level: f64,
    audio_active: bool,
    audio_error: Option<String>,
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime {
            state: AgentState::Idle,
            last_error: None,
            last_say: None,
            last_heard: None,
            last_rounds: 0,
            last_actions: Vec::new(),
            pending: None,
            rewind: None,
            rewinding: false,
            decision: None,
            cancel: None,
            current_task: None,
            busy: false,
            approved_task: None,
            approved_until: None,
            audio_level: 0.0,
            audio_active: false,
            audio_error: None,
        }
    }
}

#[derive(Default)]
struct AudioController {
    stop: Option<Arc<AtomicBool>>,
    handle: Option<JoinHandle<()>>,
}

/// A copy of the runtime state for the view and the agent loop.
#[derive(Clone, Debug)]
pub struct RuntimeView {
    pub state: AgentState,
    pub last_error: Option<String>,
    pub last_say: Option<String>,
    pub last_heard: Option<String>,
    pub last_rounds: u32,
    pub last_actions: Vec<String>,
    pub pending: Option<PendingPlanView>,
    pub audio_level: f64,
    pub audio_active: bool,
    pub audio_error: Option<String>,
}

/// One open pet-to-talk window: the deadline, and the last utterance sequence that existed
/// when the gesture was made, so a transcript from before the gesture cannot consume it.
#[derive(Clone, Copy)]
struct PetTalkWindow {
    after_seq: u64,
    until: Instant,
}

pub struct SensesHost {
    pub life: Arc<Life>,
    platform: RwLock<Arc<dyn Platform>>,
    runtime: Mutex<Runtime>,
    audio: Mutex<AudioController>,
    utterances: Mutex<VecDeque<(u64, Vec<u8>)>>,
    /// Pet-to-talk: the open one-utterance window and the utterance sequence at the gesture
    /// (D-064), and the interpreter's last answer (memory only).
    pet_talk: Mutex<Option<PetTalkWindow>>,
    utterance_seq: AtomicU64,
    pet_talk_reply: Mutex<Option<String>>,
    /// Bumped on every open and every cancel (privacy, quiet, the microphone switch, another
    /// pet), so an interpreter call in flight can tell its window is gone (D-064).
    pet_talk_gen: AtomicU64,
    /// Bumped by a pet-to-talk open so the capture thread resets its VAD and drops speech
    /// that began before the gesture.
    audio_reset: Arc<AtomicU64>,
    caps: Mutex<HashMap<String, Vec<String>>>,
    caps_fetched: Mutex<Option<Instant>>,
    hardware: Mutex<Option<(Instant, SensesCapabilities)>>,
    system: Mutex<system::SystemReading>,
    presence: Mutex<Option<bool>>,
    focused_control: Mutex<Option<FocusedControlView>>,
    /// Which content-free signal sources this session can read, and the last focused control
    /// seen by the activation listener (memory only; never raw text or history).
    signal_availability: Mutex<signals::SignalAvailability>,
    activation: Mutex<signals::ActivationTracker>,
    next_task: AtomicU64,
}

impl SensesHost {
    pub fn new(life: Arc<Life>, platform: Arc<dyn Platform>) -> Arc<SensesHost> {
        Arc::new(SensesHost {
            life,
            platform: RwLock::new(platform),
            runtime: Mutex::new(Runtime::default()),
            audio: Mutex::new(AudioController::default()),
            utterances: Mutex::new(VecDeque::new()),
            pet_talk: Mutex::new(None),
            utterance_seq: AtomicU64::new(0),
            pet_talk_reply: Mutex::new(None),
            pet_talk_gen: AtomicU64::new(0),
            audio_reset: Arc::new(AtomicU64::new(0)),
            caps: Mutex::new(HashMap::new()),
            caps_fetched: Mutex::new(None),
            hardware: Mutex::new(None),
            system: Mutex::new(system::SystemReading::unavailable()),
            presence: Mutex::new(None),
            focused_control: Mutex::new(None),
            signal_availability: Mutex::new(signals::SignalAvailability::default()),
            activation: Mutex::new(signals::ActivationTracker::new()),
            next_task: AtomicU64::new(1),
        })
    }

    pub fn platform(&self) -> Arc<dyn Platform> {
        Arc::clone(&self.platform.read().unwrap_or_else(|p| p.into_inner()))
    }

    /// The latest system reading for the Senses page; unknown while the sense is off.
    pub fn system_reading(&self) -> system::SystemReading {
        self.system.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_system_reading(&self, reading: system::SystemReading) {
        *self.system.lock().unwrap_or_else(|p| p.into_inner()) = reading;
    }

    pub fn clear_system_reading(&self) {
        *self.system.lock().unwrap_or_else(|p| p.into_inner()) = system::SystemReading::unavailable();
    }

    /// The latest movement-only presence reading while the camera sense is on; unknown otherwise.
    pub fn presence(&self) -> Option<bool> {
        *self.presence.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_presence(&self, present: Option<bool>) {
        *self.presence.lock().unwrap_or_else(|p| p.into_inner()) = present;
    }

    /// The last focused accessible control reading while the accessibility sense is on.
    pub fn focused_control(&self) -> Option<FocusedControlView> {
        self.focused_control.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_focused_control(&self, control: Option<FocusedControlView>) {
        *self.focused_control.lock().unwrap_or_else(|p| p.into_inner()) = control;
    }

    pub fn clear_focused_control(&self) {
        *self.focused_control.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Which content-free signal sources this session can read (pointer probe and the rest).
    pub fn signal_availability(&self) -> signals::SignalAvailability {
        self.signal_availability.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_pointer_click_available(&self, available: bool) {
        self.signal_availability.lock().unwrap_or_else(|p| p.into_inner()).pointer_click = available;
    }

    /// One focused accessible control for the activation listener: a coarse step only when it
    /// differs from the last one, keeping no raw name and no field text.
    pub fn observe_activation(&self, control: Option<&accessibility::AccessibleControl>) -> Option<buddy_core::CoarseStep> {
        self.activation.lock().unwrap_or_else(|p| p.into_inner()).observe(control)
    }

    pub fn reset_activation(&self) {
        self.activation.lock().unwrap_or_else(|p| p.into_inner()).reset();
    }

    #[cfg(test)]
    pub(crate) fn set_platform(&self, platform: Arc<dyn Platform>) {
        *self.platform.write().unwrap_or_else(|p| p.into_inner()) = platform;
    }

    fn runtime(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn runtime_view(&self) -> RuntimeView {
        let r = self.runtime();
        RuntimeView {
            state: r.state,
            last_error: r.last_error.clone(),
            last_say: r.last_say.clone(),
            last_heard: r.last_heard.clone(),
            last_rounds: r.last_rounds,
            last_actions: r.last_actions.clone(),
            pending: r.pending.as_ref().map(|p| p.view.clone()),
            audio_level: r.audio_level,
            audio_active: r.audio_active,
            audio_error: r.audio_error.clone(),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.runtime().busy
    }

    pub fn cancel_token(&self) -> Option<Arc<TaskCancel>> {
        self.runtime().cancel.clone()
    }

    /// Starts a new task if none is running. Clears the previous task's outcome, approval and
    /// pending plan; returns the task id and its cancellation token.
    pub fn begin_task(&self) -> Option<(u64, Arc<TaskCancel>)> {
        let mut r = self.runtime();
        if r.busy || r.rewinding {
            return None;
        }
        let id = self.next_task.fetch_add(1, Ordering::SeqCst);
        let cancel = TaskCancel::new();
        r.busy = true;
        r.current_task = Some(id);
        r.state = AgentState::Thinking;
        r.last_error = None;
        r.last_say = None;
        r.last_rounds = 0;
        r.last_actions.clear();
        r.pending = None;
        r.rewind = None;
        r.decision = None;
        r.approved_task = None;
        r.approved_until = None;
        r.cancel = Some(Arc::clone(&cancel));
        Some((id, cancel))
    }

    pub fn finish_task(&self, task_id: u64, state: AgentState, error: Option<String>) {
        self.finish_task_with_rewind(task_id, state, error, None);
    }

    /// Finishes a task and installs its rewind plan under the same lock, so no task can start
    /// between releasing busy and storing the plan (D-069).
    pub(crate) fn finish_task_with_rewind(&self, task_id: u64, state: AgentState, error: Option<String>, rewind: Option<rewind::RewindPlan>) {
        let mut r = self.runtime();
        if r.current_task != Some(task_id) {
            return;
        }
        r.busy = false;
        r.state = state;
        if let Some(code) = error {
            r.last_error = Some(code);
        }
        r.pending = None;
        r.decision = None;
        if let Some(plan) = rewind {
            r.rewind = Some(plan);
        }
        if matches!(state, AgentState::Done | AgentState::Stopped | AgentState::Error) {
            r.cancel = None;
        }
    }

    /// Marks a rewind in progress; false when a task or another rewind is already running.
    pub(crate) fn begin_rewind(&self) -> bool {
        let mut r = self.runtime();
        if r.busy || r.rewinding {
            return false;
        }
        r.rewinding = true;
        true
    }

    pub(crate) fn end_rewind(&self) {
        self.runtime().rewinding = false;
    }

    pub fn set_state(&self, task_id: u64, state: AgentState) {
        let mut r = self.runtime();
        if r.current_task == Some(task_id) {
            r.state = state;
        }
    }

    pub fn set_last_say(&self, say: Option<String>) {
        self.runtime().last_say = say;
    }

    pub fn set_round(&self, round: u32) {
        self.runtime().last_rounds = round;
    }

    pub fn set_last_actions(&self, actions: Vec<String>) {
        self.runtime().last_actions = actions;
    }

    pub fn set_last_heard(&self, text: Option<String>) {
        self.runtime().last_heard = text.map(|t| t.chars().take(2000).collect());
    }

    pub fn set_last_error(&self, code: Option<&str>) {
        self.runtime().last_error = code.map(str::to_string);
    }

    /// Stores the last task's rewind plan (memory only) and its panel view.
    #[cfg(test)]
    pub(crate) fn set_rewind(&self, plan: rewind::RewindPlan) {
        self.runtime().rewind = Some(plan);
    }

    pub(crate) fn clear_rewind(&self) {
        self.runtime().rewind = None;
    }

    pub(crate) fn rewind_view(&self) -> Option<rewind::RewindView> {
        self.runtime().rewind.as_ref().map(|plan| plan.view())
    }

    pub(crate) fn take_rewind(&self) -> Option<rewind::RewindPlan> {
        self.runtime().rewind.take()
    }

    /// Stops any running task or pending approval, releases input and marks the state.
    pub fn stop(&self) {
        let token = {
            let mut r = self.runtime();
            r.decision = Some(Decision::Denied);
            if r.pending.is_some() || r.busy {
                r.state = AgentState::Stopped;
            }
            r.cancel.clone()
        };
        if let Some(token) = token {
            token.stop();
        }
        self.platform().release();
    }

    /// Answers the pending plan. A second answer or a stale one is refused.
    pub fn approve(&self) -> bool {
        let mut r = self.runtime();
        if r.pending.is_some() && r.state == AgentState::AwaitingApproval {
            r.decision = Some(Decision::Approved);
            true
        } else {
            false
        }
    }

    pub fn deny(&self) -> bool {
        let mut r = self.runtime();
        if r.pending.is_some() && r.state == AgentState::AwaitingApproval {
            r.decision = Some(Decision::Denied);
            if let Some(token) = &r.cancel {
                token.stop();
            }
            r.state = AgentState::Stopped;
            true
        } else {
            false
        }
    }

    pub fn is_approved(&self, task_id: u64) -> bool {
        let r = self.runtime();
        r.approved_task == Some(task_id) && r.approved_until.is_some_and(|until| Instant::now() < until)
    }

    /// Waits for the person's answer to a plan. Returns `true` for approved, `false` for
    /// denied, stopped, timed out or when privacy/control/screen were switched off.
    pub async fn await_approval(&self, task_id: u64, request: &str, plan: &Plan, round: u32, risky: bool) -> bool {
        {
            let mut r = self.runtime();
            if r.current_task != Some(task_id) {
                return false;
            }
            r.pending = Some(Pending {
                view: PendingPlanView {
                    request: request.chars().take(2000).collect(),
                    round,
                    risky,
                    say: plan.say.clone(),
                    confidence: plan.confidence,
                    actions: plan.actions.clone(),
                },
            });
            r.decision = None;
            r.state = AgentState::AwaitingApproval;
        }
        let started = Instant::now();
        loop {
            let settings = self.life.settings();
            if settings.privacy_mode || !settings.desktop_control || !settings.senses.screen {
                self.deny();
                return false;
            }
            {
                let r = self.runtime();
                if r.current_task != Some(task_id) {
                    return false;
                }
                match r.decision {
                    Some(Decision::Approved) => break,
                    Some(Decision::Denied) => return false,
                    None => {}
                }
            }
            if started.elapsed() >= APPROVAL_TIMEOUT {
                self.deny();
                return false;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        {
            let mut r = self.runtime();
            r.pending = None;
            r.decision = None;
            r.approved_task = Some(task_id);
            r.approved_until = Some(Instant::now() + APPROVED_TASK);
            if r.current_task == Some(task_id) {
                r.state = AgentState::Thinking;
            }
        }
        true
    }

    pub fn audio_available(&self) -> bool {
        audio::microphone_available()
    }

    fn set_audio_level(&self, level: f64) {
        let mut r = self.runtime();
        r.audio_level = level.clamp(0.0, 1.0);
        r.audio_active = true;
    }

    pub(crate) fn set_audio_error(&self, code: &str) {
        let mut r = self.runtime();
        r.audio_error = Some(code.to_string());
        r.audio_active = false;
        r.audio_level = 0.0;
    }

    pub(crate) fn clear_audio_error(&self) {
        self.runtime().audio_error = None;
    }

    /// Marks or clears the listening voice session's indicator.
    pub fn set_listening(&self, on: bool) {
        let mut r = self.runtime();
        if r.busy {
            return;
        }
        if on && matches!(r.state, AgentState::Idle | AgentState::Done | AgentState::Stopped | AgentState::Error) {
            r.state = AgentState::Listening;
        } else if !on && r.state == AgentState::Listening {
            r.state = AgentState::Idle;
        }
    }

    /// Whether the microphone, camera and screen are present, cached briefly so a panel poll
    /// never enumerates devices every half second.
    pub fn hardware_caps(&self, refresh: bool) -> SensesCapabilities {
        let mut guard = self.hardware.lock().unwrap_or_else(|p| p.into_inner());
        let stale = guard.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30));
        if refresh || stale {
            let platform = self.platform();
            let caps = SensesCapabilities {
                screen: platform.screen_available(),
                camera: platform.camera_available(),
                microphone: self.audio_available(),
                accessibility: platform.accessibility_available(),
            };
            *guard = Some((Instant::now(), caps.clone()));
            return caps;
        }
        guard.as_ref().map(|(_, caps)| caps.clone()).unwrap_or(SensesCapabilities {
            screen: false,
            camera: false,
            microphone: false,
            accessibility: false,
        })
    }

    fn push_utterance(&self, wav: Vec<u8>) {
        let seq = self.utterance_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut queue = self.utterances.lock().unwrap_or_else(|p| p.into_inner());
        while queue.len() >= MAX_PENDING_UTTERANCES {
            queue.pop_front();
        }
        queue.push_back((seq, wav));
    }

    pub fn take_utterance(&self) -> Option<(u64, Vec<u8>)> {
        self.utterances.lock().unwrap_or_else(|p| p.into_inner()).pop_front()
    }

    pub fn clear_utterances(&self) {
        self.utterances.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    /// Queues a finished utterance as the capture thread does, for tests of the queue and the
    /// pet-to-talk window (D-064).
    #[cfg(test)]
    pub(crate) fn push_utterance_for_test(&self, wav: Vec<u8>) {
        self.push_utterance(wav);
    }

    /// Opens a pet-to-talk listening window: the next utterance captured after this gesture,
    /// within `window`, is addressed to him without his name (D-064). Queued speech and the
    /// previous answer are dropped so only new speech is heard.
    pub fn open_pet_talk(&self, window: Duration) {
        self.clear_utterances();
        *self.pet_talk_reply.lock().unwrap_or_else(|p| p.into_inner()) = None;
        let after_seq = self.utterance_seq.load(Ordering::SeqCst);
        self.pet_talk_gen.fetch_add(1, Ordering::SeqCst);
        self.audio_reset.fetch_add(1, Ordering::SeqCst);
        *self.pet_talk.lock().unwrap_or_else(|p| p.into_inner()) = Some(PetTalkWindow { after_seq, until: Instant::now() + window });
    }

    pub fn cancel_pet_talk(&self) {
        self.pet_talk_gen.fetch_add(1, Ordering::SeqCst);
        *self.pet_talk.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// The current pet-to-talk generation; an in-flight interpreter compares it with the one
    /// its window had when consumed.
    pub fn pet_talk_generation(&self) -> u64 {
        self.pet_talk_gen.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn audio_reset_generation(&self) -> u64 {
        self.audio_reset.load(Ordering::SeqCst)
    }

    /// Whether a pet-to-talk window is open now; an expired window is cleared.
    pub fn pet_talk_open(&self) -> bool {
        let mut guard = self.pet_talk.lock().unwrap_or_else(|p| p.into_inner());
        match *guard {
            Some(PetTalkWindow { until, .. }) if Instant::now() < until => true,
            Some(_) => {
                *guard = None;
                false
            }
            None => false,
        }
    }

    /// Consumes the open pet-to-talk window for an utterance with sequence `seq`. Only an
    /// utterance captured after the gesture counts; a transcript still in flight from before
    /// the gesture leaves the window open for the person's new speech.
    pub fn take_pet_talk(&self, seq: u64) -> Option<u64> {
        let mut guard = self.pet_talk.lock().unwrap_or_else(|p| p.into_inner());
        let window = (*guard)?;
        if Instant::now() >= window.until {
            *guard = None;
            return None;
        }
        if seq <= window.after_seq {
            return None;
        }
        *guard = None;
        Some(self.pet_talk_generation())
    }

    pub fn set_pet_talk_reply(&self, text: Option<String>) {
        *self.pet_talk_reply.lock().unwrap_or_else(|p| p.into_inner()) = text;
    }

    pub fn pet_talk_reply(&self) -> Option<String> {
        self.pet_talk_reply.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Cached model capabilities from `/api/show`, filled by the Senses state command.
    pub fn capabilities_for(&self, model: &str) -> Option<Vec<String>> {
        self.caps.lock().unwrap_or_else(|p| p.into_inner()).get(model).cloned()
    }

    pub fn set_capabilities(&self, map: HashMap<String, Vec<String>>) {
        *self.caps.lock().unwrap_or_else(|p| p.into_inner()) = map;
        *self.caps_fetched.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
    }

    pub fn capabilities_stale(&self) -> bool {
        let fetched = *self.caps_fetched.lock().unwrap_or_else(|p| p.into_inner());
        fetched.is_none_or(|at| at.elapsed() > Duration::from_secs(30))
    }

    pub fn clear_capabilities(&self) {
        self.caps.lock().unwrap_or_else(|p| p.into_inner()).clear();
        *self.caps_fetched.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Keeps capture and the agent consistent with the current settings. Called every 300 ms
    /// by the supervisor and right after a settings change through a command.
    pub fn sync(self: &Arc<Self>) {
        let settings = self.life.settings();
        if settings.privacy_mode || !settings.senses.system {
            self.clear_system_reading();
        }
        if settings.privacy_mode || !settings.senses.desktop || !settings.senses.accessibility {
            self.clear_focused_control();
            self.reset_activation();
        }
        if settings.privacy_mode || !settings.senses.desktop || !settings.senses.context {
            self.life.clear_context_note();
        }
        if settings.privacy_mode || !settings.desktop_control || !settings.senses.accessibility || !settings.senses.context {
            self.clear_rewind();
        }
        if settings.privacy_mode || !settings.desktop_control {
            let has_task = {
                let r = self.runtime();
                r.busy || r.pending.is_some()
            };
            if has_task {
                self.stop();
            }
        }
        if settings.privacy_mode {
            self.clear_utterances();
        }
        if settings.privacy_mode || !settings.senses.microphone {
            self.cancel_pet_talk();
            self.set_pet_talk_reply(None);
        } else if settings.quiet {
            self.cancel_pet_talk();
        }
        if settings.privacy_mode || !settings.desktop_listen {
            let mut r = self.runtime();
            if r.state == AgentState::Listening {
                r.state = AgentState::Idle;
            }
        }
        let want_audio = settings.senses.microphone && !settings.privacy_mode;
        let mut audio = self.audio.lock().unwrap_or_else(|p| p.into_inner());
        if !want_audio {
            if let Some(stop) = audio.stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            if let Some(handle) = audio.handle.take() {
                let _ = handle.join();
            }
            let mut r = self.runtime();
            r.audio_active = false;
            r.audio_level = 0.0;
            if !settings.senses.microphone {
                r.audio_error = None;
            }
            return;
        }
        // A failed start stays visible until the microphone switch is turned off and on again.
        {
            let r = self.runtime();
            if r.audio_error.is_some() {
                return;
            }
        }
        if audio.stop.is_some() {
            return;
        }
        if !audio::microphone_available() {
            self.set_audio_error("microphone_unavailable");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_child = Arc::clone(&stop);
        let host_level = Arc::clone(self);
        let host_utterance = Arc::clone(self);
        let host_error = Arc::clone(self);
        let on_level: Arc<dyn Fn(f64) + Send + Sync> = Arc::new(move |level| host_level.set_audio_level(level));
        let on_utterance: Arc<dyn Fn(Vec<u8>) + Send + Sync> = Arc::new(move |wav| host_utterance.push_utterance(wav));
        let reset_child = Arc::clone(&self.audio_reset);
        let handle = std::thread::Builder::new().name("senses-audio".into()).spawn(move || {
            if let Err(error) = audio::run_microphone(stop_child, reset_child, on_level, on_utterance) {
                warning!("microphone capture stopped: {error}");
                host_error.set_audio_error("microphone_unavailable");
            }
        });
        match handle {
            Ok(handle) => {
                audio.stop = Some(stop);
                audio.handle = Some(handle);
            }
            Err(error) => {
                warning!("could not start the microphone thread: {error}");
                self.set_audio_error("microphone_unavailable");
            }
        }
    }

    /// Stops capture and the agent on application exit.
    pub fn shutdown(&self) {
        self.stop();
        if let Some(stop) = self.audio.lock().unwrap_or_else(|p| p.into_inner()).stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.audio.lock().unwrap_or_else(|p| p.into_inner()).handle.take() {
            let _ = handle.join();
        }
    }
}
