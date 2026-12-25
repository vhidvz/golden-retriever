//! The skills host and the commands the panel calls.
//!
//! The shell is the authority: it holds the pending approval, decides whether a run may go
//! ahead, runs one skill at a time, and keeps the last result and its way back. The page only
//! sends a name, arguments and the person's answers.

use super::helpers::{self, HelperPreview, HelperView};
use super::{Permissions, Policy, PrivateSkill, Risk, SKILLS, SkillFailure, SkillResult, Undo, UndoArchive, execute, skill, undo};
use crate::AppState;
use crate::error::CmdError;
use crate::log::warning;
use crate::ports::{AppOpener, Opener};
use buddy_core::patterns::HabitAnswer;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// The person's own private skills (FR-SKILL-12), newest first.
    pub private_skills: Vec<PrivateSkill>,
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
    /// Where the last undo survives a restart; the store is the archive.
    archive: Arc<dyn UndoArchive>,
    last: Mutex<Option<SkillResult>>,
    undo: Mutex<Option<Undo>>,
    pending: Mutex<Option<Pending>>,
    busy: Mutex<()>,
    /// Bumped whenever the stored undo changes, so a desktop task can tell a skill change
    /// made during it from an older one (D-069).
    undo_generation: AtomicU64,
}

/// Whether a card's identity names the stored approval. A helper card knows its helper and
/// values (the stored approval also carries the previewed argv, folder and limits, which the
/// host checks again on confirm); every other card carries the exact arguments.
fn pending_matches(p: &Pending, arguments: &Value) -> bool {
    if p.skill == "run_helper" {
        p.arguments.get("helper") == arguments.get("helper") && p.arguments.get("values") == arguments.get("values")
    } else {
        p.arguments == *arguments
    }
}

fn failed(skill: &str, failure: SkillFailure) -> SkillResult {
    SkillResult { skill: skill.to_string(), ok: false, code: failure.code.to_string(), data: Value::Null, detail: failure.detail, can_undo: false }
}

impl Skills {
    pub fn new(data_dir: PathBuf, archive: Arc<dyn UndoArchive>) -> Skills {
        let undo = archive.load();
        Skills {
            data_dir,
            archive,
            last: Mutex::new(None),
            undo: Mutex::new(undo),
            pending: Mutex::new(None),
            busy: Mutex::new(()),
            undo_generation: AtomicU64::new(0),
        }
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

    /// Changes whenever the stored undo is replaced or cleared (D-069).
    pub fn undo_generation(&self) -> u64 {
        self.undo_generation.load(Ordering::SeqCst)
    }

    pub fn helpers(&self) -> Vec<HelperView> {
        helpers::load_all(&self.helpers_dir())
    }

    fn remember_last(&self, result: SkillResult) {
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
    }

    /// Records a result produced by a skill routed through another host (the workflow replay).
    pub fn record_external(&self, result: SkillResult) {
        self.remember_last(result);
    }

    /// Stores a shell-routed skill's approval exactly as the person will see it.
    pub(crate) fn offer_pending(&self, name: &str, arguments: &Value) -> SkillOutcome {
        *self.pending.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(Pending { skill: name.to_string(), arguments: arguments.clone(), expires: crate::life::now() + PENDING_SECS });
        SkillOutcome::NeedsApproval {
            skill: name.to_string(),
            arguments: arguments.clone(),
            code: format!("would_{name}"),
            command: None,
            details: Value::Null,
            can_remember: false,
        }
    }

    /// Consumes an approval bound to these exact arguments, once.
    pub(crate) fn take_pending(&self, name: &str, arguments: &Value) -> Result<(), SkillFailure> {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let matched = pending.as_ref().is_some_and(|p| p.skill == name && p.arguments == *arguments && crate::life::now() <= p.expires);
        if !matched {
            return Err(SkillFailure::new("no_pending_approval", name));
        }
        pending.take();
        Ok(())
    }

    fn run_now(&self, name: &str, args: &Value, permissions: &Permissions, opener: &dyn Opener) -> Result<SkillOutcome, SkillFailure> {
        let _guard = self.busy.try_lock().map_err(|_| SkillFailure::new("busy", ""))?;
        let result = match execute(name, args, permissions, &self.data_dir, opener) {
            Ok(executed) => {
                // A look or a non-undoable change does not erase the last change's way back.
                if let Some(step_back) = executed.undo {
                    self.archive.save(Some(&step_back));
                    *self.undo.lock().unwrap_or_else(|p| p.into_inner()) = Some(step_back);
                    self.undo_generation.fetch_add(1, Ordering::SeqCst);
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

    /// Takes the last change back, once. A failure puts the way back again. Serialized with
    /// new runs so a concurrent change cannot save an undo the archive then clears.
    pub fn undo_last(&self) -> Result<SkillResult, SkillFailure> {
        self.undo_last_checked(None)
    }

    /// Like [`undo_last`](Self::undo_last), but only when the stored undo is still the one
    /// from `expected` (D-069: a desktop task's rewind never takes back a newer change).
    pub fn undo_last_if_generation(&self, expected: u64) -> Result<SkillResult, SkillFailure> {
        self.undo_last_checked(Some(expected))
    }

    fn undo_last_checked(&self, expected: Option<u64>) -> Result<SkillResult, SkillFailure> {
        let _guard = self.busy.try_lock().map_err(|_| SkillFailure::new("busy", ""))?;
        let mut slot = self.undo.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(expected) = expected
            && self.undo_generation.load(Ordering::SeqCst) != expected
        {
            return Err(SkillFailure::new("undo_changed", ""));
        }
        let Some(what) = slot.take() else { return Err(SkillFailure::new("nothing_to_undo", "")) };
        match undo(&what) {
            Ok(result) => {
                self.archive.save(None);
                self.undo_generation.fetch_add(1, Ordering::SeqCst);
                self.remember_last(result.clone());
                Ok(result)
            }
            Err(error) => {
                *slot = Some(what);
                Err(error)
            }
        }
    }

    /// Takes back a pending approval the person has not answered yet, so its card's Cancel
    /// really withdraws it instead of only hiding it from the page. It only clears the
    /// approval that matches the card the person cancelled: the page can hold an old card
    /// while a newer approval owns the one pending slot.
    pub fn revoke_pending(&self, skill: &str, arguments: &Value) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        let matched = pending.as_ref().is_some_and(|p| p.skill == skill && pending_matches(p, arguments));
        if matched {
            pending.take();
        }
        matched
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
        private_skills: {
            let mut skills = state.life.private_skills().unwrap_or_default();
            skills.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(b.id.cmp(&a.id)));
            skills
        },
        last,
        can_undo: state.skills.can_undo(),
    }
}

fn standing_view(answer: HabitAnswer) -> HabitAnswerView {
    HabitAnswerView { key: answer.key, apps: answer.apps, answer: if answer.standing_yes { "always" } else { "never" } }
}

const PRIVATE_TITLE_MAX: usize = 120;
const PRIVATE_DESCRIPTION_MAX: usize = 500;
const PRIVATE_BODY_MAX: usize = 20_000;

/// Validates one private skill's fields. The body stays the person's own text; it is never
/// parsed or executed here, and it cannot widen the read-only tool scope.
fn clean_private_skill(title: &str, description: &str, body: &str) -> Result<(String, String, String), SkillFailure> {
    let title = title.trim().to_string();
    let description = description.trim().to_string();
    let body = body.trim().to_string();
    if title.is_empty() || title.chars().count() > PRIVATE_TITLE_MAX || title.chars().any(char::is_control) {
        return Err(SkillFailure::new("invalid_request", "title"));
    }
    if description.chars().count() > PRIVATE_DESCRIPTION_MAX || description.contains('\0') {
        return Err(SkillFailure::new("invalid_request", "description"));
    }
    if body.is_empty() || body.chars().count() > PRIVATE_BODY_MAX || body.contains('\0') {
        return Err(SkillFailure::new("invalid_request", "body"));
    }
    Ok((title, description, body))
}

fn private_skill_save_in(state: &AppState, id: Option<i64>, title: String, description: String, body: String) -> Result<SkillsState, CmdError> {
    let (title, description, body) = clean_private_skill(&title, &description, &body).map_err(cmd)?;
    let saved = state.life.save_private_skill(id, &title, &description, &body).map_err(|error| {
        warning!("could not save a private skill: {error:#}");
        CmdError::new("internal")
    })?;
    if saved.is_none() {
        return Err(CmdError::new("unknown_private_skill"));
    }
    Ok(state_of(state))
}

fn private_skill_delete_in(state: &AppState, id: i64) -> Result<SkillsState, CmdError> {
    let deleted = state.life.delete_private_skill(id).map_err(|error| {
        warning!("could not delete a private skill: {error:#}");
        CmdError::new("internal")
    })?;
    if !deleted {
        return Err(CmdError::new("unknown_private_skill"));
    }
    Ok(state_of(state))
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
        state.life.task_done(result.ok);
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

/// Resolves the routine a `replay_workflow` call names, by id, by name, or both; a mismatched
/// pair is refused rather than silently picking one.
fn replay_target(state: &AppState, arguments: &Value) -> Result<buddy_core::workflow::Workflow, SkillFailure> {
    let id = match arguments.get("id") {
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::String(text)) => text.trim().parse::<u64>().ok(),
        Some(Value::Null) | None => None,
        Some(_) => return Err(SkillFailure::new("invalid_request", "id")),
    };
    let name = arguments.get("workflow").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty());
    let workflows = state.life.workflows();
    if let Some(id) = id {
        let found = workflows.into_iter().find(|workflow| workflow.id == id).ok_or_else(|| SkillFailure::new("unknown_workflow", "id"))?;
        if let Some(name) = name
            && !found.name.eq_ignore_ascii_case(name)
        {
            return Err(SkillFailure::new("unknown_workflow", "name does not match id"));
        }
        return Ok(found);
    }
    if let Some(name) = name {
        return workflows
            .into_iter()
            .find(|workflow| workflow.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| SkillFailure::new("unknown_workflow", "name"));
    }
    Err(SkillFailure::new("invalid_request", "workflow or id"))
}

fn replay_start(state: &Arc<AppState>, workflow: &buddy_core::workflow::Workflow) -> Result<SkillResult, SkillFailure> {
    match crate::workflows::start_replay_for_skill(state, workflow.id) {
        Ok(started) => {
            let result = SkillResult {
                skill: "replay_workflow".to_string(),
                ok: true,
                code: "workflow_started".to_string(),
                data: json!({ "id": started.id, "name": started.name }),
                detail: String::new(),
                can_undo: false,
            };
            state.skills.record_external(result.clone());
            Ok(result)
        }
        Err(code) => Err(SkillFailure::new(code, workflow.name.clone())),
    }
}

/// The `replay_workflow` skill's security path: deny is final, Allow starts at once, Ask stores
/// an approval bound to the routine's id, name and a fingerprint of its steps.
fn replay_request_in(state: &Arc<AppState>, arguments: &Value) -> Result<SkillOutcome, CmdError> {
    let permissions = state.life.permissions();
    if permissions.policy("replay_workflow") == Policy::Deny {
        return Err(cmd(SkillFailure::new("denied", "replay_workflow")));
    }
    let workflow = replay_target(state, arguments).map_err(cmd)?;
    if permissions.policy("replay_workflow") == Policy::Allow {
        return replay_start(state, &workflow).map(|result| SkillOutcome::Done { result }).map_err(cmd);
    }
    let normalized = json!({
        "workflow": workflow.name,
        "id": workflow.id,
        "fingerprint": crate::workflows::workflow_fingerprint(&workflow),
    });
    Ok(state.skills.offer_pending("replay_workflow", &normalized))
}

fn replay_confirm_in(state: &Arc<AppState>, arguments: &Value) -> Result<SkillOutcome, CmdError> {
    let permissions = state.life.permissions();
    if permissions.policy("replay_workflow") == Policy::Deny {
        return Err(cmd(SkillFailure::new("denied", "replay_workflow")));
    }
    state.skills.take_pending("replay_workflow", arguments).map_err(cmd)?;
    let workflow = replay_target(state, arguments).map_err(cmd)?;
    let expected = arguments.get("fingerprint").and_then(Value::as_str).unwrap_or_default();
    if expected.is_empty() || expected != crate::workflows::workflow_fingerprint(&workflow) {
        return Err(cmd(SkillFailure::new("workflow_changed", workflow.name)));
    }
    replay_start(state, &workflow).map(|result| SkillOutcome::Done { result }).map_err(cmd)
}

fn run_shared(state: &Arc<AppState>, name: &str, arguments: &Value, opener: &dyn Opener) -> Result<SkillOutcome, CmdError> {
    if name == "replay_workflow" {
        return replay_request_in(state, arguments);
    }
    run_in(state, name, arguments, opener)
}

fn confirm_shared(state: &Arc<AppState>, name: &str, arguments: &Value, remember: bool, opener: &dyn Opener) -> Result<SkillOutcome, CmdError> {
    if name == "replay_workflow" {
        return replay_confirm_in(state, arguments);
    }
    confirm_in(state, name, arguments, remember, opener)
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
    state.life.task_done(result.ok);
    Ok(result)
}

#[tauri::command]
pub fn skills_state(state: State<'_, Arc<AppState>>) -> SkillsState {
    state_of(&state)
}

#[tauri::command]
pub fn private_skill_save(
    state: State<'_, Arc<AppState>>,
    id: Option<i64>,
    title: String,
    description: String,
    body: String,
) -> Result<SkillsState, CmdError> {
    private_skill_save_in(&state, id, title, description, body)
}

#[tauri::command]
pub fn private_skill_delete(state: State<'_, Arc<AppState>>, id: i64) -> Result<SkillsState, CmdError> {
    private_skill_delete_in(&state, id)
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
    run_shared(&state, &name, &arguments, &AppOpener::new(app))
}

#[tauri::command]
pub fn skill_confirm(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    name: String,
    arguments: Value,
    remember: bool,
) -> Result<SkillOutcome, CmdError> {
    confirm_shared(&state, &name, &arguments, remember, &AppOpener::new(app))
}

#[tauri::command]
pub fn skill_approval_revoke(state: State<'_, Arc<AppState>>, skill: String, arguments: Value) -> bool {
    state.skills.revoke_pending(&skill, &arguments)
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
    fn private_skills_are_created_updated_listed_deleted_and_exported() {
        let (_dir, state) = state();
        assert!(state_of(&state).private_skills.is_empty());
        let created =
            private_skill_save_in(&state, None, "  Morning notes ".into(), "A short checklist".into(), "Check the calendar\nOpen mail".into())
                .unwrap();
        assert_eq!(created.private_skills.len(), 1);
        let first = created.private_skills[0].clone();
        assert_eq!(first.id, 1);
        assert_eq!(first.title, "Morning notes", "trimmed");
        assert_eq!(first.description, "A short checklist");

        let updated = private_skill_save_in(&state, Some(first.id), "Evening notes".into(), "".into(), "Check the calendar".into()).unwrap();
        assert_eq!(updated.private_skills.len(), 1, "an update does not add a row");
        assert_eq!(updated.private_skills[0].title, "Evening notes");
        assert_eq!(updated.private_skills[0].created_at, first.created_at);

        let second = private_skill_save_in(&state, None, "Second".into(), "".into(), "Body".into()).unwrap();
        assert_eq!(second.private_skills.len(), 2);
        assert_eq!(second.private_skills.iter().map(|skill| skill.id).max(), Some(2));

        // The export carries the private skills inside the state document, and no server is involved.
        let export = state.life.export(state.now_unix()).unwrap();
        let exported = export["state"]["private_skills"].as_array().expect("exported private skills");
        assert!(exported.iter().any(|skill| skill["title"] == "Second"));
        assert!(export.to_string().contains("Check the calendar"));

        let after = private_skill_delete_in(&state, first.id).unwrap();
        assert_eq!(after.private_skills.len(), 1);
        assert_eq!(private_skill_delete_in(&state, first.id).unwrap_err().code, "unknown_private_skill");
        assert_eq!(private_skill_save_in(&state, Some(99), "T".into(), "".into(), "B".into()).unwrap_err().code, "unknown_private_skill");
    }

    #[test]
    fn a_private_skill_refuses_empty_or_oversized_fields() {
        let (_dir, state) = state();
        assert_eq!(private_skill_save_in(&state, None, "  ".into(), "".into(), "Body".into()).unwrap_err().code, "invalid_request");
        assert_eq!(private_skill_save_in(&state, None, "Title".into(), "".into(), "  ".into()).unwrap_err().code, "invalid_request");
        assert_eq!(private_skill_save_in(&state, None, "x".repeat(121), "".into(), "Body".into()).unwrap_err().code, "invalid_request");
        assert_eq!(private_skill_save_in(&state, None, "Title".into(), "d".repeat(501), "Body".into()).unwrap_err().code, "invalid_request");
        assert_eq!(private_skill_save_in(&state, None, "Title".into(), "".into(), "b".repeat(20_001)).unwrap_err().code, "invalid_request");
        assert!(state_of(&state).private_skills.is_empty(), "nothing invalid was stored");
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
        assert!(workflow.available, "the shell routes replay_workflow to the workflows host");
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

    #[test]
    fn the_last_undo_survives_a_restart_and_remains_single_use() {
        let dir = TempDir::new();
        let opener = TestOpener::new();
        let args = json!({ "text": "still here after a restart" });
        {
            let state = AppState::new(dir.paths(), None).unwrap();
            run_in(&state, "make_note", &args, &opener).unwrap();
            confirm_in(&state, "make_note", &args, false, &opener).unwrap();
            assert!(state_of(&state).can_undo);
        }
        let restarted = AppState::new(dir.paths(), None).unwrap();
        assert!(state_of(&restarted).can_undo, "the way back is kept in the store");
        let undone = undo_in(&restarted).unwrap();
        assert_eq!(undone.code, "note_taken_back");
        assert!(!state_of(&restarted).can_undo, "taken back once and gone");
        let note = dir.0.join("data").join("notes.md");
        let text = fs::read_to_string(&note).unwrap_or_default();
        assert!(!text.contains("still here after a restart"), "the note is really gone from the file");
        assert_eq!(undo_in(&restarted).unwrap_err().code, "nothing_to_undo");
        drop(restarted);
        let again = AppState::new(dir.paths(), None).unwrap();
        assert!(!state_of(&again).can_undo, "a spent undo is not brought back by another restart");
    }

    #[test]
    fn revoking_a_pending_approval_withdraws_it_and_refuses_another_cards_identity() {
        let (_dir, state) = state();
        let opener = TestOpener::new();
        let args = json!({ "text": "should never be written" });
        assert!(matches!(run_in(&state, "make_note", &args, &opener).unwrap(), SkillOutcome::NeedsApproval { .. }));
        // A different card (other arguments, or another skill) does not withdraw this approval.
        assert!(!state.skills.revoke_pending("make_note", &json!({ "text": "something else" })));
        assert!(!state.skills.revoke_pending("open_app", &args));
        assert_eq!(
            confirm_in(&state, "open_app", &json!({ "name": "x" }), false, &opener).unwrap_err().code,
            "no_pending_approval",
            "the other card was not withdrawn"
        );
        assert!(state.skills.revoke_pending("make_note", &args), "the matching waiting approval was withdrawn");
        let error = confirm_in(&state, "make_note", &args, false, &opener).unwrap_err();
        assert_eq!(error.code, "no_pending_approval", "a withdrawn approval cannot be confirmed");
        assert!(!state.paths.data_dir.join("notes.md").exists(), "nothing ran");
        assert!(!state.skills.revoke_pending("make_note", &args), "nothing left to revoke");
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

    #[tokio::test]
    async fn replay_skill_asks_once_binds_the_routine_steps_and_starts_the_replay() {
        let (_dir, app_state) = state();
        let app_state = Arc::new(app_state);
        let saved = app_state
            .life
            .record_workflow_steps(
                "Manual",
                vec![
                    buddy_core::workflow::WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                    buddy_core::workflow::WorkflowStep::Manual { app: "browser".into(), note: "Do B".into() },
                ],
            )
            .unwrap();
        let opener = TestOpener::new();
        let args = json!({ "workflow": "Manual", "id": saved.id.to_string() });
        let offered = run_shared(&app_state, "replay_workflow", &args, &opener).unwrap();
        let approval_args = match offered {
            SkillOutcome::NeedsApproval { skill, arguments, .. } => {
                assert_eq!(skill, "replay_workflow");
                assert_eq!(arguments["id"], json!(saved.id));
                assert!(arguments["fingerprint"].as_str().is_some_and(|value| !value.is_empty()));
                arguments
            }
            other => panic!("expected approval, got {other:?}"),
        };
        // Editing the routine between ask and yes changes its fingerprint, so the yes is refused.
        app_state
            .life
            .update_workflow_steps(
                saved.id,
                "Manual",
                vec![
                    buddy_core::workflow::WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                    buddy_core::workflow::WorkflowStep::Manual { app: "terminal".into(), note: "Changed".into() },
                ],
            )
            .unwrap();
        let error = confirm_shared(&app_state, "replay_workflow", &approval_args, false, &opener).unwrap_err();
        assert_eq!(error.code, "workflow_changed");
        assert!(!app_state.workflows.is_active());

        // Ask again on the current routine, confirm, and the host starts the replay.
        let offered = run_shared(&app_state, "replay_workflow", &args, &opener).unwrap();
        let approval_args = match offered {
            SkillOutcome::NeedsApproval { arguments, .. } => arguments,
            other => panic!("expected approval, got {other:?}"),
        };
        let done = confirm_shared(&app_state, "replay_workflow", &approval_args, false, &opener).unwrap();
        match done {
            SkillOutcome::Done { result } => {
                assert!(result.ok);
                assert_eq!(result.code, "workflow_started");
                assert_eq!(result.data["name"], "Manual");
            }
            other => panic!("expected done, got {other:?}"),
        }
        for _ in 0..100 {
            if app_state.workflows.replay().status == crate::workflows::ReplayStatus::WaitingManual {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(app_state.workflows.replay().status, crate::workflows::ReplayStatus::WaitingManual);
        assert!(app_state.workflows.stop());
        for _ in 0..100 {
            if !app_state.workflows.is_active() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(app_state.workflows.replay().status, crate::workflows::ReplayStatus::Stopped);
    }

    #[test]
    fn replay_skill_refuses_a_denied_policy_unknown_routine_and_mismatched_id() {
        let (_dir, app_state) = state();
        let app_state = Arc::new(app_state);
        let opener = TestOpener::new();
        let saved = app_state
            .life
            .record_workflow_steps(
                "Manual",
                vec![
                    buddy_core::workflow::WorkflowStep::Manual { app: "editor".into(), note: "Do A".into() },
                    buddy_core::workflow::WorkflowStep::Manual { app: "terminal".into(), note: "Do B".into() },
                ],
            )
            .unwrap();
        assert_eq!(
            run_shared(&app_state, "replay_workflow", &json!({ "workflow": "Nope", "id": saved.id }), &opener).unwrap_err().code,
            "unknown_workflow"
        );
        assert_eq!(
            run_shared(&app_state, "replay_workflow", &json!({ "workflow": "Other", "id": saved.id }), &opener).unwrap_err().code,
            "unknown_workflow"
        );
        let mut permissions = app_state.life.permissions();
        permissions.set_policy("replay_workflow", Policy::Deny).unwrap();
        app_state.life.save_permissions(&permissions).unwrap();
        assert_eq!(run_shared(&app_state, "replay_workflow", &json!({ "workflow": "Manual", "id": saved.id }), &opener).unwrap_err().code, "denied");
    }
}
