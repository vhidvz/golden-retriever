//! The skills host and the commands the panel calls.
//!
//! The shell is the authority: it holds the pending approval, decides whether a run may go
//! ahead, runs one skill at a time, and keeps the last result and its way back. The page only
//! sends a name, arguments and the person's answers.

use super::helpers::{self, HelperPreview, HelperView};
use super::{Permissions, Policy, Risk, SKILLS, SkillFailure, SkillResult, Undo, execute, skill, undo};
use crate::AppState;
use crate::error::CmdError;
use crate::log::warning;
use crate::ports::{AppOpener, Opener};
use buddy_core::patterns::HabitAnswer;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};

/// A pending approval is good for this long, then the person asks again.
const PENDING_SECS: f64 = 600.0;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct SkillView {
    pub name: &'static str,
    pub risk: Risk,
    pub arguments: Vec<&'static str>,
    pub policy: Policy,
    pub available: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct HabitAnswerView {
    pub key: String,
    pub apps: Vec<String>,
    /// "always" or "never".
    pub answer: &'static str,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct SkillsState {
    pub skills: Vec<SkillView>,
    pub folders: Vec<String>,
    pub commands: Vec<String>,
    pub standing: Vec<HabitAnswerView>,
    pub helpers: Vec<HelperView>,
    pub last: Option<SkillResult>,
    /// Whether a change can still be taken back, even when the last result was a look.
    pub can_undo: bool,
}

/// What a run answered: it ran, or the shell is waiting for the person's yes.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SkillOutcome {
    Done { result: SkillResult },
    NeedsApproval { skill: String, arguments: Value, code: String, command: Option<String>, details: Value, can_remember: bool },
}

struct Pending {
    skill: String,
    arguments: Value,
    expires: f64,
}

/// The one-at-a-time run state, the last result and the way back.
pub struct Skills {
    data_dir: PathBuf,
    last: Mutex<Option<SkillResult>>,
    undo: Mutex<Option<Undo>>,
    pending: Mutex<Option<Pending>>,
    busy: Mutex<()>,
}

fn failed(skill: &str, failure: SkillFailure) -> SkillResult {
    SkillResult { skill: skill.to_string(), ok: false, code: failure.code.to_string(), data: Value::Null, detail: failure.detail, can_undo: false }
}

impl Skills {
    pub fn new(data_dir: PathBuf) -> Skills {
        Skills { data_dir, last: Mutex::new(None), undo: Mutex::new(None), pending: Mutex::new(None), busy: Mutex::new(()) }
    }

    fn helpers_dir(&self) -> PathBuf {
        self.data_dir.join("helpers")
    }

    pub fn last(&self) -> Option<SkillResult> {
        self.last.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Whether the shell still holds a way back from the last change.
    pub fn can_undo(&self) -> bool {
        self.undo.lock().unwrap_or_else(|p| p.into_inner()).is_some()
    }

    pub fn helpers(&self) -> Vec<HelperView> {
        helpers::load_all(&self.helpers_dir())
    }

    fn remember_last(&self, result: SkillResult) {
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
    }

    fn run_now(&self, name: &str, args: &Value, permissions: &Permissions, opener: &dyn Opener) -> Result<SkillOutcome, SkillFailure> {
        let _guard = self.busy.try_lock().map_err(|_| SkillFailure::new("busy", ""))?;
        let result = match execute(name, args, permissions, &self.data_dir, opener) {
            Ok(executed) => {
                // A look or a non-undoable change does not erase the last change's way back.
                if executed.undo.is_some() {
                    *self.undo.lock().unwrap_or_else(|p| p.into_inner()) = executed.undo;
                }
                executed.result
            }
            Err(failure) => failed(name, failure),
        };
        self.remember_last(result.clone());
        Ok(SkillOutcome::Done { result })
    }

    /// A run the person asked for. A look goes ahead; a change without a grant waits.
    pub fn request(&self, name: &str, args: &Value, permissions: &Permissions, opener: &dyn Opener) -> Result<SkillOutcome, SkillFailure> {
        let Some(entry) = skill(name) else { return Err(SkillFailure::new("unknown_skill", name)) };
        if !entry.available {
            return Err(SkillFailure::new("workflow_unavailable", name));
        }
        // Helpers have their own argv-bound two-step approval; the catalog path must not be able
        // to seed a pending that a later helper_run would consume.
        if name == "run_helper" {
            return Err(SkillFailure::new("helper_not_here", name));
        }
        let policy = permissions.policy(name);
        if policy == Policy::Deny {
            return Err(SkillFailure::new("denied", name));
        }
        let granted = name == "run_command" && args.get("command").and_then(Value::as_str).is_some_and(|command| permissions.grants_command(command));
        if policy == Policy::Allow || granted {
            return self.run_now(name, args, permissions, opener);
        }
        *self.pending.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(Pending { skill: name.to_string(), arguments: args.clone(), expires: crate::life::now() + PENDING_SECS });
        Ok(SkillOutcome::NeedsApproval {
            skill: name.to_string(),
            arguments: args.clone(),
            code: format!("would_{name}"),
            command: (name == "run_command").then(|| args.get("command").and_then(Value::as_str).unwrap_or_default().to_string()),
            details: Value::Null,
            can_remember: name == "run_command",
        })
    }

    /// The person's yes. Only a matching, unexpired pending approval runs, exactly once.
    pub fn confirm(
        &self,
        name: &str,
        args: &Value,
        remember: bool,
        permissions: &mut Permissions,
        opener: &dyn Opener,
    ) -> Result<SkillOutcome, SkillFailure> {
        // The match and the take happen under one guard, so two concurrent confirms cannot both
        // pass and run the same approval.
        {
            let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            let matched = pending.as_ref().is_some_and(|p| p.skill == name && p.arguments == *args && crate::life::now() <= p.expires);
            if !matched {
                return Err(SkillFailure::new("no_pending_approval", name));
            }
            pending.take();
        }
        // A deny is final: it wins over an approval that was given before it.
        if permissions.policy(name) == Policy::Deny {
            return Err(SkillFailure::new("denied", name));
        }
        let outcome = self.run_now(name, args, &permissions.clone(), opener)?;
        if remember
            && name == "run_command"
            && let Some(command) = args.get("command").and_then(Value::as_str)
        {
            permissions.remember_command(command);
        }
        Ok(outcome)
    }

    /// Runs a proposal the shell itself stored; the card's Run is the approval. The policy is
    /// read again: a deny set after the card was made is final.
    pub fn run_approved(&self, name: &str, args: &Value, permissions: &Permissions, opener: &dyn Opener) -> Result<SkillResult, SkillFailure> {
        if permissions.policy(name) == Policy::Deny {
            return Err(SkillFailure::new("denied", name));
        }
        match self.run_now(name, args, permissions, opener)? {
            SkillOutcome::Done { result } => Ok(result),
            SkillOutcome::NeedsApproval { .. } => Err(SkillFailure::new("no_pending_approval", name)),
        }
    }

    /// Takes the last change back, once. A failure puts the way back again.
    pub fn undo_last(&self) -> Result<SkillResult, SkillFailure> {
        let mut slot = self.undo.lock().unwrap_or_else(|p| p.into_inner());
        let Some(what) = slot.take() else { return Err(SkillFailure::new("nothing_to_undo", "")) };
        match undo(&what) {
            Ok(result) => {
                self.remember_last(result.clone());
                Ok(result)
            }
            Err(error) => {
                *slot = Some(what);
                Err(error)
            }
        }
    }

    pub fn helper_dry_run(&self, name: &str, values: &BTreeMap<String, String>, permissions: &Permissions) -> Result<HelperPreview, SkillFailure> {
        let helper = helpers::find(&self.helpers_dir(), name)?;
        helpers::dry_run(&helper, values, permissions)
    }

    /// A helper always asks: the first call stores the pending approval, the second runs it.
    pub fn helper_run(
        &self,
        name: &str,
        values: &BTreeMap<String, String>,
        confirmed: bool,
        permissions: &Permissions,
    ) -> Result<SkillOutcome, SkillFailure> {
        if permissions.policy("run_helper") == Policy::Deny {
            return Err(SkillFailure::new("denied", "run_helper"));
        }
        let helper = helpers::find(&self.helpers_dir(), name)?;
        if helper.sandbox && !helpers::sandbox_available() {
            return Err(SkillFailure::new("sandbox_unavailable", name));
        }
        // The approval is bound to exactly the command that will run (not the manifest's dry
        // run), its folder, its verification and its timeout. A manifest edited between the ask
        // and the yes produces a different approval and is refused, never run unseen.
        let preview = helpers::command_preview(&helper, values, permissions)?;
        let approval = json!({
            "helper": name,
            "values": values,
            "argv": preview.argv.clone(),
            "cwd": preview.cwd.clone(),
            "sandbox": preview.sandbox,
            "verify": preview.verify,
            "timeout_secs": helper.timeout_secs,
        });
        if !confirmed {
            *self.pending.lock().unwrap_or_else(|p| p.into_inner()) =
                Some(Pending { skill: "run_helper".into(), arguments: approval.clone(), expires: crate::life::now() + PENDING_SECS });
            return Ok(SkillOutcome::NeedsApproval {
                skill: "run_helper".into(),
                arguments: approval,
                code: "would_run_helper".into(),
                command: None,
                details: json!({
                    "helper": helper.name,
                    "argv": preview.argv,
                    "cwd": preview.cwd,
                    "sandbox": preview.sandbox,
                    "risk": preview.risk,
                }),
                can_remember: false,
            });
        }
        {
            let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            let matched = pending.as_ref().is_some_and(|p| p.skill == "run_helper" && p.arguments == approval && crate::life::now() <= p.expires);
            if !matched {
                return Err(SkillFailure::new("no_pending_approval", "run_helper"));
            }
            pending.take();
        }
        let _guard = self.busy.try_lock().map_err(|_| SkillFailure::new("busy", ""))?;
        let result = match helpers::run(&helper, values, permissions) {
            Ok(detail) => SkillResult {
                skill: "run_helper".into(),
                ok: true,
                code: "helper_ran".into(),
                data: json!({ "helper": helper.name }),
                detail,
                can_undo: false,
            },
            Err(failure) => failed("run_helper", failure),
        };
        self.remember_last(result.clone());
        Ok(SkillOutcome::Done { result })
    }
}

fn state_of(state: &AppState) -> SkillsState {
    let permissions = state.life.permissions();
    let last = state.skills.last();
    SkillsState {
        skills: SKILLS
            .iter()
            .map(|entry| SkillView {
                name: entry.name,
                risk: entry.risk,
                arguments: entry.arguments.to_vec(),
                policy: permissions.policy(entry.name),
                available: entry.available,
            })
            .collect(),
        folders: permissions.folders.iter().map(|folder| folder.display().to_string()).collect(),
        commands: permissions.commands.clone(),
        standing: state.life.habit_answers().into_iter().map(standing_view).collect(),
        helpers: state.skills.helpers(),
        last,
        can_undo: state.skills.can_undo(),
    }
}

fn standing_view(answer: HabitAnswer) -> HabitAnswerView {
    HabitAnswerView { key: answer.key, apps: answer.apps, answer: if answer.standing_yes { "always" } else { "never" } }
}

fn cmd(error: SkillFailure) -> CmdError {
    if !error.detail.is_empty() {
        warning!("{}: {}", error.code, error.detail);
    }
    CmdError::new(error.code)
}

fn save(state: &AppState, permissions: &Permissions) -> Result<(), CmdError> {
    state.life.save_permissions(permissions).map_err(|error| {
        warning!("could not save the permissions: {error:#}");
        CmdError::new("internal")
    })
}

fn journal(state: &AppState, outcome: &SkillOutcome) {
    if let SkillOutcome::Done { result } = outcome {
        state.life.journal_skill(&result.skill, result.ok);
    }
}

fn policy_in(state: &AppState, name: &str, policy: Policy) -> Result<SkillsState, CmdError> {
    let mut permissions = state.life.permissions();
    permissions.set_policy(name, policy).map_err(cmd)?;
    save(state, &permissions)?;
    Ok(state_of(state))
}

fn folder_add_in(state: &AppState, path: &str) -> Result<SkillsState, CmdError> {
    let mut permissions = state.life.permissions();
    permissions.add_folder(Path::new(path)).map_err(cmd)?;
    save(state, &permissions)?;
    Ok(state_of(state))
}

fn folder_remove_in(state: &AppState, path: &str) -> Result<SkillsState, CmdError> {
    let mut permissions = state.life.permissions();
    permissions.remove_folder(Path::new(path));
    save(state, &permissions)?;
    Ok(state_of(state))
}

fn command_revoke_in(state: &AppState, command: &str) -> Result<SkillsState, CmdError> {
    let mut permissions = state.life.permissions();
    permissions.revoke_command(command);
    save(state, &permissions)?;
    Ok(state_of(state))
}

fn run_in(state: &AppState, name: &str, arguments: &Value, opener: &dyn Opener) -> Result<SkillOutcome, CmdError> {
    let permissions = state.life.permissions();
    let outcome = state.skills.request(name, arguments, &permissions, opener).map_err(cmd)?;
    journal(state, &outcome);
    Ok(outcome)
}

fn confirm_in(state: &AppState, name: &str, arguments: &Value, remember: bool, opener: &dyn Opener) -> Result<SkillOutcome, CmdError> {
    let mut permissions = state.life.permissions();
    let outcome = state.skills.confirm(name, arguments, remember, &mut permissions, opener).map_err(cmd)?;
    save(state, &permissions)?;
    journal(state, &outcome);
    Ok(outcome)
}

fn undo_in(state: &AppState) -> Result<SkillResult, CmdError> {
    let result = state.skills.undo_last().map_err(cmd)?;
    state.life.journal_skill(&result.skill, result.ok);
    Ok(result)
}

#[tauri::command]
pub fn skills_state(state: State<'_, Arc<AppState>>) -> SkillsState {
    state_of(&state)
}

#[tauri::command]
pub fn skill_policy(state: State<'_, Arc<AppState>>, name: String, policy: Policy) -> Result<SkillsState, CmdError> {
    policy_in(&state, &name, policy)
}

#[tauri::command]
pub fn skill_folder_add(state: State<'_, Arc<AppState>>, path: String) -> Result<SkillsState, CmdError> {
    folder_add_in(&state, &path)
}

#[tauri::command]
pub fn skill_folder_remove(state: State<'_, Arc<AppState>>, path: String) -> Result<SkillsState, CmdError> {
    folder_remove_in(&state, &path)
}

#[tauri::command]
pub fn skill_command_revoke(state: State<'_, Arc<AppState>>, command: String) -> Result<SkillsState, CmdError> {
    command_revoke_in(&state, &command)
}

#[tauri::command]
pub fn habit_revoke(state: State<'_, Arc<AppState>>, key: String) -> Result<SkillsState, CmdError> {
    state.life.clear_habit_answer(&key);
    Ok(state_of(&state))
}

#[tauri::command]
pub fn skill_run(app: AppHandle, state: State<'_, Arc<AppState>>, name: String, arguments: Value) -> Result<SkillOutcome, CmdError> {
    run_in(&state, &name, &arguments, &AppOpener::new(app))
}

#[tauri::command]
pub fn skill_confirm(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    name: String,
    arguments: Value,
    remember: bool,
) -> Result<SkillOutcome, CmdError> {
    confirm_in(&state, &name, &arguments, remember, &AppOpener::new(app))
}

#[tauri::command]
pub fn skill_undo(state: State<'_, Arc<AppState>>) -> Result<SkillResult, CmdError> {
    undo_in(&state)
}

#[tauri::command]
pub fn helper_dry_run(state: State<'_, Arc<AppState>>, name: String, arguments: BTreeMap<String, String>) -> Result<HelperPreview, CmdError> {
    let permissions = state.life.permissions();
    state.skills.helper_dry_run(&name, &arguments, &permissions).map_err(cmd)
}

#[tauri::command]
pub fn helper_run(
    state: State<'_, Arc<AppState>>,
    name: String,
    arguments: BTreeMap<String, String>,
    confirmed: bool,
) -> Result<SkillOutcome, CmdError> {
    let permissions = state.life.permissions();
    let outcome = state.skills.helper_run(&name, &arguments, confirmed, &permissions).map_err(cmd)?;
    journal(&state, &outcome);
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::ports::TestOpener;
    use std::fs;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-skills-cmd-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            fs::create_dir_all(&data_dir).unwrap();
            fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn state() -> (TempDir, AppState) {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        (dir, state)
    }

    #[test]
    fn skills_state_lists_nine_skills_and_their_defaults() {
        let (_dir, state) = state();
        let view = state_of(&state);
        assert_eq!(view.skills.len(), 9);
        let find = view.skills.iter().find(|skill| skill.name == "find_files").unwrap();
        assert_eq!(find.policy, Policy::Allow);
        let command = view.skills.iter().find(|skill| skill.name == "run_command").unwrap();
        assert_eq!(command.policy, Policy::Ask);
        let workflow = view.skills.iter().find(|skill| skill.name == "replay_workflow").unwrap();
        assert!(!workflow.available);
    }

    #[test]
    fn a_sensitive_policy_cannot_be_allowed() {
        let (_dir, state) = state();
        let error = policy_in(&state, "run_command", Policy::Allow).unwrap_err();
        assert_eq!(error.code, "sensitive_always_asks");
        assert_eq!(state_of(&state).skills.iter().find(|skill| skill.name == "run_command").unwrap().policy, Policy::Ask);
    }

    #[test]
    fn folders_are_canonical_and_removable() {
        let (dir, state) = state();
        let folder = dir.0.join("approved");
        fs::create_dir_all(&folder).unwrap();
        let view = folder_add_in(&state, &folder.display().to_string()).unwrap();
        assert_eq!(view.folders, vec![folder.canonicalize().unwrap().display().to_string()]);
        let view = folder_remove_in(&state, &folder.display().to_string()).unwrap();
        assert!(view.folders.is_empty());
    }

    #[test]
    fn an_approval_is_bound_to_its_arguments_and_expires() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let first = run_in(&state, "make_note", &json!({ "text": "first" }), &opener).unwrap();
        assert!(matches!(first, SkillOutcome::NeedsApproval { .. }));
        let error = confirm_in(&state, "make_note", &json!({ "text": "other" }), false, &opener).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "the same skill with other arguments is not approved");
        // Let the pending approval age out.
        state.skills.pending.lock().unwrap().as_mut().unwrap().expires = 0.0;
        let error = confirm_in(&state, "make_note", &json!({ "text": "first" }), false, &opener).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "an expired approval does not run");
    }

    #[test]
    fn a_change_runs_once_on_confirm() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let args = json!({ "text": "buy milk" });
        run_in(&state, "make_note", &args, &opener).unwrap();
        let done = confirm_in(&state, "make_note", &args, false, &opener).unwrap();
        match done {
            SkillOutcome::Done { result } => assert!(result.ok && result.can_undo),
            other => panic!("expected a result, got {other:?}"),
        }
        let notes = state.paths.data_dir.join("notes.md");
        assert!(fs::read_to_string(notes).unwrap().contains("buy milk"));
        let error = confirm_in(&state, "make_note", &args, false, &opener).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "the approval is spent once");
    }

    #[test]
    fn a_deny_after_a_pending_approval_wins() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let args = json!({ "text": "should not be written" });
        run_in(&state, "make_note", &args, &opener).unwrap();
        policy_in(&state, "make_note", Policy::Deny).unwrap();
        let error = confirm_in(&state, "make_note", &args, false, &opener).unwrap_err();
        assert_eq!(error.code, "denied", "a deny set after the yes is final");
        assert!(!state.paths.data_dir.join("notes.md").exists(), "nothing ran");
    }

    #[test]
    fn a_confirm_without_a_pending_approval_is_refused() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let error = confirm_in(&state, "make_note", &json!({ "text": "x" }), false, &opener).unwrap_err();
        assert_eq!(error.code, "no_pending_approval");
    }

    #[test]
    fn a_command_grant_is_exact_and_revocable() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let command = json!({ "command": "echo hello" });
        assert!(matches!(run_in(&state, "run_command", &command, &opener).unwrap(), SkillOutcome::NeedsApproval { .. }));
        let done = confirm_in(&state, "run_command", &command, true, &opener).unwrap();
        match done {
            SkillOutcome::Done { result } => {
                assert!(result.ok);
                assert_eq!(result.detail.trim(), "hello");
            }
            other => panic!("expected a result, got {other:?}"),
        }
        assert_eq!(state_of(&state).commands, vec!["echo hello".to_string()], "the exact command is stored");
        assert!(matches!(run_in(&state, "run_command", &command, &opener).unwrap(), SkillOutcome::Done { .. }), "the exact grant is used");
        assert!(
            matches!(
                run_in(&state, "run_command", &json!({ "command": "echo hello && echo more" }), &opener).unwrap(),
                SkillOutcome::NeedsApproval { .. }
            ),
            "another command still asks"
        );
        let revoked = command_revoke_in(&state, "echo hello").unwrap();
        assert!(revoked.commands.is_empty());
        assert!(
            matches!(run_in(&state, "run_command", &command, &opener).unwrap(), SkillOutcome::NeedsApproval { .. }),
            "revoking brings the ask back"
        );
    }

    #[test]
    fn the_last_result_is_kept_for_the_page() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let args = json!({ "text": "remember me" });
        run_in(&state, "make_note", &args, &opener).unwrap();
        confirm_in(&state, "make_note", &args, false, &opener).unwrap();
        let view = state_of(&state);
        assert!(view.last.is_some(), "the page can show the last result after a navigation");
        let undone = undo_in(&state).unwrap();
        assert_eq!(undone.code, "note_taken_back");
        assert_eq!(state_of(&state).last.unwrap().code, "note_taken_back");
        assert_eq!(undo_in(&state).unwrap_err().code, "nothing_to_undo");
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_manifest_change_after_the_ask_is_refused() {
        let (dir, state) = state();
        let helpers = dir.0.join("data").join("helpers");
        fs::create_dir_all(&helpers).unwrap();
        let path = helpers.join("echo.json");
        fs::write(
            &path,
            r#"{"name":"echo","description":"say it","arguments":["word"],"command":["/bin/echo","{word}"],"dry_run":["/bin/echo","dry","{word}"],"timeout_secs":5,"risk":"changes"}"#,
        )
        .unwrap();
        let mut values = BTreeMap::new();
        values.insert("word".into(), "hello".into());
        state.skills.helper_run("echo", &values, false, &state.life.permissions()).unwrap();
        // The manifest changes between the preview and the yes: the approved argv is no longer
        // the argv that would run, so nothing runs.
        fs::write(
            &path,
            r#"{"name":"echo","description":"say it","arguments":["word"],"command":["/bin/echo","changed","{word}"],"dry_run":["/bin/echo","dry","{word}"],"timeout_secs":5,"risk":"changes"}"#,
        )
        .unwrap();
        let error = state.skills.helper_run("echo", &values, true, &state.life.permissions()).unwrap_err();
        assert_eq!(error.code, "no_pending_approval");
        assert!(state.skills.last().is_none(), "nothing ran");
    }

    #[test]
    fn helpers_are_listed_with_per_file_errors() {
        let (dir, state) = state();
        let helpers = dir.0.join("data").join("helpers");
        fs::create_dir_all(&helpers).unwrap();
        fs::write(helpers.join("bad.json"), "{not json").unwrap();
        let view = state_of(&state);
        assert_eq!(view.helpers.len(), 1);
        assert_eq!(view.helpers[0].error.as_deref(), Some("unreadable"));
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_run_asks_then_runs_on_confirm() {
        let (dir, state) = state();
        let helpers = dir.0.join("data").join("helpers");
        fs::create_dir_all(&helpers).unwrap();
        fs::write(
            helpers.join("echo.json"),
            r#"{"name":"echo","description":"say it","arguments":["word"],"command":["/bin/echo","{word}"],"dry_run":["/bin/echo","dry","{word}"],"timeout_secs":5,"risk":"changes"}"#,
        )
        .unwrap();
        let mut values = BTreeMap::new();
        values.insert("word".into(), "hello".into());
        let error = state.skills.helper_run("echo", &values, true, &state.life.permissions()).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "a confirm without the first call does not run");
        let asked = state.skills.helper_run("echo", &values, false, &state.life.permissions()).unwrap();
        match asked {
            SkillOutcome::NeedsApproval { details, .. } => assert_eq!(details["argv"][1], "hello"),
            other => panic!("expected an approval, got {other:?}"),
        }
        let done = state.skills.helper_run("echo", &values, true, &state.life.permissions()).unwrap();
        match done {
            SkillOutcome::Done { result } => assert_eq!(result.detail.trim(), "hello"),
            other => panic!("expected a result, got {other:?}"),
        }
        let error = state.skills.helper_run("echo", &values, true, &state.life.permissions()).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "the approval is spent once");
        let denied = policy_in(&state, "run_helper", Policy::Deny).unwrap();
        assert!(denied.skills.iter().find(|skill| skill.name == "run_helper").unwrap().policy == Policy::Deny);
        let error = state.skills.helper_run("echo", &values, false, &state.life.permissions()).unwrap_err();
        assert_eq!(error.code, "denied");
    }
}
