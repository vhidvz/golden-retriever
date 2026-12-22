//! The nightly reflection (D-063, FR-CHAR-2): a quiet local-model pass over the day's
//! structured record that writes a few short notes about the person.
//!
//! It reads only what the core and the shell already keep: event kinds in the journal, offer
//! answers, workflow replays and the application-order routines he noticed. It never reads a
//! conversation, a memory's words, a screen, a camera frame or a microphone sample, and it
//! only ever calls the local route — never a paid route, never a gateway, never the network.
//! The notes live in one store document beside his other state and are editable, forgettable
//! and expire when not reinforced for a month.

use crate::AppState;
use crate::chat::{self, ChatTurn};
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::models;
use buddy_ai::{FailureCode, ModelEvent, Route};
use buddy_core::reflection::{Note, NoteProposal, Reflection};
use gateway_models::ChatMessage;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::State;

/// The window the reflection reviews: the last day.
const DAY_SECS: f64 = 86_400.0;
/// The local night window for the automatic run, in local hours.
const NIGHT_START_HOUR: f64 = 22.0;
const NIGHT_END_HOUR: f64 = 6.0;
/// At most one automatic reflection in this long, across restarts.
const AUTO_GAP_SECS: f64 = 20.0 * 3_600.0;
/// Within one run of the app, a failed automatic attempt waits this long before retrying.
const AUTO_RETRY_SECS: f64 = 30.0 * 60.0;
/// The facts and existing notes in the prompt are bounded; the local model gets a short prompt.
const FACTS_MAX_CHARS: usize = 4_000;
const EXISTING_MAX_NOTES: usize = 15;
const EXISTING_NOTE_CHARS: usize = 200;

/// One reflection at a time, and no edit or forget while one runs; the page disables its
/// actions too, but the host is the authority.
#[derive(Default)]
pub struct ReflectionHost {
    running: AtomicBool,
    /// Serialises the start of a run against an edit or forget, so a run can never start
    /// midway through an edit (or the other way round).
    gate: Mutex<()>,
}

impl ReflectionHost {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn try_begin(&self) -> bool {
        let _gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        if self.running.load(Ordering::SeqCst) {
            return false;
        }
        self.running.store(true, Ordering::SeqCst);
        true
    }

    fn end(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Runs an edit or forget only when no reflection is running. `None` means a run holds
    /// the document and the change must wait.
    fn with_idle<R>(&self, change: impl FnOnce() -> R) -> Option<R> {
        let _gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        if self.running.load(Ordering::SeqCst) {
            return None;
        }
        Some(change())
    }
}

/// What the About page reads about the reflection.
#[derive(Clone, Debug, Serialize)]
pub struct ReflectionView {
    pub enabled: bool,
    /// The local model that will run it (chosen, or the configured default when available).
    pub model: Option<String>,
    /// The local, non-cloud models the runtime lists right now.
    pub models: Vec<String>,
    pub notes: Vec<Note>,
    pub last_run_at: Option<f64>,
    pub last_run_added: Option<u32>,
    pub running: bool,
    /// Why it cannot run now: `local_runtime_not_running` or `local_model_missing`.
    pub blocker: Option<&'static str>,
}

fn local_models(state: &AppState) -> Vec<String> {
    models::cached_local_models(state).into_iter().filter(|model| !model.remote).map(|model| model.name).collect()
}

fn effective_model(state: &AppState, doc: &Reflection, available: &[String]) -> Option<String> {
    if let Some(chosen) = &doc.model {
        return Some(chosen.clone());
    }
    let default = state.life.settings().language_model;
    if !default.trim().is_empty() && available.iter().any(|name| name == &default) {
        return Some(default);
    }
    available.first().cloned()
}

fn view_of(state: &AppState, doc: &Reflection, available: Vec<String>, now: f64) -> ReflectionView {
    let model = effective_model(state, doc, &available);
    let blocker = if !models::local_running(state) {
        Some("local_runtime_not_running")
    } else if available.is_empty() || model.as_deref().is_none_or(|name| !available.iter().any(|known| known == name)) {
        Some("local_model_missing")
    } else {
        None
    };
    ReflectionView {
        enabled: doc.enabled,
        model,
        models: available,
        notes: doc.clone().visible(now),
        last_run_at: doc.last_run_at,
        last_run_added: doc.last_run_added,
        running: state.reflection.is_running(),
        blocker,
    }
}

fn view_for(state: &AppState) -> Result<ReflectionView, CmdError> {
    let now = state.now_unix() as f64;
    let doc = state.life.reflection_with_expiry(now).map_err(|error| {
        warning!("could not read the reflection: {error:#}");
        CmdError::new("internal")
    })?;
    Ok(view_of(state, &doc, local_models(state), now))
}

/// The structured record of the last day, as plain lines for the local model. Counts and
/// app-order facts only: no conversation, no memory text, no captured content.
pub fn day_facts(state: &AppState, now: f64) -> String {
    let since = now - DAY_SECS;
    let mut lines: Vec<String> = Vec::new();
    let rows = state.life.recent_journal(1_000).unwrap_or_default();
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut offers: BTreeMap<String, BTreeMap<String, u32>> = BTreeMap::new();
    for row in &rows {
        let ts = row.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
        if ts < since {
            continue;
        }
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("unknown");
        *counts.entry(kind.to_string()).or_insert(0) += 1;
        if kind == "offer_answered" {
            let habit = row.get("data").and_then(|data| data.get("habit")).and_then(Value::as_str).unwrap_or("unknown");
            let answer = row.get("data").and_then(|data| data.get("answer")).and_then(Value::as_str).unwrap_or("unknown");
            *offers.entry(habit.to_string()).or_default().entry(answer.to_string()).or_insert(0) += 1;
        }
    }
    if !counts.is_empty() {
        lines.push("Events in the last 24 hours (counts only):".into());
        for (kind, count) in &counts {
            lines.push(format!("- {kind}: {count}"));
        }
    }
    if !offers.is_empty() {
        lines.push("Answers to his offers in the last 24 hours:".into());
        for (habit, answers) in &offers {
            let parts: Vec<String> = answers.iter().map(|(answer, count)| format!("{answer} {count}")).collect();
            lines.push(format!("- {habit}: {}", parts.join(", ")));
        }
    }
    let mut workflow_lines = Vec::new();
    for workflow in state.life.workflows() {
        let recent: Vec<_> = workflow.history.iter().filter(|run| run.ts >= since).collect();
        if recent.is_empty() {
            continue;
        }
        let ok = recent.iter().filter(|run| run.ok).count();
        let failed = recent.len() - ok;
        // The routine's applications, never its name: names are the person's own words.
        let label = if workflow.apps.is_empty() { format!("routine {}", workflow.id) } else { workflow.apps.join(" > ") };
        workflow_lines.push(format!("- {label}: {ok} worked, {failed} failed"));
    }
    if !workflow_lines.is_empty() {
        lines.push("Routines replayed in the last 24 hours:".into());
        lines.extend(workflow_lines);
    }
    let habits = state.life.learned_habits();
    if !habits.is_empty() {
        lines.push("Application-order routines he has noticed:".into());
        for habit in habits.iter().take(20) {
            lines.push(format!(
                "- {}: seen {} times on {} days; yes {}, not now {}, always {}, never {}",
                habit.apps.join(" > "),
                habit.times,
                habit.days,
                habit.accepted,
                habit.declined,
                habit.standing_yes,
                habit.never
            ));
        }
    }
    lines.join("\n")
}

fn language_name(code: &str) -> &'static str {
    if code == "fa" { "Persian (فارسی)" } else { "English" }
}

/// Builds the local model's prompt from the bounded day facts and existing notes.
pub fn reflection_prompt(facts: &str, existing: &[String], language: &str) -> String {
    let language = language_name(language);
    let facts: String = facts.trim().chars().take(FACTS_MAX_CHARS).collect();
    let mut existing_text = String::new();
    for note in existing.iter().take(EXISTING_MAX_NOTES) {
        existing_text.push_str("- ");
        existing_text.extend(note.chars().take(EXISTING_NOTE_CHARS));
        existing_text.push('\n');
    }
    format!(
        "You are the quiet evening reflection of a desktop companion dog. Write what you have learned about the person from the structured record of their day below. You never see conversations, screen text, files or microphone audio, only these facts.\n\nWrite at most 4 short notes about the person that would help a kind, helpful assistant know them better (their rhythm, their routines, what help they accept or decline). Rules:\n- Each note is one plain, warm, factual sentence in {language}, at most 20 words; no diagnosis, no advice, no scolding, no guess beyond the facts.\n- Each note has \"evidence\": one short sentence in {language} citing the facts it came from.\n- Each note has \"confidence\": \"high\", \"medium\" or \"low\".\n- Do not repeat an existing note unless these facts reinforce it; to reinforce one, repeat its text exactly.\n- If a new note contradicts or replaces an existing note, put the old note's exact text in \"replaces\".\n- If the facts are too thin, return no notes.\n\nAnswer with ONLY one JSON object of this shape:\n{{\"notes\":[{{\"text\":\"...\",\"evidence\":\"...\",\"confidence\":\"low\",\"replaces\":\"optional exact old note text\"}}]}}\n\nFacts:\n{facts}\n\nExisting notes:\n{existing_text}\n"
    )
}

fn strip_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else { return text };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let rest = rest.trim_start_matches(['\r', '\n']);
    rest.strip_suffix("```").unwrap_or(rest)
}

/// Parses the local model's answer. A missing or malformed answer yields no notes; an entry
/// with no text or no evidence is dropped rather than guessed.
pub fn parse_notes(text: &str) -> Vec<NoteProposal> {
    let candidate = strip_fence(text.trim());
    let json_part = match candidate.find('{').zip(candidate.rfind('}')) {
        Some((start, end)) if end >= start => &candidate[start..=end],
        _ => candidate,
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(json_part) else { return Vec::new() };
    let Some(items) = map.get("notes").and_then(Value::as_array) else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter().take(20) {
        let Some(object) = item.as_object() else { continue };
        let text = object.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let evidence = object.get("evidence").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if text.is_empty() || evidence.is_empty() {
            continue;
        }
        let confidence = object.get("confidence").and_then(Value::as_str).unwrap_or("low").to_string();
        let replaces = object.get("replaces").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
        out.push(NoteProposal { text, evidence, confidence, replaces });
    }
    out
}

fn failure_code(code: FailureCode) -> &'static str {
    match code {
        FailureCode::LocalRuntimeNotRunning => "local_runtime_not_running",
        FailureCode::LocalModelMissing => "local_model_missing",
        FailureCode::GatewayNotConfigured => "gateway_not_configured",
        FailureCode::GatewayUnreachable => "gateway_unreachable",
        FailureCode::NotSignedIn => "not_signed_in",
        FailureCode::Unauthorized => "unauthorized",
        FailureCode::SignInUnreachable => "sign_in_unreachable",
        FailureCode::IdentityNotConfigured => "identity_not_configured",
        FailureCode::IdentityInvalid => "identity_invalid",
        FailureCode::TimePassRequired => "time_pass_required",
        FailureCode::AllowanceExhausted => "allowance_exhausted",
        FailureCode::CreditsRequired => "credits_required",
        FailureCode::Refused => "refused",
        FailureCode::RateLimited => "rate_limited",
        FailureCode::Unavailable => "unavailable",
        FailureCode::ModelGone => "model_gone",
        FailureCode::Timeout => "timeout",
        FailureCode::Interrupted => "interrupted",
        FailureCode::Cancelled => "cancelled",
        FailureCode::Internal => "internal",
    }
}

/// One silent local model call, no tools, fixed to the local route. The model never gets a
/// gateway, an account or the network here.
async fn ask_local(state: &AppState, model: &str, prompt: String) -> Result<String, &'static str> {
    let messages = vec![ChatMessage { role: "user".into(), content: prompt, tool_calls: Vec::new(), tool_call_id: None, images: Vec::new() }];
    let request_id = uuid::Uuid::new_v4().to_string();
    let turn = ChatTurn { request_id: request_id.clone(), route: Route::Local, model: model.to_owned(), messages, tools: false };
    let cancel = state.ai.begin_request(&request_id);
    let answer = Mutex::new(String::new());
    let failed = Mutex::new(None::<FailureCode>);
    let send = |event: ModelEvent| match event {
        ModelEvent::Delta { text } => answer.lock().unwrap_or_else(|p| p.into_inner()).push_str(&text),
        ModelEvent::Failed { code, .. } => *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(code),
        _ => {}
    };
    chat::run_turn(state, turn, &send, cancel).await;
    state.ai.end_request(&request_id);
    if let Some(code) = failed.lock().unwrap_or_else(|p| p.into_inner()).take() {
        return Err(failure_code(code));
    }
    Ok(answer.into_inner().unwrap_or_else(|p| p.into_inner()))
}

/// Runs one reflection now and returns the updated document. The caller holds the running
/// flag. Only the local route is called; a failure leaves the notes and last-run time as
/// they were.
async fn run_reflection(state: &AppState) -> Result<Reflection, CmdError> {
    let now = state.now_unix() as f64;
    let mut doc = state.life.reflection_with_expiry(now).map_err(|error| {
        warning!("could not read the reflection: {error:#}");
        CmdError::new("internal")
    })?;
    let view = view_of(state, &doc, local_models(state), now);
    if let Some(blocker) = view.blocker {
        return Err(CmdError::new(blocker));
    }
    let model = view.model.ok_or(CmdError::new("local_model_missing"))?;
    let facts = day_facts(state, now);
    let language = state.life.language().unwrap_or_else(|| "en".into());
    let existing: Vec<String> = doc.visible(now).into_iter().map(|note| note.text).collect();
    let prompt = reflection_prompt(&facts, &existing, &language);
    let text = ask_local(state, &model, prompt).await.map_err(CmdError::new)?;
    let proposals = parse_notes(&text);
    let saved = state
        .life
        .update_reflection(|reflection| {
            let added = reflection.apply(proposals, now);
            reflection.last_run_at = Some(now);
            reflection.last_run_added = Some(added);
        })
        .map_err(|error| {
            warning!("could not save the reflection: {error:#}");
            CmdError::new("internal")
        })?;
    state.life.journal("reflection_ran", &json!({ "added": saved.last_run_added.unwrap_or(0), "total": saved.notes.len() }));
    Ok(saved)
}

/// The command body, without the runtime refresh, so tests can seed the model cache.
pub(crate) async fn reflection_run_in(state: &AppState) -> Result<ReflectionView, CmdError> {
    if !state.reflection.try_begin() {
        return Err(CmdError::new("busy"));
    }
    let outcome = run_reflection(state).await;
    state.reflection.end();
    outcome?;
    view_for(state)
}

/// The pure scheduling rule for the automatic nightly run, so it can be tested without a loop.
pub fn should_run_auto(enabled: bool, privacy: bool, last_run_at: Option<f64>, hour: f64, model_ready: bool, now: f64) -> bool {
    if !enabled || privacy || !model_ready {
        return false;
    }
    let hour = hour.rem_euclid(24.0);
    let night = !(NIGHT_END_HOUR..NIGHT_START_HOUR).contains(&hour);
    if !night {
        return false;
    }
    last_run_at.is_none_or(|last| now - last >= AUTO_GAP_SECS)
}

/// The automatic nightly reflection loop: enabled, at night, not in privacy mode, at most
/// once a night, and only when a local model is ready. A failure is logged and retried after
/// a bounded wait; it never blocks his life or the panel.
pub async fn reflection_loop(state: Arc<AppState>) {
    let mut last_attempt: Option<f64> = None;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let now = state.now_unix() as f64;
        let hour = crate::life::local_hour();
        let privacy = state.life.settings().privacy_mode;
        let Ok(doc) = state.life.reflection_with_expiry(now) else { continue };
        if !doc.enabled || privacy {
            continue;
        }
        let night = !(NIGHT_END_HOUR..NIGHT_START_HOUR).contains(&hour.rem_euclid(24.0));
        if !night || doc.last_run_at.is_some_and(|last| now - last < AUTO_GAP_SECS) {
            continue;
        }
        if last_attempt.is_some_and(|at| now - at < AUTO_RETRY_SECS) {
            continue;
        }
        models::refresh_local(&state).await;
        let view = view_of(&state, &doc, local_models(&state), now);
        if !should_run_auto(doc.enabled, privacy, doc.last_run_at, hour, view.blocker.is_none(), now) {
            continue;
        }
        last_attempt = Some(now);
        if !state.reflection.try_begin() {
            continue;
        }
        let outcome = run_reflection(&state).await;
        state.reflection.end();
        match outcome {
            Ok(saved) => info!("nightly reflection added {} notes", saved.last_run_added.unwrap_or(0)),
            Err(error) => warning!("nightly reflection skipped: {}", error.code),
        }
    }
}

fn internal(error: impl std::fmt::Display) -> CmdError {
    warning!("reflection failed: {error}");
    CmdError::new("internal")
}

/// What the reflection document holds now, after expiring stale notes.
fn reflection_state_in(state: &AppState) -> Result<ReflectionView, CmdError> {
    view_for(state)
}

fn reflection_set_enabled_in(state: &AppState, on: bool) -> Result<ReflectionView, CmdError> {
    let now = state.now_unix() as f64;
    let doc = state.life.update_reflection(|reflection| reflection.set_enabled(on)).map_err(internal)?;
    Ok(view_of(state, &doc, local_models(state), now))
}

fn reflection_set_model_in(state: &AppState, model: &str) -> Result<ReflectionView, CmdError> {
    let model = model.trim();
    let available = local_models(state);
    // Only a local, non-cloud model the runtime lists now can be chosen.
    if model.is_empty() || !available.iter().any(|name| name == model) {
        return Err(CmdError::new("unknown_model"));
    }
    let now = state.now_unix() as f64;
    let doc = state.life.update_reflection(|reflection| reflection.set_model(Some(model.to_string()))).map_err(internal)?;
    Ok(view_of(state, &doc, available, now))
}

fn reflection_forget_note_in(state: &AppState, id: u64) -> Result<ReflectionView, CmdError> {
    let now = state.now_unix() as f64;
    let doc = state
        .reflection
        .with_idle(|| {
            state.life.update_reflection(|reflection| {
                reflection.forget(id);
            })
        })
        .ok_or(CmdError::new("busy"))?
        .map_err(internal)?;
    Ok(view_of(state, &doc, local_models(state), now))
}

fn reflection_edit_note_in(state: &AppState, id: u64, text: &str) -> Result<ReflectionView, CmdError> {
    if text.trim().is_empty() {
        return Err(CmdError::new("invalid_request"));
    }
    let now = state.now_unix() as f64;
    let mut found = false;
    let doc = state
        .reflection
        .with_idle(|| {
            state.life.update_reflection(|reflection| {
                found = reflection.edit(id, text, now);
            })
        })
        .ok_or(CmdError::new("busy"))?
        .map_err(internal)?;
    if !found {
        return Err(CmdError::new("unknown_note"));
    }
    Ok(view_of(state, &doc, local_models(state), now))
}

#[tauri::command]
pub async fn reflection_state(state: State<'_, Arc<AppState>>) -> Result<ReflectionView, CmdError> {
    models::refresh_local(&state).await;
    reflection_state_in(&state)
}

#[tauri::command]
pub async fn reflection_set_enabled(state: State<'_, Arc<AppState>>, on: bool) -> Result<ReflectionView, CmdError> {
    reflection_set_enabled_in(&state, on)
}

#[tauri::command]
pub async fn reflection_set_model(state: State<'_, Arc<AppState>>, model: String) -> Result<ReflectionView, CmdError> {
    models::refresh_local(&state).await;
    reflection_set_model_in(&state, &model)
}

#[tauri::command]
pub async fn reflection_run(state: State<'_, Arc<AppState>>) -> Result<ReflectionView, CmdError> {
    models::refresh_local(&state).await;
    reflection_run_in(&state).await
}

#[tauri::command]
pub async fn reflection_forget_note(state: State<'_, Arc<AppState>>, id: u64) -> Result<ReflectionView, CmdError> {
    reflection_forget_note_in(&state, id)
}

#[tauri::command]
pub async fn reflection_edit_note(state: State<'_, Arc<AppState>>, id: u64, text: String) -> Result<ReflectionView, CmdError> {
    reflection_edit_note_in(&state, id, &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::SystemClock;
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-reflection-{}", uuid::Uuid::new_v4()));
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
        Arc::new(AppState::with_ai(dir.paths(), None, Ai::with_local_url(local_url), Arc::new(SystemClock::new())).unwrap())
    }

    fn answer_with(text: &str) -> Reply {
        let first = serde_json::json!({"message": {"role": "assistant", "content": text}, "done": false}).to_string();
        let last = serde_json::json!({
            "message": {"role": "assistant", "content": ""},
            "done": true, "done_reason": "stop", "prompt_eval_count": 5, "eval_count": 2
        })
        .to_string();
        let body = format!("{first}\n{last}\n");
        Reply::stream("application/x-ndjson", &[&body])
    }

    fn notes_json(notes: &[(&str, &str, &str)]) -> String {
        let entries: Vec<Value> =
            notes.iter().map(|(text, evidence, confidence)| json!({ "text": text, "evidence": evidence, "confidence": confidence })).collect();
        json!({ "notes": entries }).to_string()
    }

    fn chat_bodies(stub: &Stub) -> Vec<String> {
        stub.requests().into_iter().filter(|request| request.path.ends_with("/api/chat")).map(|request| request.body_text()).collect()
    }

    #[tokio::test]
    async fn a_reflection_calls_the_local_model_and_stores_notes() {
        let reply = notes_json(&[
            ("You usually open the calendar first.", "You opened it at 9:00 on three days.", "high"),
            ("You declined the report offer.", "Declined twice this week.", "medium"),
        ]);
        let stub = Stub::start(vec![answer_with(&reply)]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        state.life.journal("petted", &json!({}));
        state.life.remember("no-such-memory-sentinel").unwrap();

        let view = reflection_run_in(&state).await.unwrap();
        assert_eq!(view.notes.len(), 2);
        assert_eq!(view.model.as_deref(), Some("gemma4:e4b"));
        assert!(view.last_run_at.is_some());
        assert_eq!(view.last_run_added, Some(2));
        let notes: Vec<_> = view.notes.iter().map(|note| note.text.as_str()).collect();
        assert!(notes.contains(&"You usually open the calendar first."));
        // The local call carried the structured facts and the local model's name.
        let bodies = chat_bodies(&stub);
        assert_eq!(bodies.len(), 1, "one local model call");
        assert!(bodies[0].contains("gemma4:e4b"));
        assert!(bodies[0].contains("petted"), "the day's journal counts reached the prompt: {}", bodies[0]);
        assert!(!bodies[0].contains("no-such-memory"), "a stored memory's words never reach the prompt");
        // The journal records that he reflected, with counts only.
        let journal = state.life.recent_journal(20).unwrap();
        let row = journal.iter().find(|row| row["kind"] == "reflection_ran").expect("the reflection event");
        assert_eq!(row["data"]["added"], 2);
        assert_eq!(row["data"]["total"], 2);
        // The notes survive in the store document.
        let saved = state.life.reflection().unwrap();
        assert_eq!(saved.notes.len(), 2);
        assert_eq!(saved.last_run_added, Some(2));
    }

    #[tokio::test]
    async fn a_second_reflection_reinforces_instead_of_duplicating() {
        let reply = notes_json(&[("You work late on Thursdays.", "Three Thursday sessions.", "medium")]);
        let stub = Stub::start(vec![answer_with(&reply), answer_with(&reply)]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);

        reflection_run_in(&state).await.unwrap();
        let second = reflection_run_in(&state).await.unwrap();
        assert_eq!(second.notes.len(), 1, "the same note is one note");
        assert_eq!(second.notes[0].seen, 2);
        assert_eq!(second.last_run_added, Some(0), "nothing new the second time");
        assert_eq!(chat_bodies(&stub).len(), 2);
        // The second prompt lists the existing note so the model can reinforce it.
        assert!(chat_bodies(&stub)[1].contains("You work late on Thursdays."));
    }

    #[tokio::test]
    async fn reflection_refuses_when_no_local_model_is_ready() {
        let dir = TempDir::new();
        let empty_listing = r#"{"version":"0.5.0","models":[]}"#;
        let stub = Stub::start(vec![Reply::json(200, empty_listing), Reply::json(200, empty_listing)]).await;
        let state = app_state(&dir, &stub.base);
        // The runtime answered its check but lists no model: nothing may run.
        models::refresh_local(&state).await;
        let view = reflection_state_in(&state).unwrap();
        assert_eq!(view.blocker, Some("local_model_missing"));
        let error = reflection_run_in(&state).await.unwrap_err();
        assert_eq!(error.code, "local_model_missing");
        assert!(state.life.reflection().unwrap().notes.is_empty());
        assert!(stub.requests().iter().all(|request| !request.path.ends_with("/api/chat")), "no model was called");

        // A runtime that is not running reads blocked too.
        let dir = TempDir::new();
        let dead = Stub::start(Vec::new()).await;
        let dead_base = dead.base.clone();
        drop(dead);
        let stopped = app_state(&dir, &dead_base);
        models::refresh_local(&stopped).await;
        let view = reflection_state_in(&stopped).unwrap();
        assert_eq!(view.blocker, Some("local_runtime_not_running"));
        assert_eq!(reflection_run_in(&stopped).await.unwrap_err().code, "local_runtime_not_running");
    }

    #[tokio::test]
    async fn a_persian_person_gets_a_persian_prompt() {
        let reply = notes_json(&[("صبح‌ها اول ایمیل را باز می‌کنی.", "سه روز صبح.", "medium")]);
        let stub = Stub::start(vec![answer_with(&reply)]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        state.life.set_language("fa").unwrap();

        let view = reflection_run_in(&state).await.unwrap();
        assert_eq!(view.notes.len(), 1);
        assert!(view.notes[0].text.contains("ایمیل"));
        let body = &chat_bodies(&stub)[0];
        assert!(body.contains("Persian"), "the prompt asks for Persian notes: {body}");
    }

    #[tokio::test]
    async fn a_malformed_model_answer_adds_nothing_and_still_marks_the_run() {
        let stub = Stub::start(vec![answer_with("I am not JSON at all.")]).await;
        let dir = TempDir::new();
        let state = app_state(&dir, &stub.base);
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);

        let view = reflection_run_in(&state).await.unwrap();
        assert!(view.notes.is_empty());
        assert_eq!(view.last_run_added, Some(0));
        assert!(view.last_run_at.is_some(), "the run happened; it just found nothing to keep");
    }

    #[test]
    fn notes_can_be_edited_and_forgotten_and_the_model_choice_is_local_only() {
        let dir = TempDir::new();
        let state = app_state(&dir, "http://127.0.0.1:9");
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        let doc = state
            .life
            .update_reflection(|reflection| {
                reflection.apply(
                    vec![NoteProposal { text: "A note.".into(), evidence: "fact".into(), confidence: "medium".into(), replaces: None }],
                    100.0,
                );
            })
            .unwrap();
        let id = doc.notes[0].id;

        let edited = reflection_edit_note_in(&state, id, "  My own words.  ").unwrap();
        assert_eq!(edited.notes[0].text, "My own words.");
        assert_eq!(reflection_edit_note_in(&state, id, "   ").unwrap_err().code, "invalid_request");
        assert_eq!(reflection_edit_note_in(&state, 999, "words").unwrap_err().code, "unknown_note");
        let forgotten = reflection_forget_note_in(&state, id).unwrap();
        assert!(forgotten.notes.is_empty());

        let chosen = reflection_set_model_in(&state, "gemma4:e4b").unwrap();
        assert_eq!(chosen.model.as_deref(), Some("gemma4:e4b"));
        assert_eq!(reflection_set_model_in(&state, "cloud-model").unwrap_err().code, "unknown_model");
        let enabled = reflection_set_enabled_in(&state, true).unwrap();
        assert!(enabled.enabled);
        let disabled = reflection_set_enabled_in(&state, false).unwrap();
        assert!(!disabled.enabled);
    }

    #[test]
    fn auto_runs_only_at_night_when_enabled_and_spaced() {
        let midnight = 1_000_000.0;
        assert!(should_run_auto(true, false, None, 23.0, true, midnight));
        assert!(should_run_auto(true, false, None, 2.0, true, midnight));
        assert!(!should_run_auto(false, false, None, 23.0, true, midnight), "off by default");
        assert!(!should_run_auto(true, true, None, 23.0, true, midnight), "privacy wins");
        assert!(!should_run_auto(true, false, None, 14.0, true, midnight), "not in the daytime");
        assert!(!should_run_auto(true, false, None, 6.0, true, midnight), "the night window ends at 6");
        assert!(!should_run_auto(true, false, None, 23.0, false, midnight), "no local model ready");
        assert!(should_run_auto(true, false, Some(midnight - 21.0 * 3_600.0), 23.0, true, midnight));
        assert!(!should_run_auto(true, false, Some(midnight - 10.0 * 3_600.0), 23.0, true, midnight), "once a night");
    }

    #[tokio::test]
    async fn a_cloud_model_listed_by_the_local_runtime_is_never_used_and_no_gateway_is_called() {
        let gateway = Stub::start(Vec::new()).await;
        let reply = notes_json(&[("Local note.", "fact", "low")]);
        let local = Stub::start(vec![answer_with(&reply)]).await;
        let dir = TempDir::new();
        let paths = dir.paths();
        let text = format!(r#"{{ "model_gateway": {{ "base_url": "{}", "contract": "v1" }} }}"#, gateway.base);
        std::fs::write(paths.settings_file(), text).unwrap();
        let state = Arc::new(AppState::with_ai(paths, None, Ai::with_local_url(&local.base), Arc::new(SystemClock::new())).unwrap());
        models::seed_local_models_raw_for_test(&state, &[("gemma4:e4b", false), ("gpt-oss:120b-cloud", true)]);

        let view = reflection_state_in(&state).unwrap();
        assert_eq!(view.models, vec!["gemma4:e4b".to_string()], "a cloud model the runtime lists is not offered on the local route");
        assert_eq!(reflection_set_model_in(&state, "gpt-oss:120b-cloud").unwrap_err().code, "unknown_model");
        let ran = reflection_run_in(&state).await.unwrap();
        assert_eq!(ran.notes.len(), 1);
        assert!(gateway.requests().is_empty(), "the gateway was never called: {:?}", gateway.requests());
        assert!(local.requests().iter().all(|request| !request.path.ends_with("/api/show")), "no tool probe on the local runtime");
    }

    #[tokio::test]
    async fn a_run_blocks_editing_and_forgetting_until_it_ends() {
        let dir = TempDir::new();
        let state = app_state(&dir, "http://127.0.0.1:9");
        models::seed_local_models_for_test(&state, &["gemma4:e4b"]);
        let doc = state
            .life
            .update_reflection(|reflection| {
                reflection.apply(
                    vec![NoteProposal { text: "A note.".into(), evidence: "fact".into(), confidence: "medium".into(), replaces: None }],
                    100.0,
                );
            })
            .unwrap();
        let id = doc.notes[0].id;

        assert!(state.reflection.try_begin());
        assert_eq!(reflection_run_in(&state).await.unwrap_err().code, "busy");
        assert_eq!(reflection_edit_note_in(&state, id, "changed").unwrap_err().code, "busy");
        assert_eq!(reflection_forget_note_in(&state, id).unwrap_err().code, "busy");
        assert_eq!(state.life.reflection().unwrap().notes[0].text, "A note.", "the note is untouched while a run holds it");
        state.reflection.end();

        assert_eq!(reflection_edit_note_in(&state, id, "changed").unwrap().notes[0].text, "changed");
        assert!(reflection_forget_note_in(&state, id).unwrap().notes.is_empty());
    }

    #[test]
    fn prompts_and_parsing_are_bounded_and_forgiving() {
        let prompt = reflection_prompt(&"fact line\n".repeat(2_000), &["old note".to_string()], "en");
        assert!(prompt.contains("Facts:"), "the prompt has its sections");
        assert!(prompt.len() < 12_000, "the prompt is bounded: {}", prompt.len());
        assert!(prompt.contains("English"));

        let parsed = parse_notes(
            "```json\n{\"notes\":[{\"text\":\"A note.\",\"evidence\":\"Because X.\",\"confidence\":\"high\"},{\"text\":\"\",\"evidence\":\"e\"},{\"text\":\"B.\",\"evidence\":\"\"}]}\n```",
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!((parsed[0].text.as_str(), parsed[0].evidence.as_str(), parsed[0].confidence.as_str()), ("A note.", "Because X.", "high"));
        let with_replacement =
            parse_notes("Here you go: {\"notes\":[{\"text\":\"New.\",\"evidence\":\"e\",\"confidence\":\"low\",\"replaces\":\"Old.\"}]} thanks");
        assert_eq!(with_replacement[0].replaces.as_deref(), Some("Old."));
        assert!(parse_notes("nothing useful").is_empty());
        assert!(parse_notes("{\"notes\":\"not an array\"}").is_empty());
    }
}
