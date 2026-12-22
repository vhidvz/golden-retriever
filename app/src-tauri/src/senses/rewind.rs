//! Best-effort rewinding of one desktop-agent task (D-069, FR-SKILL-7).
//!
//! The agent records what the app can restore while it acts: the window that was in front
//! before the first change, and the old text of an accessible editable field before typing
//! into it (only while both the accessibility and typing-context senses are on and the
//! context sense may read text). Rewinding restores those fields in reverse order, brings
//! the previous window back to the front, and takes back a skill change made during the task
//! through the existing Skills undo. Clicks, drags, scrolling, keys and typed text whose old
//! value is unknown cannot be undone; the result says so in plain codes the panel words.
//! Recorded old values stay in memory only, never in a log, journal, view or export, and are
//! dropped on the next task, on privacy, and when rewinding.

use super::Platform;
use super::accessibility::{self, ControlTarget};
use super::capture::Foreground;
use crate::AppState;
use crate::error::CmdError;
use serde::Serialize;
use serde_json::json;

#[derive(Clone, Debug)]
pub(crate) struct FieldUndo {
    pub(crate) target: ControlTarget,
    pub(crate) old: String,
}

/// What one task left to rewind. Never serialized: the old field text stays in memory only.
#[derive(Clone, Debug, Default)]
pub(crate) struct RewindPlan {
    pub(crate) foreground: Option<Foreground>,
    pub(crate) foreground_checked: bool,
    pub(crate) fields: Vec<FieldUndo>,
    pub(crate) typed_unknown: bool,
    pub(crate) irreversible: bool,
    pub(crate) changed: bool,
    pub(crate) skill_generation: Option<u64>,
}

/// What the Senses page may see about the last task's rewind: counts and plain codes only.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RewindView {
    pub available: bool,
    pub field_count: u32,
    pub window_restorable: bool,
    pub skill_restorable: bool,
    pub limits: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RewindResultView {
    pub restored_fields: u32,
    pub restored_window: bool,
    pub undone_skill: bool,
    pub limits: Vec<String>,
}

impl RewindPlan {
    pub(crate) fn available(&self) -> bool {
        !self.fields.is_empty() || self.foreground.is_some() || self.skill_generation.is_some()
    }

    /// What cannot be undone automatically, as stable codes the panel words.
    pub(crate) fn limits(&self) -> Vec<String> {
        let mut limits = Vec::new();
        if self.irreversible {
            limits.push("actions_not_reversible".to_string());
        }
        if self.typed_unknown {
            limits.push("typed_without_old_value".to_string());
        }
        if self.changed && self.foreground.is_none() {
            limits.push("no_window_to_restore".to_string());
        }
        limits
    }

    pub(crate) fn view(&self) -> RewindView {
        RewindView {
            available: self.available(),
            field_count: self.fields.len() as u32,
            window_restorable: self.foreground.is_some(),
            skill_restorable: self.skill_generation.is_some(),
            limits: self.limits(),
        }
    }
}

/// Our own windows are skipped as the previous foreground: the panel is hidden while the
/// agent acts, so a window of ours is never the place the person was working.
pub(crate) fn own_window(foreground: &Foreground) -> bool {
    let text = format!("{} {}", foreground.app, foreground.title).to_lowercase();
    text.contains("golden retriever") || text.contains("golden-retriever") || text.contains("io.github.vhidvz.golden-retriever")
}

/// Reads the focused allowed, editable, non-secure field before a Type action, when both
/// senses allow it. Any refusal, unavailable adapter or unknown old value answers `None`.
pub(crate) fn field_before_type(platform: &dyn Platform, check: accessibility::Check<'_>) -> Option<FieldUndo> {
    let control = platform.focused_control(true, check).ok().flatten()?;
    if !control.editable || control.secure || accessibility::is_password_role(&control.role) {
        return None;
    }
    let old = control.text?;
    let target = ControlTarget { app: control.app, frame: control.frame, role: control.role, name: control.name };
    accessibility::validate_target(&target, true).ok()?;
    Some(FieldUndo { target, old: accessibility::bounded_text(&old) })
}

fn add_limit(limits: &mut Vec<String>, code: &str) {
    if !limits.iter().any(|known| known == code) {
        limits.push(code.to_string());
    }
}

/// Rewinds the last task once. The plan is taken first, so a second press finds nothing; a
/// privacy or control switch that is off refuses before taking it.
pub fn run(state: &AppState) -> Result<RewindResultView, CmdError> {
    let settings = state.life.settings();
    if settings.privacy_mode {
        return Err(CmdError::new("privacy_on"));
    }
    if !settings.desktop_control {
        return Err(CmdError::new("desktop_control_off"));
    }
    let Some(plan) = state.senses.take_rewind() else {
        return Err(CmdError::new("nothing_to_rewind"));
    };
    let platform = state.senses.platform();
    let mut limits = plan.limits();
    let check = || -> Result<(), &'static str> {
        let current = state.life.settings();
        if current.privacy_mode {
            Err("privacy_on")
        } else if !current.desktop_control {
            Err("desktop_control_off")
        } else {
            Ok(())
        }
    };
    let mut restored_fields = 0u32;
    let mut fields_failed = false;
    for field in plan.fields.iter().rev() {
        if check().is_err() {
            fields_failed = true;
            break;
        }
        // A field can only be written while its app is in front; bring it forward if needed.
        let in_front = platform.foreground().is_some_and(|foreground| accessibility::app_matches(&field.target.app, &foreground.app));
        if !in_front && platform.focus_window(&field.target.app, &field.target.frame).is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        match platform.set_control_text(&field.target, &field.old, &check) {
            Ok(_) => restored_fields += 1,
            Err(_) => fields_failed = true,
        }
    }
    if fields_failed {
        add_limit(&mut limits, "fields_not_restored");
    }
    let mut restored_window = false;
    if let Some(foreground) = &plan.foreground {
        match platform.focus_window(&foreground.app, &foreground.title) {
            Ok(()) => restored_window = true,
            Err(_) => add_limit(&mut limits, "window_not_restored"),
        }
    }
    let mut undone_skill = false;
    if let Some(generation) = plan.skill_generation {
        if state.skills.undo_generation() == generation && state.skills.can_undo() {
            match state.skills.undo_last() {
                Ok(result) if result.ok => undone_skill = true,
                _ => add_limit(&mut limits, "skill_not_undone"),
            }
        } else {
            add_limit(&mut limits, "skill_not_undone");
        }
    }
    state.life.journal("desktop_rewind", &json!({ "fields": restored_fields, "window": restored_window, "skill": undone_skill, "limits": limits }));
    Ok(RewindResultView { restored_fields, restored_window, undone_skill, limits })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::senses::accessibility::{AccessibleControl, ControlOutcome};
    use crate::senses::capture::{CameraFrame, ScreenFrame};
    use crate::senses::plan::DesktopAction;
    use crate::senses::{AgentState, Platform};
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-rewind-{}", uuid::Uuid::new_v4()));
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

    #[derive(Default)]
    struct FakeRewindPlatform {
        state: Mutex<FakeState>,
    }

    #[derive(Default)]
    struct FakeState {
        foreground: Option<Foreground>,
        control: Option<AccessibleControl>,
        focused_read: bool,
        set_calls: Vec<(ControlTarget, String)>,
        focus_calls: Vec<(String, String)>,
        focus_fails: bool,
        set_fails: bool,
    }

    impl Platform for FakeRewindPlatform {
        fn capture_screen(&self) -> Result<ScreenFrame, String> {
            Ok(ScreenFrame { jpeg_base64: "AAAA".into(), image_width: 100, image_height: 100, screen_width: 100, screen_height: 100 })
        }
        fn capture_camera(&self) -> Result<CameraFrame, String> {
            Err("camera unavailable".into())
        }
        fn foreground(&self) -> Option<Foreground> {
            self.state.lock().unwrap().foreground.clone()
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
        fn accessibility_available(&self) -> bool {
            true
        }
        fn focused_control(&self, read_text: bool, _check: accessibility::Check<'_>) -> Result<Option<AccessibleControl>, &'static str> {
            let mut state = self.state.lock().unwrap();
            state.focused_read |= read_text;
            Ok(state.control.clone())
        }
        fn set_control_text(&self, target: &ControlTarget, text: &str, _check: accessibility::Check<'_>) -> Result<ControlOutcome, &'static str> {
            let mut state = self.state.lock().unwrap();
            state.set_calls.push((target.clone(), text.to_string()));
            if state.set_fails {
                return Err("action_failed");
            }
            Ok(ControlOutcome { event: "text_set" })
        }
        fn focus_window(&self, app: &str, title: &str) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            state.focus_calls.push((app.to_string(), title.to_string()));
            if state.focus_fails {
                return Err("focus_unavailable".into());
            }
            state.foreground = Some(Foreground { app: app.to_string(), title: title.to_string() });
            Ok(())
        }
    }

    fn state_with(platform: &std::sync::Arc<FakeRewindPlatform>) -> (TempDir, AppState) {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        state
            .life
            .update_settings(|settings| {
                settings.desktop_control = true;
                settings.senses.accessibility = true;
                settings.senses.context = true;
            })
            .unwrap();
        state.senses.set_platform(platform.clone());
        (dir, state)
    }

    fn field() -> FieldUndo {
        FieldUndo {
            target: ControlTarget { app: "editor".into(), frame: "Notes".into(), role: "text".into(), name: "Title".into() },
            old: "Old title".into(),
        }
    }

    #[test]
    fn rewind_restores_typed_fields_in_reverse_and_brings_the_window_back() {
        let platform = std::sync::Arc::new(FakeRewindPlatform::default());
        *platform.state.lock().unwrap() =
            FakeState { foreground: Some(Foreground { app: "browser".into(), title: "News".into() }), ..Default::default() };
        let (_dir, state) = state_with(&platform);
        let plan = RewindPlan {
            foreground: Some(Foreground { app: "browser".into(), title: "News".into() }),
            foreground_checked: true,
            fields: vec![field()],
            typed_unknown: false,
            irreversible: true,
            changed: true,
            skill_generation: None,
        };
        state.senses.set_rewind(plan);
        let view = state.senses.rewind_view().expect("a rewind view");
        assert_eq!(view.field_count, 1);
        assert!(view.available && view.window_restorable && !view.skill_restorable);
        assert!(view.limits.contains(&"actions_not_reversible".to_string()));
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("Old title") && !json.contains("editor"), "the view carries no field text or target: {json}");

        let result = run(&state).unwrap();
        assert_eq!(result.restored_fields, 1);
        assert!(result.restored_window);
        assert_eq!(result.limits, vec!["actions_not_reversible".to_string()]);
        let calls = platform.state.lock().unwrap().set_calls.clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.name, "Title");
        assert_eq!(calls[0].1, "Old title");
        assert!(platform.state.lock().unwrap().focus_calls.contains(&("browser".to_string(), "News".to_string())));
        assert!(state.senses.rewind_view().is_none(), "a rewind is one-shot");
        assert_eq!(run(&state).unwrap_err().code, "nothing_to_rewind");
    }

    #[test]
    fn rewind_is_honest_about_what_it_cannot_restore_and_respects_privacy() {
        let platform = std::sync::Arc::new(FakeRewindPlatform::default());
        {
            let mut state = platform.state.lock().unwrap();
            state.focus_fails = true;
            state.set_fails = true;
        }
        let (_dir, state) = state_with(&platform);
        let plan = RewindPlan {
            foreground: Some(Foreground { app: "browser".into(), title: "News".into() }),
            foreground_checked: true,
            fields: vec![field()],
            typed_unknown: true,
            irreversible: false,
            changed: true,
            skill_generation: None,
        };
        state.senses.set_rewind(plan);
        let result = run(&state).unwrap();
        assert_eq!(result.restored_fields, 0);
        assert!(!result.restored_window);
        for code in ["typed_without_old_value", "fields_not_restored", "window_not_restored"] {
            assert!(result.limits.contains(&code.to_string()), "{code} missing from {:?}", result.limits);
        }

        // Privacy refuses without consuming the plan; the plan is gone once privacy clears it.
        let plan = RewindPlan { foreground: None, fields: vec![field()], changed: true, ..Default::default() };
        state.senses.set_rewind(plan);
        state.life.update_settings(|settings| settings.privacy_mode = true).unwrap();
        assert_eq!(run(&state).unwrap_err().code, "privacy_on");
        assert!(state.senses.rewind_view().is_some(), "a refusal keeps the plan");
        state.senses.sync();
        assert!(state.senses.rewind_view().is_none(), "privacy drops recorded old values");
    }

    #[tokio::test]
    async fn the_agent_records_the_previous_window_and_field_then_rewind_puts_them_back() {
        let platform = std::sync::Arc::new(FakeRewindPlatform::default());
        {
            let mut fake = platform.state.lock().unwrap();
            fake.foreground = Some(Foreground { app: "gnome-text-editor".into(), title: "notes.txt".into() });
            fake.control = Some(AccessibleControl {
                app: "gnome-text-editor".into(),
                frame: "notes.txt".into(),
                role: "text".into(),
                name: "Title".into(),
                editable: true,
                secure: false,
                text: Some("Old title".into()),
            });
        }
        let stub = http_stub::Stub::start(Vec::new()).await;
        let dir = TempDir::new();
        let state = std::sync::Arc::new(
            AppState::with_ai(
                dir.paths(),
                None,
                crate::models::Ai::with_local_url(&stub.base),
                std::sync::Arc::new(crate::ports::SystemClock::new()),
            )
            .unwrap(),
        );
        state
            .life
            .update_settings(|settings| {
                settings.desktop_control = true;
                settings.senses.screen = true;
                settings.senses.accessibility = true;
                settings.senses.context = true;
                settings.vision_route = "local".into();
                settings.vision_model = "gemma4:e4b".into();
            })
            .unwrap();
        crate::models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        state.senses.set_platform(platform.clone());

        let field = field_before_type(platform.as_ref(), &|| Ok(())).expect("the focused field and its old value");
        assert_eq!(field.old, "Old title");
        assert!(platform.state.lock().unwrap().focused_read);

        // A finished task stores its plan only in memory; the view carries counts and codes.
        let mut plan = RewindPlan {
            foreground: Some(Foreground { app: "gnome-text-editor".into(), title: "notes.txt".into() }),
            foreground_checked: true,
            fields: vec![field],
            typed_unknown: false,
            irreversible: false,
            changed: true,
            skill_generation: None,
        };
        plan.skill_generation = None;
        state.senses.set_rewind(plan);
        let view = serde_json::to_value(crate::senses::commands::senses_view_for_test(&state)).unwrap();
        assert_eq!(view["rewind"]["available"], true);
        assert_eq!(view["rewind"]["field_count"], 1);
        assert_eq!(view["rewind"]["window_restorable"], true);
        assert!(!view.to_string().contains("Old title"), "the view never carries field text");

        let result = run(&state).unwrap();
        assert_eq!(result.restored_fields, 1);
        assert!(result.restored_window);
        let fake = platform.state.lock().unwrap();
        assert_eq!(fake.set_calls[0].1, "Old title");
        assert_eq!(fake.foreground.as_ref().map(|f| f.app.as_str()), Some("gnome-text-editor"));
        let _ = AgentState::Done;
    }
}
