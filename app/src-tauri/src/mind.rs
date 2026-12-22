//! The mind commands: what he knows, what he remembers, what he lived, and an export.
//!
//! The panel never opens the database: every read and write here goes through the same
//! `Life` the simulation runs in, so the training he is using and the training the page
//! shows are one record. The journal keeps the kind, never the person's words; the export
//! is the store's own document, which holds no connection configuration, usage, purchases,
//! conversation or token.

use crate::AppState;
use crate::error::CmdError;
use crate::life::Together;
use crate::log::warning;
use buddy_core::language::{self, Heard, TRICKS};
use buddy_core::patterns::LearnedHabit;
use buddy_core::training::{Source, Training};
use buddy_core::{Activity, Output};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tauri::State;

/// One cue and the trick it means to him, as the Train page lists them.
#[derive(Clone, Debug, Serialize)]
pub struct KnownWord {
    pub cue: String,
    pub trick: String,
    pub strength: f64,
    pub source: Source,
    pub rewards: u32,
    pub corrections: u32,
}

/// One of the sixteen things he can do, with its built-in cue.
#[derive(Clone, Debug, Serialize)]
pub struct Trick {
    pub id: String,
    /// A plain name for the trick, for a page that has no translation of its own.
    pub name: String,
    /// The cue a person can use to ask for it.
    pub cue: String,
}

/// What he knows, and what he could be taught.
#[derive(Clone, Debug, Serialize)]
pub struct TrainingState {
    pub known: Vec<KnownWord>,
    pub tricks: Vec<Trick>,
}

/// A memory he was told to keep, as the page lists it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryView {
    pub id: i64,
    pub ts: i64,
    pub text: String,
    pub language: String,
    pub source: String,
}

/// What an utterance meant, and what came of it.
#[derive(Clone, Debug, Serialize)]
pub struct HearOutcome {
    /// The core's reading of the words: a cue, praise, a correction, something to remember.
    pub heard: Heard,
    /// The trick the cue means to him, or the pairing feedback strengthened.
    pub trick: Option<String>,
    pub strength: Option<f64>,
    /// The memory just stored, when the words were "remember that …".
    pub memory: Option<MemoryView>,
    /// A stable code the page words in the person's language (see `message_for`).
    pub message: String,
}

/// One row of the journal. The store's public read has no row id, so `id` is this list's
/// own key: 0 is the newest row.
#[derive(Clone, Debug, Serialize)]
pub struct JournalRow {
    pub id: i64,
    pub ts: i64,
    pub kind: String,
}

/// Where the export was written.
#[derive(Clone, Debug, Serialize)]
pub struct ExportResult {
    pub path: String,
}

/// One word he was taught on a day, for the daily line in his own words (D-067).
#[derive(Clone, Debug, Serialize)]
pub struct DailyTaught {
    pub cue: String,
    pub trick: String,
}

/// One day as he would tell it, counted from the journal's event kinds (D-067). No words are
/// included except the cues he was taught that day; no model is asked.
#[derive(Clone, Debug, Default, Serialize)]
pub struct DailyNote {
    /// Local midnight of that day, Unix seconds.
    pub day: i64,
    pub watched: bool,
    pub petted: u32,
    pub praised: u32,
    pub treated: u32,
    pub fed: u32,
    pub watered: u32,
    pub played: u32,
    pub self_fed: u32,
    pub self_drank: u32,
    pub napped: u32,
    pub park: u32,
    pub taught: Vec<DailyTaught>,
}

/// A saved routine, as the About page lists it.
#[derive(Clone, Debug, Serialize)]
pub struct KnownRoutine {
    pub id: u64,
    pub name: String,
    pub apps: Vec<String>,
    pub steps: usize,
    pub created_at: f64,
    pub last_run: Option<f64>,
    pub runs: u32,
    pub successes: u32,
    pub failures: u32,
    pub standing_yes: bool,
    pub never: bool,
}

/// What he has learned about the person, for the About page: only what they told him to keep
/// and what he noticed, built on this computer with no model and no network.
#[derive(Clone, Debug, Serialize)]
pub struct AboutYou {
    pub memories: Vec<MemoryView>,
    pub taught: Vec<KnownWord>,
    pub habits: Vec<LearnedHabit>,
    pub routines: Vec<KnownRoutine>,
    pub together: Together,
}

/// The sixteen tricks with a plain name and the cue the lexicon answers to (FR-TRAIN-1). The
/// internal `snake_case` id never reaches the interface; `name` is a fallback for a page with
/// no translation of its own.
const TRICKS_INFO: [(&str, &str, &str); 16] = [
    ("come", "Come", "come"),
    ("sit", "Sit", "sit"),
    ("down", "Down", "down"),
    ("stand", "Stand", "stand"),
    ("stay", "Stay", "stay"),
    ("sleep", "Sleep", "sleep"),
    ("wake", "Wake up", "wake up"),
    ("speak", "Speak", "speak"),
    ("paw", "Paw", "paw"),
    ("spin", "Spin", "spin"),
    ("roll_over", "Roll over", "roll over"),
    ("bow", "Bow", "bow"),
    ("shake", "Shake off", "shake off"),
    ("stretch", "Stretch", "stretch"),
    ("play", "Play", "play"),
    ("look", "Look", "look"),
];

fn training_view(training: &Training) -> TrainingState {
    let known = training
        .known(&TRICKS)
        .into_iter()
        .map(|(cue, trick, pairing)| KnownWord {
            cue,
            trick,
            strength: pairing.strength,
            source: pairing.source,
            rewards: pairing.rewarded,
            corrections: pairing.corrected,
        })
        .collect();
    let tricks = TRICKS
        .iter()
        .map(|id| {
            let (name, cue) = TRICKS_INFO.iter().find(|(known, _, _)| known == id).map(|(_, name, cue)| (*name, *cue)).unwrap_or((*id, *id));
            Trick { id: (*id).to_string(), name: name.to_string(), cue: cue.to_string() }
        })
        .collect();
    TrainingState { known, tricks }
}

/// The strongest pairing for a cue: what the word means to him.
fn strongest(training: &Training, cue: &str) -> (Option<String>, Option<f64>) {
    training
        .known(&TRICKS)
        .into_iter()
        .find(|(heard, _, _)| heard == cue)
        .map(|(_, trick, pairing)| (Some(trick), Some(pairing.strength)))
        .unwrap_or((None, None))
}

/// The pairing the feedback just changed, from the journal entry the simulation wrote.
fn feedback_change(outputs: &[Output]) -> (Option<String>, Option<f64>) {
    for output in outputs {
        if let Output::Journal(entry) = output
            && matches!(entry.kind, "reinforced" | "corrected")
        {
            let trick = entry.data.get("trick").and_then(Value::as_str).map(str::to_string);
            let strength = entry.data.get("strength").and_then(Value::as_f64);
            return (trick, strength);
        }
    }
    (None, None)
}

/// A stable code; the page words it in the person's language (never vendor or internal text).
fn message_for(heard: &Heard, confused: bool) -> &'static str {
    match heard {
        Heard::Cue(_) if confused => "puzzled",
        Heard::Cue(_) => "obeyed",
        Heard::Praise => "praised",
        Heard::Treat => "treated",
        Heard::Approval => "approved",
        Heard::Correction => "corrected",
        Heard::Stop => "stopped",
        Heard::Quiet => "hushed",
        Heard::Remember(_) => "remembered",
        Heard::Teach { .. } => "taught",
        Heard::Yes | Heard::Always => "agreed",
        Heard::NotNow | Heard::NoHelp => "declined",
        Heard::Task { .. } => "task",
        Heard::Called => "called",
        Heard::Chat => "chat",
        Heard::Unknown => "unknown",
    }
}

fn training_state_in(state: &AppState) -> TrainingState {
    training_view(&state.life.training())
}

fn training_teach_in(state: &AppState, cue: &str, trick: &str) -> Result<TrainingState, CmdError> {
    if !TRICKS.contains(&trick) {
        return Err(CmdError::new("invalid_request"));
    }
    let mut cue = language::normalise(cue);
    if cue.is_empty() {
        return Err(CmdError::new("invalid_request"));
    }
    // The instinct row is keyed by the trick's id, and a built-in phrase is understood as that
    // id. Teaching the phrase as its own cue would add a second, never-matched row, so a phrase
    // that is the trick's own cue upgrades the instinct row instead.
    if let Some((_, _, phrase)) = TRICKS_INFO.iter().find(|(id, _, _)| *id == trick)
        && cue == language::normalise(phrase)
    {
        cue = trick.to_string();
    }
    state.life.teach(&cue, trick);
    Ok(training_view(&state.life.training()))
}

fn training_forget_in(state: &AppState, cue: &str) -> Result<TrainingState, CmdError> {
    // The Train page forgets a listed row by its cue key. A built-in row is keyed by the trick
    // id, and `roll_over` is the one id `normalise` would turn into "roll over". A built-in
    // phrase may also be stored under its own normalised words when it was taught for another
    // trick ("roll over" -> spin), so that exact stored row wins over the phrase's own trick.
    let raw = cue.trim();
    let normalised = language::normalise(raw);
    let taught = state.life.training().known_cues(&TRICKS);
    let key = if TRICKS.contains(&raw) {
        raw.to_string()
    } else if taught.iter().any(|known| known == &normalised) {
        normalised
    } else if let Some(id) = TRICKS_INFO.iter().find(|(_, _, phrase)| language::normalise(phrase) == normalised).map(|(id, _, _)| *id) {
        id.to_string()
    } else {
        normalised
    };
    if key.is_empty() {
        return Err(CmdError::new("invalid_request"));
    }
    state.life.forget(&key);
    Ok(training_view(&state.life.training()))
}

/// What the core reads in the words, without acting on them yet. `talk` reads this first so a
/// cue can act and never also reach a model.
pub(crate) fn understand_text(state: &AppState, text: &str) -> Heard {
    let training = state.life.training();
    let name = state.life.status().state.name;
    let taught = training.known_cues(&TRICKS);
    language::understand(text, &[name.as_str()], &taught)
}

/// Runs what he understood and reports it. A memory goes through the seam's `remember` (the one
/// writer); anything else makes the simulation act through `hear`.
pub(crate) fn outcome_for(state: &AppState, heard: Heard) -> HearOutcome {
    if let Heard::Remember(text) = &heard {
        let memory = state.life.remember(text).ok().flatten().and_then(|row| serde_json::from_value(row).ok());
        return HearOutcome { heard, trick: None, strength: None, memory, message: "remembered".into() };
    }
    let _ = state.life.hear(heard.clone());
    let training = state.life.training();
    let (trick, strength) = match &heard {
        Heard::Cue(cue) => strongest(&training, cue),
        Heard::Teach { cue, .. } => strongest(&training, &language::normalise(cue)),
        _ => (None, None),
    };
    let status = state.life.status();
    let confused = status.state.confusion > 0.5;
    // A cue said while he sleeps is ignored (except wake and come, when he may be woken), so
    // the strip must not claim he did it; after the cue, still asleep means it was ignored.
    let ignored_while_asleep = matches!(&heard, Heard::Cue(_)) && status.state.activity == Activity::Sleep;
    let message = if ignored_while_asleep { "asleep".to_string() } else { message_for(&heard, confused).to_string() };
    HearOutcome { heard, trick, strength, memory: None, message }
}

fn training_hear_in(state: &AppState, text: &str) -> Result<HearOutcome, CmdError> {
    Ok(outcome_for(state, understand_text(state, text)))
}

fn training_feedback_in(state: &AppState, kind: &str) -> Result<HearOutcome, CmdError> {
    let heard = match kind {
        "praise" => Heard::Praise,
        "treat" => Heard::Treat,
        "correct" => Heard::Correction,
        "quiet" => Heard::Quiet,
        "stop" => Heard::Stop,
        _ => return Err(CmdError::new("invalid_request")),
    };
    let outputs = state.life.hear(heard.clone());
    let (trick, strength) = feedback_change(&outputs);
    // Praise, a treat and a correction claim they trained the last cue. When nothing changed
    // (no recent cue, the window passed, or he is asleep), say so instead of claiming success.
    // Quiet and Stop are commands, not training, so their own words stay.
    let trains = matches!(kind, "praise" | "treat" | "correct");
    let message =
        if trains && trick.is_none() && strength.is_none() { "nothing_to_train".to_string() } else { message_for(&heard, false).to_string() };
    Ok(HearOutcome { heard, trick, strength, memory: None, message })
}

fn memories_list_in(state: &AppState) -> Result<Vec<MemoryView>, CmdError> {
    let rows = state.life.memories().map_err(|e| {
        warning!("could not list memories: {e}");
        CmdError::new("internal")
    })?;
    rows.into_iter()
        .map(|row| {
            serde_json::from_value(row).map_err(|e| {
                warning!("a memory row did not parse: {e}");
                CmdError::new("internal")
            })
        })
        .collect()
}

fn memory_forget_in(state: &AppState, id: i64) -> Result<bool, CmdError> {
    state.life.forget_memory(id).map_err(|e| {
        warning!("could not forget memory {id}: {e}");
        CmdError::new("internal")
    })
}

fn journal_list_in(state: &AppState, limit: usize) -> Result<Vec<JournalRow>, CmdError> {
    // The store keeps the last 5,000; a page asks for sixty, and this bounds any request.
    let limit = limit.clamp(1, 5_000);
    let rows = state.life.recent_journal(limit).map_err(|e| {
        warning!("could not read the journal: {e}");
        CmdError::new("internal")
    })?;
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| JournalRow {
            id: index as i64,
            ts: row.get("ts").and_then(Value::as_i64).unwrap_or(0),
            kind: row.get("kind").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
        .collect())
}

fn export_data_in(state: &AppState) -> Result<ExportResult, CmdError> {
    let now = state.now_unix();
    let document = state.life.export(now).map_err(|e| {
        warning!("could not build the export: {e}");
        CmdError::new("internal")
    })?;
    let dir = state.paths.data_dir.join("exports");
    std::fs::create_dir_all(&dir).map_err(|e| {
        warning!("could not create {}: {e}", dir.display());
        CmdError::new("internal")
    })?;
    let date = chrono::DateTime::from_timestamp(now, 0).map(|at| at.format("%Y-%m-%d").to_string()).unwrap_or_else(|| now.to_string());
    let path = dir.join(format!("buddy-{date}.json"));
    let bytes = serde_json::to_vec_pretty(&document).map_err(|e| {
        warning!("could not encode the export: {e}");
        CmdError::new("internal")
    })?;
    crate::paths::write_atomically(&path, &bytes).map_err(|e| {
        warning!("could not write {}: {e:#}", path.display());
        CmdError::new("internal")
    })?;
    Ok(ExportResult { path: path.display().to_string() })
}

/// What he has learned about the person: memories they asked him to keep, words they taught
/// him, routines he noticed (with their answers), routines they saved, and the time together.
fn about_you_in(state: &AppState) -> Result<AboutYou, CmdError> {
    let memories = memories_list_in(state)?;
    let taught = training_view(&state.life.training()).known.into_iter().filter(|word| word.source != Source::Instinct).collect();
    let habits = state.life.learned_habits();
    let routines = state
        .life
        .workflows()
        .into_iter()
        .map(|workflow| KnownRoutine {
            id: workflow.id,
            name: workflow.name,
            apps: workflow.apps,
            steps: workflow.steps.len(),
            created_at: workflow.created_at,
            last_run: workflow.last_run,
            runs: workflow.runs,
            successes: workflow.successes,
            failures: workflow.failures,
            standing_yes: workflow.standing_yes,
            never: workflow.never,
        })
        .collect();
    Ok(AboutYou { memories, taught, habits, routines, together: state.life.together() })
}

fn journal_daily_in(state: &AppState, days: usize) -> Result<Vec<DailyNote>, CmdError> {
    use chrono::{Duration as ChronoDuration, Local, TimeZone};
    let days = days.clamp(1, 14);
    let rows = state.life.recent_journal(5_000).map_err(|error| {
        warning!("could not read the journal: {error}");
        CmdError::new("internal")
    })?;
    let today = Local::now().date_naive();
    let local_midnight = |date: chrono::NaiveDate| -> Option<i64> {
        let naive = date.and_hms_opt(0, 0, 0)?;
        // Where local 00:00 does not exist (a DST spring-forward), pick the first valid
        // local instant of that day instead of dropping the day.
        for minutes in 0..=180 {
            if let Some(at) = Local.from_local_datetime(&(naive + ChronoDuration::minutes(minutes))).earliest() {
                return Some(at.timestamp());
            }
        }
        None
    };
    let mut notes = Vec::new();
    for offset in 0..days {
        let date = today - ChronoDuration::days(offset as i64);
        let (Some(start), Some(end)) = (local_midnight(date), local_midnight(date + ChronoDuration::days(1))) else { continue };
        let mut note = DailyNote { day: start, ..Default::default() };
        let mut opened = false;
        let mut busy = false;
        for row in &rows {
            let ts = row.get("ts").and_then(Value::as_i64).unwrap_or(0);
            if ts < start || ts >= end {
                continue;
            }
            let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
            match kind {
                "session_start" | "user_back" => opened = true,
                "petted" => {
                    note.petted += 1;
                    busy = true;
                }
                "praised" => {
                    note.praised += 1;
                    busy = true;
                }
                "treated" => {
                    note.treated += 1;
                    busy = true;
                }
                "fed" => {
                    note.fed += 1;
                    busy = true;
                }
                "watered" => {
                    note.watered += 1;
                    busy = true;
                }
                "played" => {
                    note.played += 1;
                    busy = true;
                }
                "self_fed" => {
                    note.self_fed += 1;
                    busy = true;
                }
                "self_drank" => {
                    note.self_drank += 1;
                    busy = true;
                }
                "napped" => {
                    note.napped += 1;
                    busy = true;
                }
                "park_visit" => {
                    note.park += 1;
                    busy = true;
                }
                "taught" => {
                    if let Some(data) = row.get("data") {
                        let cue = data.get("cue").and_then(Value::as_str).unwrap_or("").trim();
                        let trick = data.get("trick").and_then(Value::as_str).unwrap_or("").trim();
                        if !cue.is_empty() && !trick.is_empty() {
                            note.taught.push(DailyTaught { cue: cue.to_string(), trick: trick.to_string() });
                            busy = true;
                        }
                    }
                }
                _ => {}
            }
        }
        // "Guarded your desk" only on a day with something else to tell; opening the app and
        // doing nothing stays a quiet day.
        note.watched = opened && busy;
        if busy || offset == 0 {
            notes.push(note);
        }
    }
    Ok(notes)
}

#[tauri::command]
pub fn journal_daily(state: State<'_, Arc<AppState>>, days: usize) -> Result<Vec<DailyNote>, CmdError> {
    journal_daily_in(&state, days)
}

#[tauri::command]
pub fn about_you(state: State<'_, Arc<AppState>>) -> Result<AboutYou, CmdError> {
    about_you_in(&state)
}

#[tauri::command]
pub fn training_state(state: State<'_, Arc<AppState>>) -> TrainingState {
    training_state_in(&state)
}

#[tauri::command]
pub fn training_teach(state: State<'_, Arc<AppState>>, cue: String, trick: String) -> Result<TrainingState, CmdError> {
    training_teach_in(&state, &cue, &trick)
}

#[tauri::command]
pub fn training_forget(state: State<'_, Arc<AppState>>, cue: String) -> Result<TrainingState, CmdError> {
    training_forget_in(&state, &cue)
}

#[tauri::command]
pub fn training_hear(state: State<'_, Arc<AppState>>, text: String) -> Result<HearOutcome, CmdError> {
    training_hear_in(&state, &text)
}

#[tauri::command]
pub fn training_feedback(state: State<'_, Arc<AppState>>, kind: String) -> Result<HearOutcome, CmdError> {
    training_feedback_in(&state, &kind)
}

#[tauri::command]
pub fn memories_list(state: State<'_, Arc<AppState>>) -> Result<Vec<MemoryView>, CmdError> {
    memories_list_in(&state)
}

#[tauri::command]
pub fn memory_forget(state: State<'_, Arc<AppState>>, id: i64) -> Result<bool, CmdError> {
    memory_forget_in(&state, id)
}

#[tauri::command]
pub fn journal_list(state: State<'_, Arc<AppState>>, limit: usize) -> Result<Vec<JournalRow>, CmdError> {
    journal_list_in(&state, limit)
}

#[tauri::command]
pub fn export_data(state: State<'_, Arc<AppState>>) -> Result<ExportResult, CmdError> {
    export_data_in(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use buddy_core::workflow::WorkflowStep;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-mind-{}", uuid::Uuid::new_v4()));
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

    fn state(dir: &TempDir) -> Arc<AppState> {
        Arc::new(AppState::new(dir.paths(), None).unwrap())
    }

    fn strength_in(view: &TrainingState, cue: &str, trick: &str) -> Option<f64> {
        view.known.iter().find(|w| w.cue == cue && w.trick == trick).map(|w| w.strength)
    }

    #[test]
    fn training_state_reports_the_sixteen_tricks_and_an_instinct_row() {
        let dir = TempDir::new();
        let state = state(&dir);
        let view = training_state_in(&state);
        assert_eq!(view.tricks.len(), 16, "the sixteen built-in tricks");
        assert_eq!(view.known.iter().filter(|w| w.source == Source::Instinct).count(), 16, "one instinct row per trick");
        let sit = view.known.iter().find(|w| w.cue == "sit" && w.trick == "sit").expect("the instinct row for sit");
        assert_eq!(sit.source, Source::Instinct);
        assert!((sit.strength - 0.35).abs() < 1e-9, "instinct strength: {}", sit.strength);
        assert_eq!((sit.rewards, sit.corrections), (0, 0));
        assert!(view.tricks.iter().any(|t| t.id == "roll_over" && t.name == "Roll over"));

        // An instinct row has nothing to forget: it is still there afterwards.
        let after = training_forget_in(&state, "sit").unwrap();
        let sit = after.known.iter().find(|w| w.cue == "sit" && w.trick == "sit").expect("the instinct row returns");
        assert_eq!(sit.source, Source::Instinct);
    }

    #[test]
    fn teaching_adds_a_taught_cue() {
        let dir = TempDir::new();
        let state = state(&dir);
        let view = training_teach_in(&state, "Bang!", "roll_over").unwrap();
        let row = view.known.iter().find(|w| w.cue == "bang" && w.trick == "roll_over").expect("the taught cue, normalised");
        assert_eq!(row.source, Source::Taught);
        assert!(row.strength >= 0.55);
        assert!(training_teach_in(&state, "x", "fly").is_err(), "a trick he cannot do is refused");
        assert!(training_teach_in(&state, "   ", "sit").is_err(), "an empty cue is refused");
    }

    #[test]
    fn teaching_a_built_in_phrase_upgrades_its_instinct_row_instead_of_adding_one() {
        let dir = TempDir::new();
        let state = state(&dir);
        let view = training_teach_in(&state, "Roll over", "roll_over").unwrap();

        // The instinct row is keyed by the trick id; the taught phrase must not add a second
        // row for the same trick (which no cue would ever match).
        let rows: Vec<_> = view.known.iter().filter(|w| w.trick == "roll_over").collect();
        assert_eq!(rows.len(), 1, "one row for roll_over, not the instinct row plus a taught one");
        assert_eq!(rows[0].cue, "roll_over", "the built-in phrase is stored as the trick id");
        assert_eq!(rows[0].source, Source::Taught, "the instinct row was upgraded");
        assert!(rows[0].strength >= 0.55);
        assert!(!view.known.iter().any(|w| w.cue == "roll over"), "the phrase is never a key of its own");
    }

    #[test]
    fn forgetting_a_taught_built_in_phrase_works_by_id_and_by_phrase() {
        let dir = TempDir::new();
        let state = state(&dir);

        // The page lists the upgraded row by its id, `roll_over`.
        training_teach_in(&state, "Roll over", "roll_over").unwrap();
        let after = training_forget_in(&state, "roll_over").unwrap();
        let row = after.known.iter().find(|w| w.trick == "roll_over").expect("the instinct row");
        assert_eq!(row.source, Source::Instinct, "the page's Forget by id restores instinct");
        assert!((row.strength - 0.35).abs() < 1e-9);

        // A person typing the phrase reaches the same key.
        training_teach_in(&state, "Roll over", "roll_over").unwrap();
        let after = training_forget_in(&state, "roll over").unwrap();
        let row = after.known.iter().find(|w| w.trick == "roll_over").expect("the instinct row");
        assert_eq!(row.source, Source::Instinct, "a typed phrase also restores instinct");
    }

    #[test]
    fn forgetting_a_built_in_phrase_taught_for_another_trick_removes_that_row() {
        let dir = TempDir::new();
        let state = state(&dir);
        let view = training_teach_in(&state, "Roll over", "spin").unwrap();
        assert!(view.known.iter().any(|w| w.cue == "roll over" && w.trick == "spin" && w.source == Source::Taught));

        let after = training_forget_in(&state, "roll over").unwrap();
        assert!(!after.known.iter().any(|w| w.cue == "roll over" && w.trick == "spin"), "the taught row keyed by the phrase is gone");
        let roll = after.known.iter().find(|w| w.cue == "roll_over" && w.trick == "roll_over").expect("the built-in row stays");
        assert_eq!(roll.source, Source::Instinct);
    }

    #[test]
    fn a_cue_said_while_he_sleeps_says_he_is_asleep_not_that_he_did_it() {
        let dir = TempDir::new();
        let state = state(&dir);
        state.life.apply_for_test(buddy_core::Command::Sleep);
        let outcome = training_hear_in(&state, "sit").unwrap();
        assert_eq!(outcome.heard, Heard::Cue("sit".into()));
        assert_eq!(outcome.message, "asleep", "the ignored cue is not reported as obeyed");
    }

    #[test]
    fn forgetting_a_taught_cue_returns_it_to_instinct() {
        let dir = TempDir::new();
        let state = state(&dir);
        let taught = training_teach_in(&state, "sit", "sit").unwrap();
        assert!(strength_in(&taught, "sit", "sit").is_some());
        assert!(taught.known.iter().any(|w| w.cue == "sit" && w.trick == "sit" && w.source == Source::Taught));

        let after = training_forget_in(&state, "sit").unwrap();
        let row = after.known.iter().find(|w| w.cue == "sit" && w.trick == "sit").expect("the instinct row");
        assert_eq!(row.source, Source::Instinct);
        assert!((row.strength - 0.35).abs() < 1e-9);
        // Forgetting it again is harmless.
        assert!(training_forget_in(&state, "sit").is_ok());
    }

    #[test]
    fn hearing_a_built_in_cue_reports_the_cue_and_its_trick() {
        let dir = TempDir::new();
        let state = state(&dir);
        let outcome = training_hear_in(&state, "sit").unwrap();
        assert_eq!(outcome.heard, Heard::Cue("sit".into()));
        assert_eq!(outcome.trick.as_deref(), Some("sit"));
        assert!(outcome.strength.is_some());
        assert!(matches!(outcome.message.as_str(), "obeyed" | "puzzled"));

        let unknown = training_hear_in(&state, "the weather is lovely").unwrap();
        assert_eq!(unknown.heard, Heard::Unknown);
        assert_eq!(unknown.trick, None);
        assert_eq!(unknown.message, "unknown");
    }

    #[test]
    fn feedback_after_he_obeys_raises_the_strength_and_reports_it() {
        let dir = TempDir::new();
        let state = state(&dir);
        // He obeys a cue about half the time; ask until he does, then reward that response.
        let mut heard = training_hear_in(&state, "sit").unwrap();
        let mut tries = 0;
        while heard.message != "obeyed" && tries < 200 {
            heard = training_hear_in(&state, "sit").unwrap();
            tries += 1;
        }
        assert_eq!(heard.message, "obeyed", "he obeyed within {tries} attempts");
        let before = training_state_in(&state).known.iter().find(|w| w.cue == "sit" && w.trick == "sit").map(|w| w.strength).unwrap();

        let feedback = training_feedback_in(&state, "praise").unwrap();
        assert_eq!(feedback.heard, Heard::Praise);
        assert_eq!(feedback.trick.as_deref(), Some("sit"));
        let strength = feedback.strength.expect("the reward reports a strength");
        assert!(strength > before, "praise raises it: {strength} > {before}");
        let after = training_state_in(&state).known.iter().find(|w| w.cue == "sit" && w.trick == "sit").map(|w| w.strength).unwrap();
        assert!(after > before);

        assert!(training_feedback_in(&state, "pet").is_err(), "a kind of feedback he does not know is refused");
    }

    #[test]
    fn feedback_with_nothing_to_train_says_so_instead_of_claiming_success() {
        let dir = TempDir::new();
        let state = state(&dir);
        // No cue has been heard, so praise changes nothing.
        let feedback = training_feedback_in(&state, "praise").unwrap();
        assert_eq!(feedback.trick, None);
        assert_eq!(feedback.strength, None);
        assert_eq!(feedback.message, "nothing_to_train");

        // A correction with nothing to correct is the same.
        let correction = training_feedback_in(&state, "correct").unwrap();
        assert_eq!(correction.message, "nothing_to_train");

        // Quiet and Stop are commands, not training, so they keep their own words.
        assert_eq!(training_feedback_in(&state, "quiet").unwrap().message, "hushed");
        assert_eq!(training_feedback_in(&state, "stop").unwrap().message, "stopped");
    }

    #[test]
    fn memories_are_listed_and_forgotten() {
        let dir = TempDir::new();
        let state = state(&dir);
        let outcome = training_hear_in(&state, "remember that I prefer working late.").unwrap();
        assert!(matches!(&outcome.heard, Heard::Remember(text) if text == "I prefer working late."));
        let memory = outcome.memory.clone().expect("the stored memory");
        assert_eq!(memory.text, "I prefer working late.");
        assert_eq!(memory.language, "en");
        assert_eq!(memory.source, "told");

        let list = memories_list_in(&state).unwrap();
        assert!(list.iter().any(|m| m.id == memory.id && m.text == memory.text));
        assert!(memory_forget_in(&state, memory.id).unwrap());
        assert!(!memory_forget_in(&state, memory.id).unwrap(), "nothing left to forget");
        assert!(memories_list_in(&state).unwrap().is_empty());
    }

    #[test]
    fn about_you_reports_memories_taught_words_routines_and_time_together() {
        let dir = TempDir::new();
        let state = state(&dir);

        // A fresh dog: nothing learned about the person yet, and the instinct rows are not
        // "words you taught him".
        let empty = about_you_in(&state).unwrap();
        assert!(empty.memories.is_empty());
        assert!(empty.taught.is_empty(), "the sixteen instinct rows are not taught words");
        assert!(empty.habits.is_empty());
        assert!(empty.routines.is_empty());
        assert_eq!((empty.together.pets, empty.together.name_calls), (0, 0));
        assert_eq!(empty.together.sessions, 1, "this first session");

        // A memory, a taught word, a pet and a saved routine show up.
        state.life.remember("I work late").unwrap();
        state.life.teach("bang", "roll_over");
        state.life.apply_for_test(buddy_core::Command::Pet);
        state
            .life
            .record_workflow_steps("Morning", vec![WorkflowStep::OpenApp { app: "terminal".into() }, WorkflowStep::OpenApp { app: "editor".into() }])
            .unwrap();

        let about = about_you_in(&state).unwrap();
        assert_eq!(about.memories.len(), 1);
        assert_eq!(about.memories[0].text, "I work late");
        assert_eq!(about.taught.len(), 1, "only the cue the person taught, not the instinct rows");
        assert_eq!((about.taught[0].cue.as_str(), about.taught[0].trick.as_str()), ("bang", "roll_over"));
        assert_eq!(about.taught[0].source, Source::Taught);
        assert_eq!(about.routines.len(), 1);
        assert_eq!(about.routines[0].name, "Morning");
        assert_eq!(about.routines[0].apps, ["terminal", "editor"]);
        assert_eq!(about.routines[0].steps, 2);
        assert_eq!((about.routines[0].runs, about.routines[0].successes, about.routines[0].failures), (0, 0, 0));
        assert!(about.together.pets >= 1);
        assert_eq!(about.together.name_calls, 0);

        // Forgetting the memory removes it from this view too; the routine stays.
        let id = about.memories[0].id;
        assert!(memory_forget_in(&state, id).unwrap());
        let after = about_you_in(&state).unwrap();
        assert!(after.memories.is_empty());
        assert_eq!(after.routines.len(), 1);
    }

    #[test]
    fn journal_list_returns_the_newest_rows() {
        let dir = TempDir::new();
        let state = state(&dir);
        for kind in ["probe_one", "probe_two", "probe_three"] {
            state.life.journal(kind, &serde_json::json!({}));
        }
        let rows = journal_list_in(&state, 2).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "probe_three", "newest first");
        assert_eq!(rows[1].kind, "probe_two");
        let all = journal_list_in(&state, 60).unwrap();
        assert!(all.iter().any(|r| r.kind == "session_start"), "the session event is in the journal");
    }

    #[test]
    fn export_writes_the_documented_json_without_secrets() {
        let dir = TempDir::new();
        let paths = dir.paths();
        // A connection file with a secret the export must never read or carry.
        std::fs::write(paths.settings_file(), br#"{"identity":{"token":"SECRET-TOKEN-XYZ"},"models":{"api_key":"SECRET-KEY-ABC"}}"#).unwrap();
        let state = Arc::new(AppState::new(paths, None).unwrap());
        state.life.journal("probe_export", &serde_json::json!({ "ok": true }));
        training_hear_in(&state, "remember that the build is broken").unwrap();

        let result = export_data_in(&state).unwrap();
        let path = Path::new(&result.path);
        assert!(path.exists(), "the export file exists at {}", result.path);
        assert_eq!(path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()), Some("exports"));
        let name = path.file_name().and_then(|n| n.to_str()).expect("a file name");
        assert!(name.starts_with("buddy-") && name.ends_with(".json"), "{name}");

        let text = std::fs::read_to_string(path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().expect("the export is an object");
        for key in ["schema_version", "state", "memories", "journal"] {
            assert!(object.contains_key(key), "the export has {key}");
        }
        let allowed = ["schema_version", "exported_at", "state", "memories", "journal"];
        assert!(object.keys().all(|key| allowed.contains(&key.as_str())), "only the documented keys: {:?}", object.keys().collect::<Vec<_>>());
        assert!(value["memories"].as_array().unwrap().iter().any(|m| m["text"] == "the build is broken"));
        assert!(value["journal"].as_array().unwrap().iter().any(|j| j["kind"] == "probe_export"));

        for secret in ["SECRET-TOKEN-XYZ", "SECRET-KEY-ABC"] {
            assert!(!text.contains(secret), "the export never carries {secret}");
        }
        for forbidden in ["gateways", "connections", "usage", "purchases", "api_key", "token"] {
            assert!(!text.contains(forbidden), "the export never carries {forbidden}");
        }
    }
    #[test]
    fn daily_notes_summarize_a_day_from_the_journals_kinds_and_taught_words() {
        let dir = TempDir::new();
        let state = state(&dir);
        for _ in 0..2 {
            state.life.journal("petted", &serde_json::json!({}));
        }
        state.life.journal("fed", &serde_json::json!({}));
        state.life.journal("played", &serde_json::json!({}));
        state.life.journal("napped", &serde_json::json!({ "secs": 900.0 }));
        state.life.journal("self_fed", &serde_json::json!({}));
        state.life.journal("park_visit", &serde_json::json!({ "secs": 600.0 }));
        state.life.journal("taught", &serde_json::json!({ "cue": "invoice", "trick": "sit" }));
        let notes = journal_daily_in(&state, 7).unwrap();
        assert_eq!(notes.len(), 1, "today is reported; a quiet older day is left out");
        let note = &notes[0];
        assert!(note.day > 0);
        assert!(note.watched, "the session_start event on opening counts as guarding the desk");
        assert_eq!((note.petted, note.fed, note.played), (2, 1, 1));
        assert_eq!((note.self_fed, note.napped, note.park), (1, 1, 1));
        assert_eq!(note.taught.len(), 1);
        assert_eq!((note.taught[0].cue.as_str(), note.taught[0].trick.as_str()), ("invoice", "sit"));
        // Asking for fewer days still returns today; the bound clamps a zero or a huge number.
        assert_eq!(journal_daily_in(&state, 0).unwrap().len(), 1);
        assert!(journal_daily_in(&state, 99).unwrap().len() <= 14);
    }

    #[test]
    fn a_day_with_nothing_yet_still_has_a_note_for_today() {
        let dir = TempDir::new();
        let state = state(&dir);
        let notes = journal_daily_in(&state, 3).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].petted, notes[0].napped, notes[0].park), (0, 0, 0));
        assert!(!notes[0].watched, "opening the app and doing nothing is a quiet day");
    }
}
