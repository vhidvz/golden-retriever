//! Short routines the user works through, recorded as application steps and replayed
//! with a check that each application really came to the front.
//!
//! This is deliberately application-level. Inside-application keystrokes and clicks
//! need a permissioned accessibility adapter and are a separate milestone.

use crate::learning::Learning;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const MIN_DWELL_SECS: f64 = 2.0;
const MAX_STEPS: usize = 8;
const MIN_APP_STEPS: usize = 2;
const MAX_TEXT_CHARS: usize = 2_000;
const MAX_NOTE_CHARS: usize = 240;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowStep {
    /// Bring an application to the front, or wait for it to arrive there.
    OpenApp { app: String },
    /// Invoke one accessible action, located semantically.
    Activate { app: String, frame: String, role: String, name: String },
    /// Replace the contents of one accessible editable text field.
    TypeText { app: String, frame: String, role: String, name: String, text: String },
    /// An application that exposes no usable accessibility tree: bring it forward
    /// and wait while the user performs this step. It is never blind-clicked.
    Manual { app: String, note: String },
}

impl WorkflowStep {
    pub fn app(&self) -> &str {
        match self {
            Self::OpenApp { app } | Self::Activate { app, .. } | Self::TypeText { app, .. } | Self::Manual { app, .. } => app,
        }
    }

    pub fn needs_accessibility(&self) -> bool {
        matches!(self, Self::Activate { .. } | Self::TypeText { .. })
    }
}

/// The context a routine was learned or built in: the application it starts from and the
/// applications it may pass through (the variations replay tolerates).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct WorkflowContext {
    pub start_app: Option<String>,
    pub apps: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// The outcome a routine intends: the application that should be in front when it ends.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WorkflowOutcome {
    pub app: String,
    #[serde(default = "default_true")]
    pub check_foreground: bool,
}

/// One replay in a routine's bounded history.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WorkflowRun {
    pub ts: f64,
    pub ok: bool,
    pub error: Option<String>,
}

/// How many replays a routine keeps (FR-WORK: meaningful history, bounded in storage).
pub const MAX_HISTORY: usize = 20;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Workflow {
    pub id: u64,
    pub name: String,
    /// Application-level steps, kept for display and for workflows recorded before steps existed.
    pub apps: Vec<String>,
    /// The typed steps, including accessible actions inside applications.
    #[serde(default)]
    pub steps: Vec<WorkflowStep>,
    pub created_at: f64,
    #[serde(default)]
    pub last_run: Option<f64>,
    #[serde(default)]
    pub runs: u32,
    #[serde(default)]
    pub successes: u32,
    #[serde(default)]
    pub failures: u32,
    #[serde(default)]
    pub standing_yes: bool,
    #[serde(default)]
    pub never: bool,
    /// The start application and the applications this routine was built with.
    #[serde(default)]
    pub context: WorkflowContext,
    /// The application expected to be in front at the end, if any.
    #[serde(default)]
    pub outcome: Option<WorkflowOutcome>,
    /// The most recent replays, oldest first, at most `MAX_HISTORY`.
    #[serde(default)]
    pub history: Vec<WorkflowRun>,
}

/// Builds the context and intended outcome from a routine's steps. The first step's app is the
/// starting context, every distinct app in order is a tolerated variation, and the last step's
/// app is the intended foreground outcome.
fn derive_meta(steps: &[WorkflowStep]) -> (WorkflowContext, Option<WorkflowOutcome>) {
    let mut apps: Vec<String> = Vec::new();
    for step in steps {
        let app = step.app().trim();
        if !app.is_empty() && !apps.iter().any(|known| known.eq_ignore_ascii_case(app)) {
            apps.push(app.to_string());
        }
    }
    let start_app = steps.first().map(|step| step.app().trim().to_string()).filter(|app| !app.is_empty());
    let outcome =
        steps.last().map(|step| WorkflowOutcome { app: step.app().trim().to_string(), check_foreground: true }).filter(|o| !o.app.is_empty());
    (WorkflowContext { start_app, apps }, outcome)
}

/// Trims and validates steps shared by creating and editing a routine. Returns the cleaned
/// steps, or an error for an empty/oversized routine or an invalid step.
fn clean_typed_steps(steps: Vec<WorkflowStep>) -> Result<Vec<WorkflowStep>> {
    let mut clean: Vec<WorkflowStep> = Vec::new();
    for step in steps {
        match &step {
            WorkflowStep::OpenApp { app } if app.trim().is_empty() => continue,
            WorkflowStep::Activate { app, frame, role, name }
                if app.trim().is_empty() || frame.trim().is_empty() || role.trim().is_empty() || name.trim().is_empty() =>
            {
                continue;
            }
            WorkflowStep::TypeText { app, frame, role, text, .. }
                if app.trim().is_empty()
                    || frame.trim().is_empty()
                    || role.trim().is_empty()
                    || text.is_empty()
                    || role == "password text"
                    || text.chars().count() > MAX_TEXT_CHARS =>
            {
                continue;
            }
            WorkflowStep::Manual { app, note } if app.trim().is_empty() || note.trim().is_empty() || note.chars().count() > MAX_NOTE_CHARS => {
                continue;
            }
            WorkflowStep::OpenApp { app } if clean.last() == Some(&WorkflowStep::OpenApp { app: app.clone() }) => continue,
            _ => clean.push(step),
        }
    }
    if clean.is_empty() {
        bail!("a workflow needs at least one step");
    }
    if clean.len() > MAX_STEPS {
        bail!("a workflow can have at most {MAX_STEPS} steps");
    }
    Ok(clean)
}

/// A routine draft prepared from a watched shape (D-066), waiting on the Workflows page for
/// the person to review, name and fill in any text before saving. Steps carry semantic
/// locators only: a typed field's text is left empty for the person to supply.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WorkflowDraft {
    pub id: u64,
    pub steps: Vec<WorkflowStep>,
    pub created_at: f64,
}

/// Most drafts kept at once; the oldest is dropped beyond this.
pub const MAX_DRAFTS: usize = 5;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Workflows {
    pub items: Vec<Workflow>,
    /// Drafts offered from what he watched, not yet saved as routines.
    pub drafts: Vec<WorkflowDraft>,
    /// Shapes learned from watching accessible semantic actions.
    pub learning: Learning,
    next_id: u64,
    draft_next_id: u64,
}

/// A canonical key for a shape or routine: its semantic steps without any typed text, so a
/// watched shape matches a saved routine or draft whose text the person filled in later.
pub fn shape_key(steps: &[WorkflowStep]) -> String {
    let semantic: Vec<serde_json::Value> = steps
        .iter()
        .map(|step| match step {
            WorkflowStep::OpenApp { app } => serde_json::json!(["open_app", app.trim()]),
            WorkflowStep::Activate { app, frame, role, name } => {
                serde_json::json!(["activate", app.trim(), frame.trim(), role.trim(), name.trim()])
            }
            WorkflowStep::TypeText { app, frame, role, name, .. } => {
                serde_json::json!(["type_text", app.trim(), frame.trim(), role.trim(), name.trim()])
            }
            WorkflowStep::Manual { app, note } => serde_json::json!(["manual", app.trim(), note.trim()]),
        })
        .collect();
    serde_json::to_string(&semantic).unwrap_or_default()
}

const MAX_DRAFT_APP_CHARS: usize = 120;
const MAX_DRAFT_FRAME_CHARS: usize = 120;
const MAX_DRAFT_ROLE_CHARS: usize = 60;
const MAX_DRAFT_NAME_CHARS: usize = 240;

/// Validates steps that came from watching or from the person's draft editor: two to eight
/// steps, real locators, no password field, and two distinct apps for an app-only shape. A
/// typed field's text may be empty here (the person fills it in before saving a routine).
pub(crate) fn clean_draft_steps(steps: Vec<WorkflowStep>) -> Result<Vec<WorkflowStep>, &'static str> {
    if steps.len() < 2 || steps.len() > MAX_STEPS {
        return Err("workflow_too_short");
    }
    let field = |value: &str, max: usize| {
        let trimmed = value.trim();
        !trimmed.is_empty() && trimmed.chars().count() <= max && !trimmed.chars().any(char::is_control)
    };
    let mut clean: Vec<WorkflowStep> = Vec::new();
    for step in steps {
        match step {
            WorkflowStep::OpenApp { app } => {
                let app = app.trim();
                if !field(app, MAX_DRAFT_APP_CHARS) {
                    return Err("invalid_request");
                }
                if clean.last() == Some(&WorkflowStep::OpenApp { app: app.to_string() }) {
                    continue;
                }
                clean.push(WorkflowStep::OpenApp { app: app.to_string() });
            }
            WorkflowStep::Activate { app, frame, role, name } => {
                if !field(&app, MAX_DRAFT_APP_CHARS)
                    || !field(&frame, MAX_DRAFT_FRAME_CHARS)
                    || !field(&role, MAX_DRAFT_ROLE_CHARS)
                    || !field(&name, MAX_DRAFT_NAME_CHARS)
                {
                    return Err("invalid_request");
                }
                let lower = role.to_lowercase();
                if lower.contains("password") || lower.contains("passwd") {
                    return Err("invalid_request");
                }
                let step = WorkflowStep::Activate {
                    app: app.trim().to_string(),
                    frame: frame.trim().to_string(),
                    role: role.trim().to_string(),
                    name: name.trim().to_string(),
                };
                if clean.last() == Some(&step) {
                    continue;
                }
                clean.push(step);
            }
            WorkflowStep::TypeText { app, frame, role, name, text } => {
                if !field(&app, MAX_DRAFT_APP_CHARS)
                    || !field(&frame, MAX_DRAFT_FRAME_CHARS)
                    || !field(&role, MAX_DRAFT_ROLE_CHARS)
                    || !field(&name, MAX_DRAFT_NAME_CHARS)
                {
                    return Err("invalid_request");
                }
                let lower = role.to_lowercase();
                if lower.contains("password") || lower.contains("passwd") {
                    return Err("invalid_request");
                }
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("invalid_request");
                }
                let (app, frame, role, name) = (app.trim(), frame.trim(), role.trim(), name.trim());
                if let Some(WorkflowStep::TypeText { app: a, frame: f, role: r, name: n, .. }) = clean.last()
                    && a == app
                    && f == frame
                    && r == role
                    && n == name
                {
                    continue;
                }
                clean.push(WorkflowStep::TypeText {
                    app: app.to_string(),
                    frame: frame.to_string(),
                    role: role.to_string(),
                    name: name.to_string(),
                    text,
                });
            }
            WorkflowStep::Manual { app, note } => {
                if !field(&app, MAX_DRAFT_APP_CHARS) || note.trim().is_empty() || note.chars().count() > MAX_NOTE_CHARS {
                    return Err("invalid_request");
                }
                clean.push(WorkflowStep::Manual { app: app.trim().to_string(), note: note.trim().to_string() });
            }
        }
    }
    if clean.len() < 2 || clean.len() > MAX_STEPS {
        return Err("workflow_too_short");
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

impl Workflows {
    pub fn record(&mut self, name: &str, apps: &[String], now: f64) -> Result<Workflow> {
        let apps: Vec<String> = apps.iter().map(|app| app.trim().to_string()).filter(|app| !app.is_empty()).collect();
        if apps.len() < MIN_APP_STEPS {
            bail!("a workflow needs at least {MIN_APP_STEPS} application steps");
        }
        let steps: Vec<WorkflowStep> = apps.into_iter().map(|app| WorkflowStep::OpenApp { app }).collect();
        self.record_steps(name, steps, now)
    }

    pub fn record_steps(&mut self, name: &str, steps: Vec<WorkflowStep>, now: f64) -> Result<Workflow> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a workflow needs a name");
        }
        let clean = clean_typed_steps(steps)?;
        let apps: Vec<String> = clean
            .iter()
            .filter_map(|step| match step {
                WorkflowStep::OpenApp { app } => Some(app.trim().to_string()),
                _ => None,
            })
            .collect();
        let (context, outcome) = derive_meta(&clean);
        self.next_id += 1;
        let workflow = Workflow {
            id: self.next_id,
            name: name.to_string(),
            apps,
            steps: clean,
            created_at: now,
            last_run: None,
            runs: 0,
            successes: 0,
            failures: 0,
            standing_yes: false,
            never: false,
            context,
            outcome,
            history: Vec::new(),
        };
        self.items.push(workflow.clone());
        Ok(workflow)
    }

    /// Edits a routine's name and steps, keeping its id, creation time and replay history.
    pub fn update_steps(&mut self, id: u64, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a workflow needs a name");
        }
        let clean = clean_typed_steps(steps)?;
        let apps: Vec<String> = clean
            .iter()
            .filter_map(|step| match step {
                WorkflowStep::OpenApp { app } => Some(app.trim().to_string()),
                _ => None,
            })
            .collect();
        let (context, outcome) = derive_meta(&clean);
        let workflow = self.get_mut(id).ok_or_else(|| anyhow::anyhow!("that routine does not exist"))?;
        workflow.name = name.to_string();
        workflow.apps = apps;
        workflow.steps = clean;
        workflow.context = context;
        workflow.outcome = outcome;
        Ok(workflow.clone())
    }

    /// Adds a draft from a watched shape, or returns the identical draft already waiting.
    /// `None` when a saved routine already has this shape or the steps are not a valid draft.
    pub fn add_draft(&mut self, steps: Vec<WorkflowStep>, now: f64) -> Result<Option<WorkflowDraft>, &'static str> {
        let clean = clean_draft_steps(steps)?;
        let key = shape_key(&clean);
        if self.has_shape(&key) && self.drafts.iter().all(|draft| shape_key(&draft.steps) != key) {
            return Ok(None);
        }
        if let Some(existing) = self.drafts.iter().find(|draft| shape_key(&draft.steps) == key) {
            return Ok(Some(existing.clone()));
        }
        self.draft_next_id += 1;
        let draft = WorkflowDraft { id: self.draft_next_id, steps: clean, created_at: now };
        self.drafts.push(draft.clone());
        while self.drafts.len() > MAX_DRAFTS {
            self.drafts.remove(0);
        }
        Ok(Some(draft))
    }

    pub fn dismiss_draft(&mut self, id: u64) -> bool {
        let before = self.drafts.len();
        self.drafts.retain(|draft| draft.id != id);
        self.drafts.len() != before
    }

    /// Whether a saved routine or a waiting draft already has this semantic shape.
    pub fn has_shape(&self, key: &str) -> bool {
        self.items.iter().any(|workflow| shape_key(&workflow.steps) == key) || self.drafts.iter().any(|draft| shape_key(&draft.steps) == key)
    }

    pub fn learning(&self) -> &Learning {
        &self.learning
    }

    pub fn learning_mut(&mut self) -> &mut Learning {
        &mut self.learning
    }

    pub fn list(&self) -> &[Workflow] {
        &self.items
    }

    pub fn get(&self, id: u64) -> Option<&Workflow> {
        self.items.iter().find(|workflow| workflow.id == id)
    }

    pub fn find(&self, name: &str) -> Option<&Workflow> {
        self.items.iter().find(|workflow| workflow.name.eq_ignore_ascii_case(name))
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Workflow> {
        self.items.iter_mut().find(|workflow| workflow.id == id)
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|workflow| workflow.id != id);
        self.items.len() != before
    }

    pub fn has_actions(workflow: &Workflow) -> bool {
        workflow.steps.iter().any(|step| !matches!(step, WorkflowStep::OpenApp { .. }))
    }

    pub fn needs_accessibility(workflow: &Workflow) -> bool {
        workflow.steps.iter().any(WorkflowStep::needs_accessibility)
    }

    pub fn outcome(&mut self, id: u64, ok: bool, now: f64) {
        self.outcome_with_error(id, ok, None, now);
    }

    /// Records a replay's result and keeps the newest bounded history entry.
    pub fn outcome_with_error(&mut self, id: u64, ok: bool, error: Option<String>, now: f64) {
        if let Some(workflow) = self.get_mut(id) {
            workflow.runs += 1;
            workflow.last_run = Some(now);
            if ok {
                workflow.successes += 1;
            } else {
                workflow.failures += 1;
            }
            workflow.history.push(WorkflowRun { ts: now, ok, error });
            if workflow.history.len() > MAX_HISTORY {
                let drop = workflow.history.len() - MAX_HISTORY;
                workflow.history.drain(0..drop);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActionRecording {
    pub name: String,
    pub started_at: f64,
    steps: Vec<WorkflowStep>,
}

impl ActionRecording {
    pub fn new(name: String, started_at: f64) -> Self {
        Self { name, started_at, steps: Vec::new() }
    }

    pub fn push(&mut self, step: WorkflowStep) {
        if self.steps.len() < MAX_STEPS {
            self.steps.push(step);
        }
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn last_app(&self) -> Option<&str> {
        self.steps.last().map(WorkflowStep::app)
    }

    pub fn finish(self) -> Vec<WorkflowStep> {
        self.steps
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub name: String,
    pub started_at: f64,
    /// The application that was in front when recording began, if known (the routine's
    /// starting context and precondition).
    pub start_app: Option<String>,
    apps: Vec<String>,
    pending: Option<(String, f64)>,
}

impl Recording {
    pub fn new(name: String, started_at: f64) -> Self {
        Self { name, started_at, start_app: None, apps: Vec::new(), pending: None }
    }

    pub fn with_start_app(name: String, started_at: f64, start_app: Option<String>) -> Self {
        let start_app = start_app.map(|app| app.trim().to_string()).filter(|app| !app.is_empty());
        Self { name, started_at, start_app, apps: Vec::new(), pending: None }
    }

    pub fn observe(&mut self, app: &str, now: f64) {
        if let Some((previous, since)) = &self.pending {
            if previous == app {
                return;
            }
            if now - since >= MIN_DWELL_SECS {
                self.apps.push(previous.clone());
            }
        }
        self.pending = Some((app.to_string(), now));
    }

    pub fn finish(mut self, now: f64) -> Vec<String> {
        let _ = now;
        if let Some((pending, _)) = self.pending.take()
            && self.apps.last() != Some(&pending)
        {
            self.apps.push(pending);
        }
        self.apps
    }

    pub fn cancel(self) {}

    /// How many applications have been settled so far (for the recording status view).
    pub fn count(&self) -> usize {
        self.apps.len()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReplayState {
    pub steps: Vec<WorkflowStep>,
    pub index: usize,
    pub started: f64,
}

impl ReplayState {
    pub fn new(steps: Vec<WorkflowStep>, now: f64) -> Self {
        Self { steps, index: 0, started: now }
    }

    pub fn step(&self) -> Option<&WorkflowStep> {
        self.steps.get(self.index)
    }

    pub fn expected_app(&self) -> Option<&str> {
        self.step().map(WorkflowStep::app)
    }

    pub fn advance(&mut self, now: f64) {
        self.index += 1;
        self.started = now;
    }

    pub fn done(&self) -> bool {
        self.index >= self.steps.len()
    }

    pub fn timed_out(&self, now: f64, timeout: f64) -> bool {
        !self.done() && now - self.started > timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_keeps_the_apps_the_user_stayed_on() {
        let mut recording = Recording::new("morning".into(), 100.0);
        recording.observe("terminal", 100.0);
        recording.observe("editor", 101.0);
        recording.observe("browser", 130.0);
        assert_eq!(recording.finish(140.0), vec!["editor", "browser"]);
    }

    #[test]
    fn a_workflow_needs_a_name_and_at_least_two_apps() {
        let mut workflows = Workflows::default();
        assert!(workflows.record("", &["a".into(), "b".into()], 0.0).is_err());
        assert!(workflows.record("x", &["a".into()], 0.0).is_err());
        let saved = workflows.record("x", &["a".into(), "b".into()], 0.0).unwrap();
        assert_eq!(saved.id, 1);
        assert_eq!(workflows.list().len(), 1);
    }

    #[test]
    fn an_action_workflow_can_have_one_step() {
        let mut workflows = Workflows::default();
        let step = WorkflowStep::Activate {
            app: "local.buddy.A11yProbe".into(),
            frame: "Buddy A11y Probe".into(),
            role: "button".into(),
            name: "Press me".into(),
        };
        let saved = workflows.record_steps("press", vec![step.clone()], 0.0).unwrap();
        assert_eq!(saved.steps, vec![step]);
        assert!(Workflows::has_actions(&saved));
        assert_eq!(saved.apps.len(), 0);
    }

    #[test]
    fn outcomes_are_counted_and_survive_json() {
        let mut workflows = Workflows::default();
        let id = workflows.record("x", &["a".into(), "b".into()], 0.0).unwrap().id;
        workflows.outcome(id, true, 10.0);
        workflows.outcome(id, false, 20.0);
        let restored: Workflows = serde_json::from_str(&serde_json::to_string(&workflows).unwrap()).unwrap();
        let saved = restored.get(id).unwrap();
        assert_eq!((saved.runs, saved.successes, saved.failures), (2, 1, 1));
        assert_eq!(saved.last_run, Some(20.0));
    }

    #[test]
    fn text_entry_is_kept_as_a_typed_step_and_password_fields_are_refused() {
        let mut workflows = Workflows::default();
        let step = WorkflowStep::TypeText {
            app: "local.buddy.A11yProbe".into(),
            frame: "Buddy A11y Probe".into(),
            role: "text".into(),
            name: "".into(),
            text: "hello from Buddy".into(),
        };
        let saved = workflows.record_steps("type", vec![step.clone()], 0.0).unwrap();
        assert_eq!(saved.steps, vec![step]);
        assert!(Workflows::needs_accessibility(&saved));
        let restored: Workflows = serde_json::from_str(&serde_json::to_string(&workflows).unwrap()).unwrap();
        assert_eq!(restored.list()[0].steps, saved.steps);

        let password = WorkflowStep::TypeText {
            app: "local.buddy.A11yProbe".into(),
            frame: "Buddy A11y Probe".into(),
            role: "password text".into(),
            name: "Password".into(),
            text: "secret".into(),
        };
        assert!(workflows.record_steps("password", vec![password], 0.0).is_err());
    }

    #[test]
    fn a_manual_step_is_for_an_app_without_a_tree() {
        let mut workflows = Workflows::default();
        let step = WorkflowStep::Manual { app: "telegram-desktop".into(), note: "send the prepared file".into() };
        let saved = workflows.record_steps("telegram", vec![step.clone()], 0.0).unwrap();
        assert_eq!(saved.steps, vec![step]);
        assert!(!Workflows::needs_accessibility(&saved));
        assert!(Workflows::has_actions(&saved));
        assert!(workflows.record_steps("empty", vec![WorkflowStep::Manual { app: "x".into(), note: "".into() }], 0.0).is_err());
    }

    #[test]
    fn application_and_inside_application_steps_keep_their_order() {
        let mut workflows = Workflows::default();
        let steps = vec![
            WorkflowStep::OpenApp { app: "editor".into() },
            WorkflowStep::Activate { app: "editor".into(), frame: "Editor".into(), role: "button".into(), name: "New".into() },
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Browser".into(),
                role: "text".into(),
                name: "Address".into(),
                text: "https://example.test".into(),
            },
        ];
        let saved = workflows.record_steps("mixed", steps.clone(), 0.0).unwrap();
        assert_eq!(saved.steps, steps);
        assert_eq!(saved.apps, vec!["editor", "browser"]);
        assert!(Workflows::needs_accessibility(&saved));
    }

    #[test]
    fn a_replay_walks_the_step_sequence() {
        let steps = vec![
            WorkflowStep::OpenApp { app: "terminal".into() },
            WorkflowStep::Activate { app: "terminal".into(), frame: "Terminal".into(), role: "button".into(), name: "Run".into() },
            WorkflowStep::Manual { app: "chat".into(), note: "send it".into() },
        ];
        let mut state = ReplayState::new(steps, 0.0);
        assert_eq!(state.expected_app(), Some("terminal"));
        assert!(!state.done());
        state.advance(1.0);
        assert!(matches!(state.step(), Some(WorkflowStep::Activate { .. })));
        state.advance(2.0);
        assert_eq!(state.expected_app(), Some("chat"));
        assert!(!state.timed_out(3.0, 20.0));
        state.advance(3.0);
        assert!(state.done());
        assert!(!state.timed_out(100.0, 20.0));
    }

    #[test]
    fn a_step_that_never_appears_times_out() {
        let state = ReplayState::new(vec![WorkflowStep::OpenApp { app: "terminal".into() }], 0.0);
        assert!(!state.timed_out(5.0, 20.0));
        assert!(state.timed_out(21.0, 20.0));
    }

    #[test]
    fn a_routine_records_context_outcome_and_bounded_history() {
        let mut workflows = Workflows::default();
        let steps = vec![
            WorkflowStep::OpenApp { app: "terminal".into() },
            WorkflowStep::Manual { app: "editor".into(), note: "Open notes".into() },
            WorkflowStep::OpenApp { app: "browser".into() },
        ];
        let saved = workflows.record_steps("Morning", steps.clone(), 10.0).unwrap();
        assert_eq!(saved.context.start_app.as_deref(), Some("terminal"));
        assert_eq!(saved.context.apps, vec!["terminal", "editor", "browser"]);
        let outcome = saved.outcome.as_ref().unwrap();
        assert_eq!(outcome.app, "browser");
        assert!(outcome.check_foreground);
        for i in 0..(MAX_HISTORY + 5) {
            workflows.outcome_with_error(saved.id, i % 2 == 0, if i % 2 == 0 { None } else { Some("stopped".into()) }, 100.0 + i as f64);
        }
        let saved = workflows.get(saved.id).unwrap();
        assert_eq!(saved.history.len(), MAX_HISTORY);
        assert_eq!(saved.history.last().unwrap().ts, 100.0 + (MAX_HISTORY + 4) as f64);
        assert_eq!(saved.history.last().unwrap().error, None);
        assert_eq!(saved.history[saved.history.len() - 2].error.as_deref(), Some("stopped"));
        let restored: Workflows = serde_json::from_str(&serde_json::to_string(&workflows).unwrap()).unwrap();
        assert_eq!(restored.get(saved.id).unwrap().context, saved.context);
        assert_eq!(restored.get(saved.id).unwrap().history, saved.history);
    }

    #[test]
    fn editing_keeps_identity_history_and_recomputes_context_and_outcome() {
        let mut workflows = Workflows::default();
        let saved = workflows.record_steps("First", vec![WorkflowStep::OpenApp { app: "a".into() }], 5.0).unwrap();
        workflows.outcome(saved.id, true, 6.0);
        let edited = workflows
            .update_steps(
                saved.id,
                "Second",
                vec![WorkflowStep::Manual { app: "b".into(), note: "Do it".into() }, WorkflowStep::OpenApp { app: "c".into() }],
            )
            .unwrap();
        assert_eq!(edited.id, saved.id);
        assert_eq!(edited.name, "Second");
        assert_eq!(edited.created_at, 5.0);
        assert_eq!((edited.runs, edited.successes), (1, 1));
        assert_eq!(edited.outcome.as_ref().unwrap().app, "c");
        assert_eq!(edited.context.apps, vec!["b", "c"]);
        assert!(workflows.update_steps(99, "x", vec![WorkflowStep::OpenApp { app: "c".into() }]).is_err());
    }

    #[test]
    fn older_stored_routines_read_with_default_context_and_history() {
        let old = r#"{"items":[{"id":1,"name":"Morning","apps":["a","b"],"steps":[{"kind":"open_app","app":"a"},{"kind":"open_app","app":"b"}],"created_at":1.0}],"next_id":1}"#;
        let restored: Workflows = serde_json::from_str(old).unwrap();
        let w = restored.list().first().unwrap();
        assert!(w.context.apps.is_empty());
        assert!(w.outcome.is_none());
        assert!(w.history.is_empty());
    }
    #[test]
    fn a_watched_shape_becomes_a_draft_with_text_left_for_the_person() {
        let mut workflows = Workflows::default();
        let steps = vec![
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Invoices".into(),
                role: "text".into(),
                name: "Reference".into(),
                text: String::new(),
            },
        ];
        let draft = workflows.add_draft(steps.clone(), 100.0).unwrap().expect("a draft");
        assert_eq!(draft.id, 1);
        assert_eq!(draft.steps, steps);
        // The same shape returns the same draft rather than a second one.
        let again = workflows.add_draft(steps, 200.0).unwrap().expect("the same draft");
        assert_eq!(again.id, draft.id);
        assert_eq!(workflows.drafts.len(), 1);
        // The draft key ignores typed text: saving a routine with a filled value matches.
        let mut saved_steps = draft.steps.clone();
        if let Some(WorkflowStep::TypeText { text, .. }) = saved_steps.last_mut() {
            *text = "INV-42".into();
        }
        workflows.record_steps("Invoices", saved_steps, 300.0).unwrap();
        assert!(workflows.has_shape(&shape_key(&draft.steps)));
        assert_eq!(shape_key(&draft.steps), shape_key(&workflows.items[0].steps));
        assert!(workflows.dismiss_draft(draft.id));
        assert!(!workflows.dismiss_draft(draft.id));
    }

    #[test]
    fn invalid_shapes_and_duplicate_drafts_are_refused_or_collapsed() {
        let mut workflows = Workflows::default();
        assert_eq!(workflows.add_draft(vec![WorkflowStep::OpenApp { app: "browser".into() }], 0.0), Err("workflow_too_short"));
        let single = vec![WorkflowStep::OpenApp { app: "browser".into() }, WorkflowStep::OpenApp { app: "browser".into() }];
        assert_eq!(workflows.add_draft(single, 0.0), Err("workflow_too_short"), "one app alone is not a routine");
        let password = vec![
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Login".into(),
                role: "password".into(),
                name: "Password".into(),
                text: String::new(),
            },
        ];
        assert_eq!(workflows.add_draft(password, 0.0), Err("invalid_request"), "a password field is refused");
        let repeated = vec![
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText { app: "browser".into(), frame: "F".into(), role: "text".into(), name: "A".into(), text: String::new() },
            WorkflowStep::TypeText { app: "browser".into(), frame: "F".into(), role: "text".into(), name: "A".into(), text: String::new() },
            WorkflowStep::OpenApp { app: "editor".into() },
        ];
        let draft = workflows.add_draft(repeated, 0.0).unwrap().unwrap();
        assert_eq!(draft.steps.len(), 3, "consecutive duplicates and same target collapse");
    }
}
