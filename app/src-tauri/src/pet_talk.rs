//! Pet to talk (D-064): a one-utterance listening window opened by a double pet on the
//! desktop dog, his right-click menu or the Senses page.
//!
//! The microphone sense stays the master switch and the existing capture, local VAD and local
//! transcription pipeline is reused unchanged (FR-SENSE-5, D-042): nothing here stores audio
//! or a transcript, and the transcript remains only in the Senses view's memory. While the
//! window is open his own vocabulary answers first, without needing his name; an utterance it
//! cannot place goes to the local interpreter (FR-AI-7, D-052) on a local, non-cloud model
//! only — never a paid route, a gateway or the network. A skill it chooses still follows the
//! person's permission and approval rules, and helper choice stays on the Talk page where the
//! exact-command approval preview lives.

use crate::AppState;
use crate::log::warning;
use crate::mind;
use crate::models;
use crate::ports::Opener;
use crate::roles::{self, Choice};
use crate::senses::PET_TALK_WINDOW;
use buddy_core::Activity;
use buddy_core::language::Heard;
use tauri::AppHandle;

/// Why pet-to-talk cannot open now, as a stable code the interface words, or `None` when it
/// can. Pure over the snapshot so the refusal order is tested without hardware.
pub(crate) fn blocker_for(
    settings: &buddy_core::Settings,
    asleep: bool,
    audio_error: Option<&str>,
    microphone_available: bool,
) -> Option<&'static str> {
    if settings.privacy_mode {
        return Some("privacy_on");
    }
    if settings.quiet {
        return Some("pet_talk_quiet");
    }
    if asleep {
        return Some("asleep");
    }
    if !settings.senses.microphone {
        return Some("microphone_sense_off");
    }
    if !microphone_available {
        return Some("microphone_unavailable");
    }
    if let Some(error) = audio_error {
        // A capture or transcription failure stays visible until the microphone switch is
        // reset, as on the Senses page; the refusal carries the same plain reason.
        return Some(match error {
            "local_model_missing" => "local_model_missing",
            "local_runtime_not_running" => "local_runtime_not_running",
            "timeout" => "timeout",
            "transcription_failed" => "transcription_failed",
            _ => "microphone_unavailable",
        });
    }
    None
}

/// The refusal code for the current state; `None` when the window may open.
pub fn blocker(state: &AppState) -> Option<&'static str> {
    let settings = state.life.settings();
    let status = state.life.status();
    let asleep = status.asleep_by_user || status.state.activity == Activity::Sleep;
    let audio_error = state.senses.runtime_view().audio_error;
    blocker_for(&settings, asleep, audio_error.as_deref(), state.senses.audio_available())
}

/// Opens a pet-to-talk window, or cancels one that is already open (another gesture, or the
/// menu item again). Returns whether a window is open afterwards.
pub fn open_or_cancel(state: &AppState, app: &AppHandle) -> Result<bool, &'static str> {
    if state.life.settings().privacy_mode {
        return Err("privacy_on");
    }
    if state.senses.pet_talk_open() {
        state.senses.cancel_pet_talk();
        crate::life::pet_talk_listening(app, 0.0);
        return Ok(false);
    }
    if let Some(code) = blocker(state) {
        return Err(code);
    }
    state.senses.open_pet_talk(PET_TALK_WINDOW);
    crate::life::pet_talk_listening(app, PET_TALK_WINDOW.as_secs_f64());
    Ok(true)
}

/// A desktop gesture or menu item asks for pet-to-talk. A refusal is one plain line in the
/// panel's notices: never a dialog, never a sound, never focus.
pub fn request(state: &AppState, app: &AppHandle) {
    match open_or_cancel(state, app) {
        Ok(_) => {}
        Err(code) => {
            state.life.notice_error(code);
        }
    }
}

/// Whether the utterance's window is still the current one and the conditions still allow
/// it: cancelling, privacy, quiet, sleep or the microphone switch ending the window bumps the
/// generation or fails the check, so an interpreter call in flight cannot act later.
fn still_listening(state: &AppState, generation: u64) -> bool {
    let settings = state.life.settings();
    if settings.privacy_mode || settings.quiet || !settings.senses.microphone {
        return false;
    }
    let status = state.life.status();
    if status.asleep_by_user || status.state.activity == Activity::Sleep {
        return false;
    }
    state.senses.pet_talk_generation() == generation
}

/// A skill that was denied or failed on this surface says so in one plain notice, like the
/// Talk page's result; a waiting proposal already left its own card and a success is visible.
fn report_task(state: &AppState, outcome: &crate::talk::TaskOutcome) {
    use crate::talk::TaskOutcome;
    match outcome {
        TaskOutcome::Ran { result } if !result.ok => {
            let code = if result.code.is_empty() { "internal" } else { result.code.as_str() };
            state.life.notice_error(code);
        }
        TaskOutcome::Denied => {
            state.life.notice_error("denied");
        }
        TaskOutcome::Ran { .. } | TaskOutcome::Waiting { .. } | TaskOutcome::HelperWaiting { .. } => {}
    }
}

/// Handles the one utterance of a pet-to-talk window: his own vocabulary first (cues, praise,
/// remember, teach, tasks), then the local interpreter on a local, non-cloud model only.
/// Actions still follow the person's permission rules; nothing new is stored.
pub async fn handle_utterance(state: &AppState, text: &str, opener: &dyn Opener, generation: u64) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let settings = state.life.settings();
    let status = state.life.status();
    let asleep = status.asleep_by_user || status.state.activity == Activity::Sleep;
    if let Some(code) = blocker_for(&settings, asleep, None, true) {
        state.life.notice_error(code);
        return;
    }
    if state.senses.pet_talk_generation() != generation {
        return;
    }
    let heard = mind::understand_text(state, text);
    if !matches!(heard, Heard::Unknown | Heard::Chat) {
        if !still_listening(state, generation) {
            return;
        }
        state.senses.set_pet_talk_reply(None);
        let _ = mind::outcome_for(state, heard.clone());
        if let Some(task) = crate::talk::run_task(state, &heard, opener) {
            report_task(state, &task);
        }
        return;
    }
    state.senses.set_pet_talk_reply(None);
    models::refresh_local(state).await;
    if !still_listening(state, generation) {
        return;
    }
    if !models::local_running(state) {
        state.life.notice_error("local_runtime_not_running");
        return;
    }
    let available: Vec<String> = models::cached_local_models(state).into_iter().filter(|model| !model.remote).map(|model| model.name).collect();
    let configured = settings.language_model;
    let model = if !configured.trim().is_empty() && available.iter().any(|name| name == &configured) {
        configured
    } else if let Some(first) = available.first() {
        first.clone()
    } else {
        state.life.notice_error("local_model_missing");
        return;
    };
    // No helpers on this surface: their exact-argv approval preview lives on the Talk page.
    let prompt = roles::interpret_prompt(&format!("person: {text}"), &[]);
    match models::ask_local(state, &model, prompt).await {
        Ok(raw) => {
            if !still_listening(state, generation) {
                return;
            }
            match roles::parse_choice(&raw, &[]) {
                Choice::Cue { trick } => {
                    let _ = mind::outcome_for(state, Heard::Cue(trick));
                }
                Choice::Skill { skill, arguments } => {
                    let outcome = crate::talk::run_skill_task(state, &skill, &arguments, opener);
                    let _ = mind::outcome_for(state, Heard::Task { request: text.to_string(), skill: Some(skill), argument: None });
                    report_task(state, &outcome);
                }
                Choice::Helper { .. } => {}
                Choice::Reply(reply) => state.senses.set_pet_talk_reply(Some(reply)),
            }
        }
        Err(code) => {
            if still_listening(state, generation) {
                warning!("pet-to-talk interpreter failed: {code}");
                state.life.notice_error(code);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::{SystemClock, TestOpener};
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;
    use std::sync::Arc;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-pet-talk-{}", uuid::Uuid::new_v4()));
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

    fn app_state(dir: &TempDir, local_url: &str) -> Arc<AppState> {
        let state = Arc::new(AppState::with_ai(dir.paths(), None, Ai::with_local_url(local_url), Arc::new(SystemClock::new())).unwrap());
        // The microphone sense is the master switch; these tests exercise the window itself.
        state.life.update_settings(|settings| settings.senses.microphone = true).unwrap();
        state
    }

    /// Opens a pet-to-talk window and consumes it, returning the window's generation as the
    /// voice loop would hand it to the handler.
    fn begin(state: &AppState) -> u64 {
        let before = state.senses.audio_reset_generation();
        state.senses.open_pet_talk(PET_TALK_WINDOW);
        assert_eq!(state.senses.audio_reset_generation(), before + 1, "opening resets the capture VAD");
        state.senses.take_pet_talk(u64::MAX).expect("the window is open")
    }

    fn answer_with(text: &str) -> Reply {
        let first = serde_json::json!({"message": {"role": "assistant", "content": text}, "done": false}).to_string();
        let last = serde_json::json!({
            "message": {"role": "assistant", "content": ""},
            "done": true, "done_reason": "stop", "prompt_eval_count": 5, "eval_count": 2
        })
        .to_string();
        Reply::stream("application/x-ndjson", &[&format!("{first}\n{last}\n")])
    }

    fn empty_listing() -> Reply {
        Reply::json(200, r#"{"version":"0.5.0","models":[]}"#)
    }

    /// The two replies `refresh_local` asks for concurrently (version and model list).
    fn runtime_listing() -> Reply {
        Reply::json(200, r#"{"version":"0.5.0","models":[{"name":"gemma4:e4b"}]}"#)
    }

    fn chat_bodies(stub: &Stub) -> Vec<String> {
        stub.requests().into_iter().filter(|request| request.path.ends_with("/api/chat")).map(|request| request.body_text()).collect()
    }

    #[test]
    fn the_refusal_order_puts_privacy_quiet_sleep_and_the_microphone_switch_first() {
        let mut settings = buddy_core::Settings::default();
        settings.senses.microphone = true;
        assert_eq!(blocker_for(&settings, false, None, true), None, "microphone on and available: it may open");

        settings.privacy_mode = true;
        assert_eq!(blocker_for(&settings, true, Some("x"), false), Some("privacy_on"), "privacy wins over everything");
        settings.privacy_mode = false;
        settings.quiet = true;
        assert_eq!(blocker_for(&settings, true, Some("x"), false), Some("pet_talk_quiet"));
        settings.quiet = false;
        assert_eq!(blocker_for(&settings, true, Some("x"), false), Some("asleep"));
        settings.senses.microphone = false;
        assert_eq!(blocker_for(&settings, false, Some("x"), false), Some("microphone_sense_off"));
        settings.senses.microphone = true;
        assert_eq!(blocker_for(&settings, false, Some("x"), false), Some("microphone_unavailable"));
        assert_eq!(blocker_for(&settings, false, None, false), Some("microphone_unavailable"));
        assert_eq!(blocker_for(&settings, false, Some("local_model_missing"), true), Some("local_model_missing"));
        assert_eq!(blocker_for(&settings, false, Some("local_runtime_not_running"), true), Some("local_runtime_not_running"));
        assert_eq!(blocker_for(&settings, false, None, true), None);
    }

    #[test]
    fn a_gesture_clears_old_speech_and_only_later_utterances_consume_the_window() {
        let dir = TempDir::new();
        let state = app_state(&dir, "http://127.0.0.1:9");
        state.senses.push_utterance_for_test(vec![1, 2, 3]);
        let (old_seq, _) = state.senses.take_utterance().unwrap();
        state.senses.push_utterance_for_test(vec![4, 5, 6]); // still queued before the gesture

        state.senses.open_pet_talk(PET_TALK_WINDOW);
        assert!(state.senses.pet_talk_open(), "the window is open");
        assert!(state.senses.take_utterance().is_none(), "speech queued before the gesture was dropped");

        // An in-flight transcript from before the gesture must not consume the window.
        assert!(state.senses.take_pet_talk(old_seq).is_none());
        assert!(state.senses.pet_talk_open(), "the window stays open for the new utterance");

        state.senses.push_utterance_for_test(vec![7, 8, 9]);
        let (new_seq, _) = state.senses.take_utterance().unwrap();
        assert!(new_seq > old_seq);
        assert!(state.senses.take_pet_talk(new_seq).is_some(), "the new utterance is the pet-to-talk one");
        assert!(!state.senses.pet_talk_open(), "one utterance consumes the window");
        assert!(state.senses.take_pet_talk(new_seq + 1).is_none());

        state.senses.open_pet_talk(std::time::Duration::ZERO);
        assert!(!state.senses.pet_talk_open(), "an expired window reads closed");
    }

    #[tokio::test]
    async fn his_vocabulary_answers_first_without_his_name_and_without_a_model() {
        let stub = Stub::start(Vec::new()).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        let opener = TestOpener::new();

        handle_utterance(&state, "remember that I work late", &opener, begin(&state)).await;
        let memories = state.life.memories().unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0]["text"], "I work late", "a cue works without his name on the pet-to-talk window");
        assert!(stub.requests().is_empty(), "his own vocabulary never calls a model");
    }

    #[tokio::test]
    async fn an_unknown_utterance_goes_to_the_local_interpreter_and_its_skill_follows_policy() {
        let gateway = Stub::start(Vec::new()).await;
        let reply = r#"{"action":"skill","skill":"make_note","arguments":{"text":"buy milk"}}"#;
        let local = Stub::start(vec![runtime_listing(), runtime_listing(), answer_with(reply)]).await;
        let dir = TempDir::new();
        let paths = dir.paths();
        std::fs::write(paths.settings_file(), format!(r#"{{ "model_gateway": {{ "base_url": "{}", "contract": "v1" }} }}"#, gateway.base)).unwrap();
        let state = Arc::new(AppState::with_ai(paths, None, Ai::with_local_url(&local.base), Arc::new(SystemClock::new())).unwrap());
        state.life.update_settings(|settings| settings.senses.microphone = true).unwrap();
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        let opener = TestOpener::new();

        handle_utterance(&state, "note down that I should buy milk", &opener, begin(&state)).await;

        let bodies = chat_bodies(&local);
        assert_eq!(bodies.len(), 1, "one local interpreter call");
        assert!(bodies[0].contains("person: note down that I should buy milk"));
        assert!(gateway.requests().is_empty(), "no gateway request: {:?}", gateway.requests());
        // make_note is a change skill whose default policy is Ask: a proposal card waits.
        let (notices, _unread, _quiet) = state.life.notices();
        assert!(
            notices.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Proposal && notice.data["skill"] == "make_note"),
            "a proposal card waits for the person's yes: {notices:?}"
        );
    }

    #[tokio::test]
    async fn a_conversational_reply_is_the_panels_answer_not_his_voice() {
        let reply = "You have fifteen unread messages, but nothing urgent.";
        let local = Stub::start(vec![runtime_listing(), runtime_listing(), answer_with(reply)]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &local.base);
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        let opener = TestOpener::new();

        handle_utterance(&state, "anything important today?", &opener, begin(&state)).await;
        assert_eq!(state.senses.pet_talk_reply().as_deref(), Some(reply));
        assert_eq!(chat_bodies(&local).len(), 1);
    }

    #[tokio::test]
    async fn no_local_model_means_one_plain_notice_and_no_cloud_model() {
        let local = Stub::start(vec![empty_listing(), empty_listing()]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &local.base);
        let opener = TestOpener::new();

        handle_utterance(&state, "what is the weather like?", &opener, begin(&state)).await;
        let (notices, _unread, _quiet) = state.life.notices();
        assert!(
            notices.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Error && notice.data["code"] == "local_model_missing"),
            "a plain line says the model is missing: {notices:?}"
        );
        assert!(chat_bodies(&local).is_empty(), "no model was called");

        // A cloud model the local runtime lists is never used for pet-to-talk either.
        let cloud = Stub::start(vec![
            Reply::json(200, r#"{"version":"0.5.0","models":[{"name":"gpt-oss:120b-cloud"}]}"#),
            Reply::json(200, r#"{"version":"0.5.0","models":[{"name":"gpt-oss:120b-cloud"}]}"#),
        ])
        .await;
        let dir = TempDir::new();
        let state = app_state(&dir, &cloud.base);
        handle_utterance(&state, "anything important?", &opener, begin(&state)).await;
        assert!(chat_bodies(&cloud).is_empty(), "a cloud model listed by the runtime is not on the local route");
        let (notices, _unread, _quiet) = state.life.notices();
        assert!(notices.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Error && notice.data["code"] == "local_model_missing"));
    }

    #[test]
    fn an_open_window_is_cancelled_when_privacy_quiet_or_the_microphone_switch_changes() {
        let dir = TempDir::new();
        let state = app_state(&dir, "http://127.0.0.1:9");
        state.life.update_settings(|settings| settings.senses.microphone = true).unwrap();
        state.senses.open_pet_talk(PET_TALK_WINDOW);
        state.senses.set_pet_talk_reply(Some("An answer".into()));
        assert!(state.senses.pet_talk_open());

        state.life.update_settings(|settings| settings.privacy_mode = true).unwrap();
        state.senses.sync();
        assert!(!state.senses.pet_talk_open(), "privacy cancels the window");
        assert_eq!(state.senses.pet_talk_reply(), None, "privacy clears the answer from memory");

        state.life.update_settings(|settings| settings.privacy_mode = false).unwrap();
        state.senses.open_pet_talk(PET_TALK_WINDOW);
        state.life.update_settings(|settings| settings.quiet = true).unwrap();
        state.senses.sync();
        assert!(!state.senses.pet_talk_open(), "quiet cancels the window");

        state
            .life
            .update_settings(|settings| {
                settings.quiet = false;
                settings.senses.microphone = false;
            })
            .unwrap();
        state.senses.open_pet_talk(PET_TALK_WINDOW);
        state.senses.sync();
        assert!(!state.senses.pet_talk_open(), "turning the microphone sense off cancels the window");
    }
    #[tokio::test]
    async fn a_cancelled_window_discards_the_utterance_before_it_can_act() {
        let stub = Stub::start(Vec::new()).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        let opener = TestOpener::new();
        let generation = begin(&state);
        // Another pet, a privacy switch or a quiet toggle cancels the window mid-way.
        state.senses.cancel_pet_talk();

        handle_utterance(&state, "remember that I work late", &opener, generation).await;
        assert!(state.life.memories().unwrap().is_empty(), "a cancelled window never acts");
        assert!(stub.requests().is_empty(), "and never calls a model");
    }

    #[tokio::test]
    async fn an_utterance_from_an_older_window_is_discarded_after_a_new_window_opens() {
        let stub = Stub::start(Vec::new()).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        let opener = TestOpener::new();
        let old_generation = begin(&state);
        let _new_generation = begin(&state);

        handle_utterance(&state, "remember that I work late", &opener, old_generation).await;
        assert!(state.life.memories().unwrap().is_empty(), "the older window's utterance cannot act");
    }

    #[test]
    fn a_denied_or_failed_skill_says_so_in_one_plain_notice() {
        let dir = TempDir::new();
        let state = app_state(&dir, "http://127.0.0.1:9");
        report_task(&state, &crate::talk::TaskOutcome::Denied);
        report_task(
            &state,
            &crate::talk::TaskOutcome::Ran {
                result: crate::skills::SkillResult {
                    skill: "move_file".into(),
                    ok: false,
                    code: "move_failed".into(),
                    data: serde_json::Value::Null,
                    detail: String::new(),
                    can_undo: false,
                },
            },
        );
        let (notices, _unread, _quiet) = state.life.notices();
        let codes: Vec<_> = notices
            .iter()
            .filter(|notice| notice.kind == buddy_core::notices::NoticeKind::Error)
            .map(|notice| notice.data["code"].to_string())
            .collect();
        assert!(codes.iter().any(|code| code.contains("denied")), "{codes:?}");
        assert!(codes.iter().any(|code| code.contains("move_failed")), "{codes:?}");
    }
}
