//! The notice commands: what he wants the person to see, and what they did about it.
//!
//! The board lives in `buddy-core`; the shell persists it, feeds it the simulation and turns a
//! card's action into a need, an offer answer or a skill run. The page only sends a key and an
//! action; it never supplies the arguments of a run.

use crate::AppState;
use crate::error::CmdError;
use crate::log::warning;
use crate::ports::AppOpener;
use buddy_core::notices::{Notice, NoticeKind};
use buddy_core::sim::Answer;
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NoticesView {
    pub notices: Vec<Notice>,
    pub unread: usize,
    pub quiet: bool,
}

fn view(state: &AppState) -> NoticesView {
    let (notices, unread, quiet) = state.life.notices();
    NoticesView { notices, unread, quiet }
}

fn offer_parts(notice: &Notice) -> Option<(String, String, String)> {
    let id = notice.data["id"].as_str()?.to_string();
    let habit = notice.data["habit"].as_str()?.to_string();
    let app = notice.data["app"].as_str()?.to_string();
    Some((id, habit, app))
}

/// Runs the offered app through the `open_app` skill. The card answer or a standing yes is the
/// approval; a failed run leaves a result card with its code so the person sees it.
pub(crate) fn open_offered_app(state: &AppState, app: &str, opener: &dyn crate::ports::Opener) -> bool {
    let arguments = json!({ "name": app });
    let permissions = state.life.permissions();
    let result = match state.skills.run_approved("open_app", &arguments, &permissions, opener) {
        Ok(result) => result,
        Err(failure) => {
            warning!("offer open_app {app}: {}", failure.code);
            state.life.journal_skill("open_app", false);
            state.life.notice_record_result("open_app", &arguments, false, failure.code);
            state.life.task_done(false);
            return false;
        }
    };
    state.life.journal_skill("open_app", result.ok);
    if !result.ok {
        state.life.notice_record_result("open_app", &arguments, false, &result.code);
    }
    state.life.task_done(result.ok);
    result.ok
}

fn notices_action_with(
    state: &AppState,
    key: &str,
    action: &str,
    opener: &dyn crate::ports::Opener,
    app: Option<&AppHandle>,
) -> Result<NoticesView, CmdError> {
    state.life.journal("notice_action", &json!({ "key": key, "action": action }));
    if action == "clear" {
        state.life.notice_clear();
        return Ok(view(state));
    }
    let notice = state.life.notice(key).ok_or_else(|| CmdError::new("unknown_notice"))?;
    if notice.kind == NoticeKind::WorkflowOffer {
        let answer = match action {
            "yes" => Answer::Yes,
            "always" => Answer::Always,
            "not_now" => Answer::No,
            "never" | "dont_offer_here" => Answer::Never,
            _ => return Err(CmdError::new("unknown_action")),
        };
        let id = notice.data["id"].as_str().unwrap_or_default().to_string();
        let shape = notice.data["shape"].as_str().unwrap_or_default().to_string();
        state.life.answer_workflow_offer(key, &id, &shape, answer);
        return Ok(view(state));
    }
    match action {
        "later" => {
            state.life.notice_later(key);
        }
        "dismiss" => {
            state.life.notice_remove(key);
        }
        "feed" | "water" | "play" | "pet" | "sleep" if notice.kind == NoticeKind::Need => {
            let Some(app) = app else { return Err(CmdError::new("internal")) };
            let command = crate::life::command_for(action)?;
            state.life.apply(app, command);
            state.life.notice_remove(key);
        }
        "run" if notice.kind == NoticeKind::Proposal => {
            // Claim first: a second Run (or a second session) finds no proposal and does nothing.
            let Some(proposal) = state.life.notice_claim(key) else { return Err(CmdError::new("unknown_notice")) };
            let permissions = state.life.permissions();
            let result = state.skills.run_approved(&proposal.skill, &proposal.arguments, &permissions, opener);
            match result {
                Ok(result) => {
                    state.life.journal_skill(&result.skill, result.ok);
                    state.life.task_done(result.ok);
                    state.life.notice_record_result(&proposal.skill, &proposal.arguments, result.ok, &result.code);
                }
                Err(failure) if failure.code == "busy" => {
                    // Another skill is still running: put the request back rather than spend it.
                    state.life.notice_propose(&proposal.skill, &proposal.arguments);
                }
                Err(failure) => {
                    // The code only: a command's own output never reaches the log through here.
                    warning!("proposal {}: {}", proposal.skill, failure.code);
                    state.life.task_done(false);
                    state.life.notice_record_result(&proposal.skill, &proposal.arguments, false, failure.code);
                }
            }
        }
        "not_now" if notice.kind == NoticeKind::Offer => {
            if let Some((id, habit, _app)) = offer_parts(&notice) {
                state.life.answer_offer(&id, false);
                state.life.offer_answered(Some(&habit), Answer::No);
            }
        }
        "not_now" if notice.kind == NoticeKind::Proposal => {
            state.life.notice_remove(key);
        }
        "yes" | "always" if notice.kind == NoticeKind::Offer => {
            if let Some((id, habit, app)) = offer_parts(&notice) {
                let answer = if action == "always" { Answer::Always } else { Answer::Yes };
                state.life.answer_offer(&id, false);
                state.life.offer_answered(Some(&habit), answer);
                open_offered_app(state, &app, opener);
            }
        }
        "never" if notice.kind == NoticeKind::Offer => {
            if let Some((id, habit, _app)) = offer_parts(&notice) {
                state.life.answer_offer(&id, true);
                state.life.offer_answered(Some(&habit), Answer::Never);
            }
        }
        "dont_offer_here" if notice.kind == NoticeKind::Offer => {
            if let Some((id, habit, _app)) = offer_parts(&notice) {
                state.life.answer_offer(&id, true);
                state.life.offer_answered(Some(&habit), Answer::Never);
            }
        }
        "dont_offer_here" if notice.kind == NoticeKind::Proposal => {
            let skill = notice.data["skill"].as_str().unwrap_or_default().to_string();
            let mut permissions = state.life.permissions();
            permissions.set_policy(&skill, crate::skills::Policy::Deny).map_err(|_| CmdError::new("unknown_notice"))?;
            state.life.save_permissions(&permissions).map_err(|error| {
                warning!("could not save the skills policy: {error:#}");
                CmdError::new("internal")
            })?;
            state.life.notice_remove(key);
        }
        _ => return Err(CmdError::new("unknown_action")),
    }
    Ok(view(state))
}

fn notices_seen_with(state: &AppState, visible: bool) -> NoticesView {
    if visible {
        state.life.notice_seen();
    }
    view(state)
}

#[tauri::command]
pub fn notices_list(state: State<'_, Arc<AppState>>) -> NoticesView {
    view(&state)
}

/// Marks the cards seen only while the panel is actually visible: a hidden window that still
/// holds the page must not clear the badge.
#[tauri::command]
pub fn notices_seen(app: AppHandle, state: State<'_, Arc<AppState>>) -> NoticesView {
    let visible = app.get_webview_window("panel").is_some_and(|window| window.is_visible().unwrap_or(false));
    notices_seen_with(&state, visible)
}

#[tauri::command]
pub fn notices_action(app: AppHandle, state: State<'_, Arc<AppState>>, key: String, action: String) -> Result<NoticesView, CmdError> {
    let opener = AppOpener::new(app.clone());
    notices_action_with(&state, &key, &action, &opener, Some(&app))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::ports::TestOpener;
    use buddy_core::Command;
    use std::fs;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-notices-{}", uuid::Uuid::new_v4()));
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

    #[test]
    fn notices_use_the_simulation_state() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let needs = buddy_core::needs::Needs { hunger: 0.9, ..buddy_core::needs::Needs::default() };
        state.life.set_needs_for_test(needs);
        let shown = view(&state);
        assert!(shown.notices.iter().any(|notice| notice.key == "need-hunger"));
        state.life.apply_for_test(Command::Feed);
        let after = view(&state);
        assert!(!after.notices.iter().any(|notice| notice.key == "need-hunger"), "the bowl is out, the card clears");
    }

    #[test]
    fn notices_survive_a_reopen() {
        let dir = TempDir::new();
        {
            let state = AppState::new(dir.paths(), None).unwrap();
            state.life.notice_propose("make_note", &json!({ "text": "kept" }));
            assert_eq!(view(&state).unread, 1);
        }
        let state = AppState::new(dir.paths(), None).unwrap();
        let view = view(&state);
        assert_eq!(view.notices.len(), 1, "the board is read back");
        assert_eq!(view.notices[0].kind, NoticeKind::Proposal);
        assert_eq!(view.unread, 1, "the unread count survives a restart");
    }

    #[test]
    fn seen_marks_only_when_visible() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        state.life.notice_propose("make_note", &json!({ "text": "x" }));
        assert_eq!(notices_seen_with(&state, false).unread, 1, "a hidden panel does not clear the badge");
        assert_eq!(notices_seen_with(&state, true).unread, 0);
    }

    #[test]
    fn a_proposal_runs_through_the_notice_action_and_leaves_a_result() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = state.life.notice_propose("make_note", &json!({ "text": "from a proposal" }));
        let view = notices_action_with(&state, &key, "run", &opener, None).unwrap();
        assert!(view.notices.iter().any(|notice| notice.kind == NoticeKind::Result), "{:?}", view.notices);
        assert!(fs::read_to_string(state.paths.data_dir.join("notes.md")).unwrap().contains("from a proposal"));
        let last = state.skills.last().expect("the full result is on the Skills page");
        assert!(last.ok);
    }

    #[test]
    fn a_deny_after_a_proposal_wins() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = state.life.notice_propose("make_note", &json!({ "text": "late" }));
        let mut permissions = state.life.permissions();
        permissions.set_policy("make_note", crate::skills::Policy::Deny).unwrap();
        state.life.save_permissions(&permissions).unwrap();
        let view = notices_action_with(&state, &key, "run", &opener, None).unwrap();
        assert!(
            view.notices.iter().any(|notice| notice.kind == NoticeKind::Result && notice.data["ok"] == false && notice.data["code"] == "denied"),
            "{:?}",
            view.notices
        );
        assert!(!state.paths.data_dir.join("notes.md").exists(), "a deny is final, even for a waiting card");
    }

    #[test]
    fn an_expired_proposal_cannot_run() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = state.life.notice_propose("make_note", &json!({ "text": "late" }));
        // Age the card out; the board's update removes it on the next read.
        state.life.notice_remove(&key);
        let error = notices_action_with(&state, &key, "run", &opener, None).unwrap_err();
        assert_eq!(error.code, "unknown_notice");
        assert!(!state.paths.data_dir.join("notes.md").exists(), "nothing ran");
    }

    fn seed_offer(state: &AppState, app: &str) -> String {
        state.life.push_output_for_test(buddy_core::Output::Offer { habit: "terminal > editor > browser".into(), app: app.into(), standing: false });
        let (notices, _, _) = state.life.notices();
        notices.iter().find(|notice| notice.kind == NoticeKind::Offer).expect("an offer card").key.clone()
    }

    #[test]
    fn an_offer_yes_records_the_answer_and_runs_open_app() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = seed_offer(&state, &format!("no-such-app-{}", uuid::Uuid::new_v4()));
        let view = notices_action_with(&state, &key, "yes", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::Offer), "the card is answered");
        assert!(
            view.notices.iter().any(|notice| notice.kind == NoticeKind::Result
                && notice.data["skill"] == "open_app"
                && notice.data["ok"] == false
                && notice.data["code"] == "not_an_application"),
            "a failed open_app is visible: {:?}",
            view.notices
        );
        let journal = state.life.recent_journal(20).unwrap();
        assert!(journal.iter().any(|row| row["kind"] == "offer_answered" && row["data"]["answer"] == "yes"), "the answer is journaled: {journal:?}");
    }

    #[test]
    fn an_offer_always_records_the_standing_answer() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = seed_offer(&state, &format!("no-such-app-{}", uuid::Uuid::new_v4()));
        let view = notices_action_with(&state, &key, "always", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::Offer), "the card is answered");
        let journal = state.life.recent_journal(20).unwrap();
        assert!(
            journal.iter().any(|row| row["kind"] == "offer_answered" && row["data"]["answer"] == "always"),
            "always is recorded as its own answer: {journal:?}"
        );
    }

    #[test]
    fn an_offer_not_now_and_never_remove_the_card() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        let key = seed_offer(&state, "browser");
        let view = notices_action_with(&state, &key, "not_now", &opener, None).unwrap();
        assert!(view.notices.is_empty(), "not now removes the card");
        let key = seed_offer(&state, "browser");
        let view = notices_action_with(&state, &key, "never", &opener, None).unwrap();
        assert!(view.notices.is_empty(), "never removes the card");
        let journal = state.life.recent_journal(20).unwrap();
        assert!(journal.iter().any(|row| row["kind"] == "offer_answered" && row["data"]["answer"] == "never"), "{journal:?}");
    }
    #[test]
    fn a_workflow_offer_yes_prepares_a_draft_and_never_installs_or_runs_anything() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        state
            .life
            .update_settings(|settings| {
                settings.senses.accessibility = true;
                settings.senses.context = true;
                settings.senses.desktop = true;
            })
            .unwrap();
        let steps = vec![
            buddy_core::workflow::WorkflowStep::OpenApp { app: "browser".into() },
            buddy_core::workflow::WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Invoices".into(),
                role: "text".into(),
                name: "Reference".into(),
                text: String::new(),
            },
        ];
        let base = crate::life::now();
        for index in 0..5u32 {
            let at = base + 86_400.0 * f64::from(if index >= 3 { 1 } else { 0 }) + f64::from(index) * 400.0;
            state.life.learn_shape_at_for_test(steps.clone(), at);
        }
        let (notices, _unread, _quiet) = state.life.notices();
        let card = notices.iter().find(|notice| notice.kind == NoticeKind::WorkflowOffer).expect("a workflow offer card");
        let key = card.key.clone();
        let opener = TestOpener::new();
        let view = notices_action_with(&state, &key, "yes", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::WorkflowOffer), "the card is gone");
        let drafts = state.life.workflow_drafts();
        assert_eq!(drafts.len(), 1, "a draft waits on the Workflows page");
        assert_eq!(drafts[0].steps, steps);
        assert!(state.life.workflows().is_empty(), "nothing was saved or run");
        assert!(opener.opened().is_empty() && opener.paths().is_empty(), "no app or file was opened");
    }

    #[test]
    fn a_workflow_offer_never_prepares_nothing_and_clears_the_card() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        state
            .life
            .update_settings(|settings| {
                settings.senses.accessibility = true;
                settings.senses.context = true;
                settings.senses.desktop = true;
            })
            .unwrap();
        let steps = vec![
            buddy_core::workflow::WorkflowStep::OpenApp { app: "browser".into() },
            buddy_core::workflow::WorkflowStep::OpenApp { app: "editor".into() },
        ];
        let base = crate::life::now();
        for index in 0..5u32 {
            let at = base + 86_400.0 * f64::from(if index >= 3 { 1 } else { 0 }) + f64::from(index) * 400.0;
            state.life.learn_shape_at_for_test(steps.clone(), at);
        }
        let (notices, _unread, _quiet) = state.life.notices();
        let card = notices.iter().find(|notice| notice.kind == NoticeKind::WorkflowOffer).expect("a workflow offer card");
        let key = card.key.clone();
        let opener = TestOpener::new();
        let view = notices_action_with(&state, &key, "never", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::WorkflowOffer));
        assert!(state.life.workflow_drafts().is_empty(), "never prepares nothing");
    }
    #[test]
    fn dont_offer_here_uses_the_standing_answers_for_offers_and_proposals() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        // An application-order offer: the same persistent "never" answer.
        let key = seed_offer(&state, "browser");
        let view = notices_action_with(&state, &key, "dont_offer_here", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::Offer), "the offer card is removed");
        let journal = state.life.recent_journal(20).unwrap();
        assert!(
            journal.iter().any(|row| row["kind"] == "offer_answered" && row["data"]["answer"] == "never"),
            "the standing never answer is recorded: {journal:?}"
        );
        // A proposal: the skill's policy becomes Deny and the card is gone.
        let key = state.life.notice_propose("make_note", &json!({ "text": "never here" }));
        let view = notices_action_with(&state, &key, "dont_offer_here", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.key != key), "the proposal card is removed");
        assert_eq!(state.life.permissions().policy("make_note"), crate::skills::Policy::Deny);
        let refused = state.life.permissions();
        let error = state.skills.run_approved("make_note", &json!({ "text": "x" }), &refused, &opener).unwrap_err();
        assert_eq!(error.code, "denied", "the standing deny outlives the card and a restart");
        assert!(!state.paths.data_dir.join("notes.md").exists());
    }

    #[test]
    fn dont_offer_here_never_stops_a_watched_routine() {
        let dir = TempDir::new();
        let state = AppState::new(dir.paths(), None).unwrap();
        let opener = TestOpener::new();
        state
            .life
            .update_settings(|settings| {
                settings.senses.accessibility = true;
                settings.senses.context = true;
                settings.senses.desktop = true;
            })
            .unwrap();
        let steps = vec![
            buddy_core::workflow::WorkflowStep::OpenApp { app: "browser".into() },
            buddy_core::workflow::WorkflowStep::OpenApp { app: "editor".into() },
        ];
        let base = crate::life::now();
        for index in 0..5u32 {
            let at = base + 86_400.0 * f64::from(if index >= 3 { 1 } else { 0 }) + f64::from(index) * 400.0;
            state.life.learn_shape_at_for_test(steps.clone(), at);
        }
        let (notices, _unread, _quiet) = state.life.notices();
        let card = notices.iter().find(|notice| notice.kind == NoticeKind::WorkflowOffer).expect("a workflow offer card");
        let key = card.key.clone();
        let view = notices_action_with(&state, &key, "dont_offer_here", &opener, None).unwrap();
        assert!(view.notices.iter().all(|notice| notice.kind != NoticeKind::WorkflowOffer));
        state.life.learn_shape_at_for_test(steps, base + 86_400.0 * 2.0);
        let (notices, _unread, _quiet) = state.life.notices();
        assert!(
            notices.iter().all(|notice| notice.kind != NoticeKind::WorkflowOffer),
            "never persists through the same standing answer, so the routine is not offered again"
        );
    }
}
