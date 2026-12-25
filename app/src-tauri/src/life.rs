//! Hosts the simulation: the previous project's daemon loop, inside the app process.
//!
//! The loop ticks every 50 ms while he moves and 250 ms at rest, saves every 30 s, and
//! pushes `StateMsg` to the overlay when it changes. The panel and the overlay are clients:
//! either can close or crash without interrupting his life. He keeps living with no model
//! and no network.

use crate::error::CmdError;
use crate::log::{info, warning};
use crate::skills::Permissions;
use anyhow::Result;
use buddy_core::notices::{Notice, NoticeBoard, NoticeInput, Observation, OfferInput, Proposal, WorkflowOfferInput};
use buddy_core::patterns::{HabitAnswer, LearnedHabit};
use buddy_core::reflection::Reflection;
use buddy_core::signals::{CoarseStep, LearnedShape, SignalAnswer};
use buddy_core::sim::Answer;
use buddy_core::training::Training;
use buddy_core::workflow::{Workflow, WorkflowStep};
use buddy_core::{Body, Command, Heard, Identity, Life as LifeRecord, Mind, Output, Settings, Sim, StateMsg, Stimulus, Store};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

const TICK_MOVING: Duration = Duration::from_millis(50);
const TICK_RESTING: Duration = Duration::from_millis(250);
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// How often the notice board reads the simulation while the panel is closed.
const NOTICE_EVERY: Duration = Duration::from_secs(30);
/// A launch after at least this long away earns a welcome-back card.
const WELCOME_BACK_AFTER: i64 = 30 * 60;
/// His own offer lapses this long after it is made (D-023, FR-PAT-2).
const OFFER_LAPSE_SECS: f64 = 90.0;

/// The simulation's wall clock, for the life loop that runs without an `AppState` clock.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// The local hour, with `BUDDY_HOUR` pinning it for tests (a sleeping dog answers
/// differently, so a test that passes at noon must not fail at night). The `buddy_state`
/// tool reports the same clock the simulation follows.
pub(crate) fn local_hour() -> f64 {
    use chrono::Timelike;
    if let Some(hour) = std::env::var("BUDDY_HOUR").ok().and_then(|h| h.parse::<f64>().ok()) {
        return hour.rem_euclid(24.0);
    }
    let t = chrono::Local::now();
    f64::from(t.hour()) + f64::from(t.minute()) / 60.0
}

struct Inner {
    store: Store,
    sim: Sim,
    started: f64,
    last_state: Option<StateMsg>,
    last_push: Instant,
    last_save: Instant,
    /// The person's grants, kept beside the simulation and saved with it.
    permissions: Permissions,
    /// What he wants the person to see.
    notices: NoticeBoard,
    last_notices: Instant,
    /// Consumed by the first board update after a long absence.
    welcome_back_once: bool,
    /// An offer he just made and the person has not answered yet.
    pending_offer: Option<PendingOffer>,
    /// A workflow-draft offer he just made and the person has not answered yet (D-066).
    pending_workflow_offer: Option<PendingWorkflowOffer>,
}

/// One waiting offer: the card's id, the habit and app, and when it lapses.
#[derive(Clone, Debug)]
struct PendingOffer {
    id: String,
    habit: String,
    app: String,
    standing: bool,
    expires_at: f64,
}

/// One waiting workflow-draft offer: the card's id, the shape key, the semantic steps shown
/// as the storyboard (no typed text), and when it lapses.
#[derive(Clone, Debug)]
struct PendingWorkflowOffer {
    id: String,
    key: String,
    steps: Vec<WorkflowStep>,
    expires_at: f64,
}

pub struct Life {
    inner: Mutex<Inner>,
    stop: AtomicBool,
    /// The window handle the one-off renderer events go to, attached in `setup`; tests run
    /// without one and simply drop the events (D-070).
    app: Mutex<Option<AppHandle>>,
    pub data_dir: String,
}

/// The time the person and he have spent together, for the About page. Counts only: his age
/// in days, sessions, pets and the times he was called by name.
#[derive(Clone, Debug, Serialize)]
pub struct Together {
    pub days: f64,
    pub sessions: u64,
    pub pets: u64,
    pub name_calls: u64,
}

#[derive(Serialize)]
pub struct LifeStatus {
    pub state: StateMsg,
    pub needs: buddy_core::needs::Needs,
    pub asleep_by_user: bool,
    /// Whether the desktop dog is on (D-039). The panel hides the hide/show action while it
    /// is off; the setting is read at launch and changes on the next start.
    pub show_desktop_dog: bool,
    pub data_dir: String,
}

/// A one-off for the renderer (a sound, a look), emitted as `buddy-event`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct RendererEvent {
    name: &'static str,
    args: serde_json::Value,
}

impl Life {
    pub fn open(db: &std::path::Path, data_dir: String) -> Result<Life> {
        let store = Store::open(db)?;
        let start = now();
        let (identity, newborn) = match store.load::<Identity>("identity")? {
            Some(identity) => (identity, false),
            None => (Identity { name: "Buddy".into(), born_at: start as i64 }, true),
        };
        let mut life: LifeRecord = store.load("life")?.unwrap_or_default();
        let settings: Settings = store.load("settings")?.unwrap_or_default();
        let body: Body = store.load("body")?.unwrap_or_default();
        let mind: Mind = store.load("mind")?.unwrap_or_default();
        // A broken grants or notices document must not cost the person his whole dog: the
        // store's own recovery covers the file, and a readable document is used as it is.
        let permissions: Permissions = match store.load("permissions") {
            Ok(value) => value.unwrap_or_default(),
            Err(error) => {
                warning!("the permissions could not be read ({error:#}); using the defaults");
                Permissions::default()
            }
        };
        let (notices, notices_broken) = match store.load("notices") {
            Ok(value) => (value.unwrap_or_default(), false),
            Err(error) => {
                warning!("the notices could not be read ({error:#}); starting an empty board");
                (NoticeBoard::default(), true)
            }
        };
        let remembered = store.recent_behaviour(400)?;
        if newborn {
            store.journal(start as i64, "born", &json!({ "name": identity.name }))?;
        }
        if let Some(note) = &store.recovery_note {
            warning!("database recovered: {note}");
            store.journal(start as i64, "recovered", &json!({ "note": note }))?;
        }
        let away_secs = if life.last_seen > 0 { start as i64 - life.last_seen } else { 0 };
        life.sessions += 1;
        store.journal(start as i64, "session_start", &json!({ "away_secs": away_secs, "session": life.sessions }))?;
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let mut sim = Sim::new(identity, life, settings, body, mind, seed);
        sim.remember(remembered.iter().map(|r| (r.ts + r.secs, r.activity, r.variant)));
        sim.returned_after(away_secs as f64);
        let inner = Inner {
            store,
            sim,
            started: start,
            last_state: None,
            last_push: Instant::now(),
            last_save: Instant::now(),
            permissions,
            notices,
            last_notices: Instant::now(),
            welcome_back_once: away_secs >= WELCOME_BACK_AFTER,
            pending_offer: None,
            pending_workflow_offer: None,
        };
        let life = Life { inner: Mutex::new(inner), stop: AtomicBool::new(false), app: Mutex::new(None), data_dir };
        life.persist()?;
        if notices_broken {
            // The design's promise: an empty board and one plain error card, never a silent loss.
            life.notice_error("");
        }
        life.refresh_notices();
        info!("life opened (newborn: {newborn}, away {away_secs} s)");
        Ok(life)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic while holding the lock must not take his life with it.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn persist(&self) -> Result<()> {
        let inner = self.lock();
        persist(&inner, now())
    }

    /// Gives the life host the app handle for one-off renderer events from paths that have no
    /// handle of their own (hearing a cue, finishing a task). Called once in setup.
    pub fn attach_app(&self, app: AppHandle) {
        *self.app.lock().unwrap_or_else(|p| p.into_inner()) = Some(app);
    }

    fn emit_events(&self, events: Vec<RendererEvent>) {
        if events.is_empty() {
            return;
        }
        let handle = self.app.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(app) = handle {
            emit_all(&app, events);
        }
    }

    pub fn status(&self) -> LifeStatus {
        let inner = self.lock();
        LifeStatus {
            state: inner.sim.snapshot(now()),
            needs: inner.sim.needs.clone(),
            asleep_by_user: inner.sim.settings.asleep_by_user,
            show_desktop_dog: inner.sim.settings.show_desktop_dog,
            data_dir: self.data_dir.clone(),
        }
    }

    /// Reads the simulation into the notice board now. The panel calls this on every poll; the
    /// life loop does it on its own so unread counts grow while the panel is closed.
    fn refresh_notices(&self) {
        let mut inner = self.lock();
        refresh_notices(&mut inner, now());
    }

    /// The cards, the unread count, and whether quiet mode is on.
    pub fn notices(&self) -> (Vec<Notice>, usize, bool) {
        let mut inner = self.lock();
        let at = now();
        refresh_notices(&mut inner, at);
        (inner.notices.notices().to_vec(), inner.notices.unread(), inner.sim.settings.quiet)
    }

    pub fn notice(&self, key: &str) -> Option<Notice> {
        let mut inner = self.lock();
        refresh_notices(&mut inner, now());
        inner.notices.notice(key).cloned()
    }

    pub fn notice_proposal(&self, key: &str) -> Option<Proposal> {
        let mut inner = self.lock();
        refresh_notices(&mut inner, now());
        inner.notices.proposal(key)
    }

    /// Claims a proposal before running it: the card is removed, so a second Run finds nothing.
    pub fn notice_claim(&self, key: &str) -> Option<Proposal> {
        let mut inner = self.lock();
        let at = now();
        refresh_notices(&mut inner, at);
        let proposal = inner.notices.proposal(key)?;
        inner.notices.remove(key);
        save_notices(&inner, at);
        Some(proposal)
    }

    /// Adds the result card after a claimed proposal ran; answers its key.
    pub fn notice_record_result(&self, skill: &str, arguments: &Value, ok: bool, code: &str) -> String {
        let mut inner = self.lock();
        let at = now();
        let key = inner.notices.record_result(skill, arguments, ok, code, at);
        save_notices(&inner, at);
        key
    }

    /// Adds a plain error card.
    pub fn notice_error(&self, code: &str) -> String {
        let mut inner = self.lock();
        let at = now();
        let key = inner.notices.error(code, at);
        save_notices(&inner, at);
        key
    }

    /// A spoken request waits as a proposal card. The key names it.
    pub fn notice_propose(&self, skill: &str, arguments: &Value) -> String {
        let mut inner = self.lock();
        let at = now();
        let quiet = inner.sim.settings.quiet;
        let (key, _) = inner.notices.propose(skill, arguments, quiet, at);
        save_notices(&inner, at);
        key
    }

    /// A proposal ran: its card becomes a result card. The new key, when it did.
    pub fn notice_resolve(&self, key: &str, ok: bool, code: &str) -> Option<String> {
        let mut inner = self.lock();
        let at = now();
        let result = inner.notices.resolve_proposal(key, ok, code, at);
        if result.is_some() {
            save_notices(&inner, at);
        }
        result
    }

    pub fn notice_later(&self, key: &str) -> bool {
        let mut inner = self.lock();
        let at = now();
        let changed = inner.notices.later(key, at);
        if changed {
            save_notices(&inner, at);
        }
        changed
    }

    pub fn notice_remove(&self, key: &str) -> bool {
        let mut inner = self.lock();
        let at = now();
        let removes_offer = inner.pending_offer.as_ref().is_some_and(|offer| format!("offer-{}", offer.id) == key);
        if removes_offer {
            drop_pending_offer(&mut inner, at);
        }
        let changed = inner.notices.remove(key);
        if changed {
            save_notices(&inner, at);
        }
        changed
    }

    pub fn notice_clear(&self) -> bool {
        let mut inner = self.lock();
        let at = now();
        drop_pending_offer(&mut inner, at);
        drop_pending_workflow_offer(&mut inner, at);
        let changed = inner.notices.clear(at);
        if changed {
            save_notices(&inner, at);
        }
        changed
    }

    pub fn notice_seen(&self) -> bool {
        let mut inner = self.lock();
        let at = now();
        let changed = inner.notices.seen();
        if changed {
            save_notices(&inner, at);
        }
        changed
    }

    /// Removes an offer's card; "never" keeps it from coming back.
    pub fn answer_offer(&self, id: &str, never: bool) -> bool {
        let mut inner = self.lock();
        let at = now();
        let changed = inner.notices.answer_offer(id, never);
        if changed {
            save_notices(&inner, at);
        }
        changed
    }

    /// The person answered one of his offers; the simulation remembers it.
    pub fn offer_answered(&self, habit: Option<&str>, answer: Answer) {
        let mut inner = self.lock();
        let at = now();
        if inner.pending_offer.as_ref().is_some_and(|offer| habit.is_none_or(|key| key == offer.habit)) {
            inner.pending_offer = None;
        }
        let outputs = inner.sim.offer_answered(habit, answer, at);
        let _ = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        save_mind(&inner);
    }

    /// One observed routine shape finished (D-066): he learns it and may offer a draft.
    pub fn learn_workflow_shape(&self, steps: Vec<WorkflowStep>) {
        let mut inner = self.lock();
        let at = now();
        let outputs = inner.sim.learn_shape(steps, at);
        let _ = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        save_mind(&inner);
    }

    /// The person answered a workflow-draft offer: the card goes, the shape remembers the
    /// answer, and yes or always prepares a draft on the Workflows page (never installed).
    pub fn answer_workflow_offer(&self, notice_key: &str, id: &str, key: &str, answer: Answer) {
        let mut inner = self.lock();
        let at = now();
        if inner.pending_workflow_offer.as_ref().is_some_and(|offer| offer.id == id) {
            inner.pending_workflow_offer = None;
        }
        inner.notices.remove(notice_key);
        let outputs = inner.sim.answer_workflow_offer(key, answer, at);
        let _ = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        save_notices(&inner, at);
        save_mind(&inner);
    }

    /// Drafts prepared from watched routines, waiting on the Workflows page.
    pub fn workflow_drafts(&self) -> Vec<buddy_core::workflow::WorkflowDraft> {
        self.lock().sim.workflow_drafts().to_vec()
    }

    pub fn dismiss_workflow_draft(&self, id: u64) -> bool {
        let mut inner = self.lock();
        let removed = inner.sim.dismiss_workflow_draft(id);
        if removed {
            save_mind(&inner);
        }
        removed
    }

    /// Takes a standing offer (the person already said "always"): the loop runs it without a card.
    pub fn take_standing_offer(&self) -> Option<(String, String)> {
        let mut inner = self.lock();
        let at = now();
        if inner.sim.settings.privacy_mode || !inner.sim.settings.senses.desktop {
            return None;
        }
        if !inner.pending_offer.as_ref().is_some_and(|offer| offer.standing) {
            return None;
        }
        if inner.pending_offer.as_ref().is_some_and(|offer| at >= offer.expires_at) {
            drop_pending_offer(&mut inner, at);
            refresh_notices(&mut inner, at);
            return None;
        }
        let offer = inner.pending_offer.take()?;
        refresh_notices(&mut inner, at);
        Some((offer.habit, offer.app))
    }

    pub fn permissions(&self) -> Permissions {
        self.lock().permissions.clone()
    }

    pub fn save_permissions(&self, permissions: &Permissions) -> Result<()> {
        let mut inner = self.lock();
        inner.permissions = permissions.clone();
        inner.store.save("permissions", permissions, now() as i64)
    }

    /// Every habit with a standing "always" or "never".
    pub fn habit_answers(&self) -> Vec<HabitAnswer> {
        self.lock().sim.habit_answers()
    }

    /// Every habit he has noticed, with the person's answers, for the About page.
    pub fn learned_habits(&self) -> Vec<LearnedHabit> {
        self.lock().sim.learned_habits()
    }

    /// His age in whole days and the shared counts the About page shows.
    pub fn together(&self) -> Together {
        let inner = self.lock();
        let born = inner.sim.identity.born_at as f64;
        Together {
            days: ((now() - born) / 86_400.0).max(0.0).floor(),
            sessions: inner.sim.life.sessions,
            pets: inner.sim.life.pets,
            name_calls: inner.sim.life.name_calls,
        }
    }

    /// Takes a standing answer back and saves the mind.
    pub fn clear_habit_answer(&self, key: &str) -> bool {
        let mut inner = self.lock();
        let changed = inner.sim.clear_habit_answer(key);
        if changed {
            save_mind(&inner);
            if let Err(e) = inner.store.journal(now() as i64, "habit_answer_revoked", &json!({ "key": key })) {
                warning!("could not journal the revoked answer: {e:#}");
            }
        }
        changed
    }

    /// Takes one coarse, content-free desktop signal step into the simulation (OQ-32). The
    /// simulation applies its sense and privacy gates; learned shapes and counts persist with
    /// the mind, while the live sequence stays in memory only.
    pub(crate) fn observe_signal(&self, step: CoarseStep) -> Vec<RendererEvent> {
        self.observe_signal_at(step, now())
    }

    fn observe_signal_at(&self, step: CoarseStep, at: f64) -> Vec<RendererEvent> {
        let mut inner = self.lock();
        let before = inner.sim.tracked_signals();
        let outputs = inner.sim.observe_signal(step, at);
        let learned = !outputs.is_empty();
        let grew = inner.sim.tracked_signals() != before;
        let events = absorb(&mut inner, outputs, at);
        if learned {
            refresh_notices(&mut inner, at);
        }
        if learned || grew {
            save_mind(&inner);
        }
        events
    }

    /// Forgets the live signal sequence now; called when privacy or a sense switch turns off.
    /// Learned shapes and standing answers stay.
    pub(crate) fn pause_signals(&self) {
        self.lock().sim.pause_signals();
    }

    /// Every content-free shape he has noticed, for the Senses page.
    pub fn signal_learned(&self) -> Vec<LearnedShape> {
        self.lock().sim.signal_learned()
    }

    /// Every shape with a standing answer or "never".
    pub fn signal_answers(&self) -> Vec<SignalAnswer> {
        self.lock().sim.signal_answers()
    }

    /// Whether a standing yes lets the shell run this shape without a card. Unsafe shapes
    /// always ask; the skill policy remains final.
    pub fn signal_may_auto_run(&self, key: &str) -> bool {
        self.lock().sim.signal_may_auto_run(key)
    }

    /// Records the person's answer about a learned signal shape and saves the mind. True when
    /// the shape existed.
    pub fn answer_signal(&self, key: &str, answer: Answer) -> bool {
        let mut inner = self.lock();
        if !inner.sim.signal_shape_exists(key) {
            return false;
        }
        let at = now();
        let outputs = inner.sim.answer_signal(key, answer, at);
        let _ = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        save_mind(&inner);
        true
    }

    /// Takes a standing signal answer back and saves the mind.
    pub fn revoke_signal_answer(&self, key: &str) -> bool {
        let mut inner = self.lock();
        let changed = inner.sim.revoke_signal_answer(key);
        if changed {
            save_mind(&inner);
            if let Err(e) = inner.store.journal(now() as i64, "signal_answer_revoked", &json!({ "key": key })) {
                warning!("could not journal the revoked signal answer: {e:#}");
            }
        }
        changed
    }

    #[cfg(test)]
    pub(crate) fn observe_signal_at_for_test(&self, step: CoarseStep, at: f64) -> Vec<RendererEvent> {
        self.observe_signal_at(step, at)
    }

    #[cfg(test)]
    pub(crate) fn tracked_signals_for_test(&self) -> usize {
        self.lock().sim.tracked_signals()
    }

    /// Records that a skill ran, and whether it worked. Never its arguments or output.
    pub fn journal_skill(&self, skill: &str, ok: bool) {
        if let Err(e) = self.lock().store.journal(now() as i64, "skill_ran", &json!({ "skill": skill, "ok": ok })) {
            warning!("could not journal a skill run: {e:#}");
        }
    }

    #[cfg(test)]
    pub fn set_needs_for_test(&self, needs: buddy_core::needs::Needs) {
        let mut inner = self.lock();
        inner.sim.needs = needs;
        refresh_notices(&mut inner, now());
    }

    #[cfg(test)]
    pub fn apply_for_test(&self, command: Command) -> LifeStatus {
        {
            let mut inner = self.lock();
            let at = now();
            let outputs = inner.sim.apply(command, at);
            let _ = absorb(&mut inner, outputs, at);
            refresh_notices(&mut inner, at);
        }
        self.status()
    }

    /// Takes one focused-application sample from the desktop sense into the simulation.
    pub(crate) fn sense_focus(&self, app: &str) -> Vec<RendererEvent> {
        self.sense_focus_at(app, now())
    }

    /// Takes the focused window's full-screen state from the desktop sense into the simulation.
    /// While privacy is on or the sense is off nothing changes (FR-SENSE-8).
    pub(crate) fn sense_fullscreen(&self, on: bool) -> Vec<RendererEvent> {
        let mut inner = self.lock();
        if inner.sim.settings.privacy_mode || !inner.sim.settings.senses.desktop {
            return Vec::new();
        }
        let at = now();
        let outputs = inner.sim.sense(Stimulus::Fullscreen(on), at);
        absorb(&mut inner, outputs, at)
    }

    /// Takes one movement-only camera presence reading into the simulation. Privacy mode or
    /// the camera sense off never takes the reading (FR-SENSE-7).
    pub(crate) fn sense_presence(&self, here: bool) -> Vec<RendererEvent> {
        let mut inner = self.lock();
        if inner.sim.settings.privacy_mode || !inner.sim.settings.senses.camera {
            return Vec::new();
        }
        let at = now();
        let outputs = inner.sim.sense(Stimulus::Presence(here), at);
        let changed = !outputs.is_empty();
        let events = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        if changed {
            save_mind(&inner);
        }
        events
    }

    /// Takes one reading of the system sense into the simulation. The simulation applies its
    /// own sense and privacy gates; nothing is read while they are off (FR-SENSE-8).
    pub(crate) fn sense_system(&self, stimuli: Vec<Stimulus>) -> Vec<RendererEvent> {
        if stimuli.is_empty() {
            return Vec::new();
        }
        let mut inner = self.lock();
        if inner.sim.settings.privacy_mode || !inner.sim.settings.senses.system {
            return Vec::new();
        }
        let at = now();
        let mut outputs = Vec::new();
        for stimulus in stimuli {
            outputs.extend(inner.sim.sense(stimulus, at));
        }
        let changed = !outputs.is_empty();
        let events = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        if changed {
            save_mind(&inner);
        }
        events
    }

    /// Takes one automatic screen glance summary into the simulation (FR-SENSE-3). The glance
    /// needs both the screen and glances senses and privacy off; the summary is memory-only.
    pub(crate) fn sense_glance(&self, summary: &str) -> Vec<RendererEvent> {
        let summary: String = summary.trim().chars().take(500).collect();
        if summary.is_empty() {
            return Vec::new();
        }
        let mut inner = self.lock();
        let settings = &inner.sim.settings;
        if settings.privacy_mode || !settings.senses.screen || !settings.senses.glances {
            return Vec::new();
        }
        let at = now();
        let outputs = inner.sim.sense(Stimulus::Glimpse { summary }, at);
        let changed = !outputs.is_empty();
        let events = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        if changed {
            save_mind(&inner);
        }
        events
    }

    /// The fresh screen-glance summary, if any (five minutes at most).
    pub fn last_glance(&self) -> Option<String> {
        self.lock().sim.last_glance(now())
    }

    /// Takes one debounced typing report into the simulation's memory-only context note
    /// (FR-SENSE-6). Nothing is taken while privacy is on or the context or desktop sense is
    /// off; the simulation repeats the same gate.
    pub(crate) fn sense_typing(&self, app: &str, kind: &str, words: u32, chars: u32) -> Vec<RendererEvent> {
        let mut inner = self.lock();
        let settings = &inner.sim.settings;
        if settings.privacy_mode || !settings.senses.context || !settings.senses.desktop {
            return Vec::new();
        }
        let at = now();
        let outputs = inner.sim.sense(Stimulus::Typing { app: app.to_string(), kind: kind.to_string(), words, chars }, at);
        let changed = !outputs.is_empty();
        let events = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        if changed {
            save_mind(&inner);
        }
        events
    }

    /// The memory-only context note while fresh (two minutes at most).
    pub fn last_context(&self) -> Option<buddy_core::perception::ContextReport> {
        self.lock().sim.last_context(now())
    }

    /// Forgets the in-memory context note and screen glance; the panel's Clear button and
    /// privacy mode both call this.
    pub fn clear_observations(&self) {
        self.lock().sim.clear_observations();
    }

    /// Forgets only the typing context note (when its sense or the desktop sense turns off).
    pub fn clear_context_note(&self) {
        self.lock().sim.clear_context_note();
    }

    fn sense_focus_at(&self, app: &str, at: f64) -> Vec<RendererEvent> {
        let mut inner = self.lock();
        let outputs = inner.sim.sense(Stimulus::Focus { app: app.to_string() }, at);
        let changed = !outputs.is_empty();
        let events = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, at);
        if changed {
            save_mind(&inner);
        }
        events
    }

    #[cfg(test)]
    pub(crate) fn sense_focus_for_test(&self, app: &str, at: f64) -> Vec<RendererEvent> {
        self.sense_focus_at(app, at)
    }

    #[cfg(test)]
    pub(crate) fn tracked_patterns_for_test(&self) -> usize {
        self.lock().sim.tracked_patterns()
    }

    #[cfg(test)]
    pub(crate) fn learn_shape_at_for_test(&self, steps: Vec<WorkflowStep>, at: f64) {
        let mut inner = self.lock();
        let outputs = inner.sim.learn_shape(steps, at);
        let _ = absorb(&mut inner, outputs, at);
        refresh_notices(&mut inner, now());
        save_mind(&inner);
    }

    #[cfg(test)]
    pub(crate) fn push_output_for_test(&self, output: Output) {
        let mut inner = self.lock();
        let at = now();
        let _ = absorb(&mut inner, vec![output], at);
        refresh_notices(&mut inner, at);
    }

    #[cfg(test)]
    pub(crate) fn expire_offer_for_test(&self) {
        let mut inner = self.lock();
        let at = now();
        if let Some(offer) = inner.pending_offer.as_mut() {
            offer.expires_at = at - 1.0;
        }
        refresh_notices(&mut inner, at);
    }

    #[cfg(test)]
    pub(crate) fn backdate_pending_offer_for_test(&self) {
        let mut inner = self.lock();
        let at = now();
        if let Some(offer) = inner.pending_offer.as_mut() {
            offer.expires_at = at - 1.0;
        }
    }

    /// The simulation's settings as they stand. A copy, so no lock outlives the call.
    pub fn settings(&self) -> Settings {
        self.lock().sim.settings.clone()
    }

    /// Changes one or more settings and saves them at once, so the panel's next read and the
    /// shell's sense supervisor agree with what the simulation holds. The change is applied
    /// under the life lock; a save failure is returned for the caller to report.
    pub fn update_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<Settings> {
        let mut inner = self.lock();
        let (privacy, desktop, accessibility) =
            (inner.sim.settings.privacy_mode, inner.sim.settings.senses.desktop, inner.sim.settings.senses.accessibility);
        change(&mut inner.sim.settings);
        let after = &inner.sim.settings;
        if (!privacy && after.privacy_mode) || (desktop && !after.senses.desktop) || (accessibility && !after.senses.accessibility) {
            inner.sim.pause_signals();
        }
        inner.store.save("settings", &inner.sim.settings, now() as i64)?;
        Ok(inner.sim.settings.clone())
    }

    /// Applies a command from the panel or tray, journals what it produced, and returns the
    /// new status.
    pub fn apply(&self, app: &AppHandle, command: Command) -> LifeStatus {
        let events = {
            let mut inner = self.lock();
            let at = now();
            let outputs = inner.sim.apply(command, at);
            let events = absorb(&mut inner, outputs, at);
            refresh_notices(&mut inner, at);
            events
        };
        let status = self.status();
        // State first, then the events it explains (a park return or a recall is not dropped
        // by an overlay that still thinks he is away).
        let _ = app.emit("buddy-state", &status.state);
        emit_all(app, events);
        status
    }

    pub fn set_walk_width(&self, walk_px: f64) {
        let mut inner = self.lock();
        let at = now();
        let outputs = inner.sim.apply(Command::SetScreen { walk_px }, at);
        let _ = absorb(&mut inner, outputs, at);
    }

    /// Records something that happened outside the simulation (for example, a model's use).
    pub fn journal(&self, kind: &str, data: &serde_json::Value) {
        if let Err(e) = self.lock().store.journal(now() as i64, kind, data) {
            warning!("could not journal {kind}: {e:#}");
        }
    }

    pub fn language(&self) -> Option<String> {
        self.lock().store.load::<String>("ui_language").ok().flatten()
    }

    pub fn set_language(&self, language: &str) -> Result<()> {
        self.lock().store.save("ui_language", &language, now() as i64)
    }

    /// The mind as the panel reads it: a copy of the training under the lock, so no guard
    /// outlives the call and the simulation keeps ticking.
    pub fn training(&self) -> Training {
        self.lock().sim.training.clone()
    }

    /// The user told him outright what a cue means. Saved at once, so the panel's next read
    /// agrees with what the simulation holds.
    pub fn teach(&self, cue: &str, trick: &str) {
        let mut inner = self.lock();
        inner.sim.training.teach(cue, trick);
        save_mind(&inner);
    }

    /// Forgets everything about a cue. True when there was something to forget.
    pub fn forget(&self, cue: &str) -> bool {
        let mut inner = self.lock();
        let forgotten = inner.sim.training.forget(cue);
        save_mind(&inner);
        forgotten
    }

    /// Something was said to him: the simulation acts, every output is recorded (the
    /// journal, the memory) and the mind is saved. The outputs are returned so a command can
    /// report what changed; the renderer-only ones (a look, a sound) reach the overlay through
    /// the attached app handle (D-070).
    pub fn hear(&self, heard: Heard) -> Vec<Output> {
        let (seen, events) = {
            let mut inner = self.lock();
            let at = now();
            let outputs = inner.sim.hear(heard, at);
            let seen = outputs.clone();
            let events = absorb(&mut inner, outputs, at);
            if let Err(e) = persist(&inner, at) {
                warning!("could not save what he understood: {e:#}");
            }
            (seen, events)
        };
        self.emit_events(events);
        seen
    }

    /// A task he did for the person on the computer finished (D-070): success looks at them,
    /// a failed action gets a small ear-drop look. The renderer events go to the overlay.
    pub fn task_done(&self, worked: bool) {
        let events = {
            let mut inner = self.lock();
            let at = now();
            let outputs = inner.sim.task_done(worked, at);
            absorb(&mut inner, outputs, at)
        };
        self.emit_events(events);
    }

    /// Keeps something the person asked him to remember. The simulation takes it to heart and
    /// the store keeps the words (through hearing it, the one writer of a memory); the stored
    /// row comes back, or `None` when it did not land.
    pub fn remember(&self, text: &str) -> Result<Option<serde_json::Value>> {
        let _ = self.hear(Heard::Remember(text.to_string()));
        let rows = self.memories()?;
        Ok(rows.into_iter().rev().find(|row| row.get("text").and_then(serde_json::Value::as_str) == Some(text)))
    }

    /// The store's own reads for the panel. Each answers a copy under the lock.
    pub fn memories(&self) -> Result<Vec<serde_json::Value>> {
        self.lock().store.memories()
    }

    pub fn forget_memory(&self, id: i64) -> Result<bool> {
        self.lock().store.forget_memory(id)
    }

    pub fn recent_journal(&self, limit: usize) -> Result<Vec<serde_json::Value>> {
        self.lock().store.recent_journal(limit)
    }

    /// Starts recording the applications the person switches through for a workflow.
    pub fn start_workflow_recording(&self, name: &str, start_app: Option<&str>) -> Result<()> {
        let mut inner = self.lock();
        inner.sim.start_workflow_recording_from(name.to_string(), start_app.map(str::to_string), now())
    }

    /// Stops recording and saves the routine (at least two settled applications).
    pub fn stop_workflow_recording(&self) -> Result<Workflow> {
        let mut inner = self.lock();
        let workflow = inner.sim.stop_workflow_recording(now())?;
        persist(&inner, now())?;
        Ok(workflow)
    }

    pub fn cancel_workflow_recording(&self) -> bool {
        self.lock().sim.cancel_workflow_recording()
    }

    pub fn recording_progress(&self) -> Option<(String, usize)> {
        self.lock().sim.recording_progress()
    }

    pub fn workflows(&self) -> Vec<Workflow> {
        self.lock().sim.workflows().to_vec()
    }

    pub fn workflow(&self, id: u64) -> Option<Workflow> {
        self.lock().sim.workflow(id)
    }

    /// Saves a typed step routine (open-app and manual steps). Validation is the caller's; the
    /// core still trims and bounds every step.
    pub fn record_workflow_steps(&self, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow> {
        let mut inner = self.lock();
        let workflow = inner.sim.record_workflow_steps(name, steps, now())?;
        persist(&inner, now())?;
        Ok(workflow)
    }

    /// Edits a routine's name and steps, keeping its id, creation time and replay history.
    pub fn update_workflow_steps(&self, id: u64, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow> {
        let mut inner = self.lock();
        let workflow = inner.sim.update_workflow_steps(id, name, steps)?;
        persist(&inner, now())?;
        Ok(workflow)
    }

    pub fn delete_workflow(&self, id: u64) -> Result<bool> {
        let mut inner = self.lock();
        let removed = inner.sim.delete_workflow(id);
        if removed {
            persist(&inner, now())?;
        }
        Ok(removed)
    }

    pub fn workflow_outcome(&self, id: u64, ok: bool, error: Option<String>) {
        let mut inner = self.lock();
        inner.sim.workflow_outcome(id, ok, error, now());
        if let Err(error) = persist(&inner, now()) {
            warning!("could not save the workflow outcome: {error:#}");
        }
    }

    /// The person's own skills, newest first (FR-SKILL-12). Kept as one state document, so the
    /// export carries them and nothing here reaches the network or the marketplace.
    pub fn private_skills(&self) -> Result<Vec<crate::skills::PrivateSkill>> {
        Ok(self.lock().store.load::<Vec<crate::skills::PrivateSkill>>("private_skills")?.unwrap_or_default())
    }

    /// Creates (no id) or updates one private skill. `None` when the id no longer exists.
    pub fn save_private_skill(&self, id: Option<i64>, title: &str, description: &str, body: &str) -> Result<Option<crate::skills::PrivateSkill>> {
        let inner = self.lock();
        let mut rows: Vec<crate::skills::PrivateSkill> = inner.store.load("private_skills")?.unwrap_or_default();
        let at = now() as i64;
        let saved = match id {
            Some(id) => {
                let Some(row) = rows.iter_mut().find(|row| row.id == id) else { return Ok(None) };
                row.title = title.to_string();
                row.description = description.to_string();
                row.body = body.to_string();
                row.updated_at = at.max(row.created_at);
                row.clone()
            }
            None => {
                let id = rows.iter().map(|row| row.id).max().unwrap_or(0) + 1;
                let row = crate::skills::PrivateSkill {
                    id,
                    title: title.to_string(),
                    description: description.to_string(),
                    body: body.to_string(),
                    created_at: at,
                    updated_at: at,
                };
                rows.push(row.clone());
                row
            }
        };
        inner.store.save("private_skills", &rows, at)?;
        Ok(Some(saved))
    }

    /// Deletes one private skill. True if there was one.
    pub fn delete_private_skill(&self, id: i64) -> Result<bool> {
        let inner = self.lock();
        let mut rows: Vec<crate::skills::PrivateSkill> = inner.store.load("private_skills")?.unwrap_or_default();
        let before = rows.len();
        rows.retain(|row| row.id != id);
        if rows.len() == before {
            return Ok(false);
        }
        inner.store.save("private_skills", &rows, now() as i64)?;
        Ok(true)
    }

    /// The local spending ceiling (D-068). A missing or unreadable document means no ceiling:
    /// the server still owns the balance, and a broken courtesy setting must not block chat.
    pub fn spending_ceiling(&self) -> crate::spending::SpendingCeiling {
        let inner = self.lock();
        match inner.store.load::<crate::spending::SpendingCeiling>("spending") {
            Ok(Some(ceiling)) => ceiling,
            Ok(None) => crate::spending::SpendingCeiling::default(),
            Err(error) => {
                warning!("the spending ceiling could not be read ({error:#}); using no ceiling");
                crate::spending::SpendingCeiling::default()
            }
        }
    }

    /// Saves the spending ceiling as one state document, so the export carries it and every
    /// command reads the same value.
    pub fn set_spending_ceiling(&self, ceiling: &crate::spending::SpendingCeiling) -> Result<()> {
        let inner = self.lock();
        inner.store.save("spending", ceiling, now() as i64)
    }

    /// The reflection document (D-063): whether the nightly run is on, the chosen local model
    /// and the notes. One state document, so the export carries it and nothing here reaches
    /// the network or a model.
    pub fn reflection(&self) -> Result<Reflection> {
        let inner = self.lock();
        Ok(inner.store.load::<Reflection>("reflection")?.unwrap_or_default())
    }

    /// The reflection document with stale notes expired and saved when one was removed.
    pub fn reflection_with_expiry(&self, now: f64) -> Result<Reflection> {
        let inner = self.lock();
        let mut reflection: Reflection = inner.store.load("reflection")?.unwrap_or_default();
        if reflection.expire(now) > 0 {
            inner.store.save("reflection", &reflection, now as i64)?;
        }
        Ok(reflection)
    }

    /// Loads, changes and saves the reflection document under the lock, so two commands
    /// never overwrite each other's edit.
    pub fn update_reflection(&self, change: impl FnOnce(&mut Reflection)) -> Result<Reflection> {
        let inner = self.lock();
        let mut reflection: Reflection = inner.store.load("reflection")?.unwrap_or_default();
        change(&mut reflection);
        inner.store.save("reflection", &reflection, now() as i64)?;
        Ok(reflection)
    }

    /// The store's own export document (D-040): his state, his memories and his journal.
    pub fn export(&self, now: i64) -> Result<serde_json::Value> {
        self.lock().store.export(now)
    }

    /// Runs the loop on its own thread until [`Life::shut_down`].
    pub fn spawn(self: &Arc<Self>, app: AppHandle) {
        let life = Arc::clone(self);
        std::thread::Builder::new()
            .name("life".into())
            .spawn(move || {
                while !life.stop.load(Ordering::Relaxed) {
                    let (state, events, moving) = life.tick();
                    // The state goes out before the one-off events: an overlay deciding
                    // whether to accept a look or a sound reads the newest state (D-067).
                    if let Some(state) = state {
                        let _ = app.emit("buddy-state", state);
                    }
                    emit_all(&app, events);
                    std::thread::sleep(if moving { TICK_MOVING } else { TICK_RESTING });
                }
            })
            .expect("spawning the life thread");
    }

    fn tick(&self) -> (Option<StateMsg>, Vec<RendererEvent>, bool) {
        let mut inner = self.lock();
        let at = now();
        let outputs = inner.sim.tick(at, local_hour());
        let events = absorb(&mut inner, outputs, at);
        if inner.pending_offer.is_some() || inner.welcome_back_once || inner.last_notices.elapsed() >= NOTICE_EVERY {
            refresh_notices(&mut inner, at);
            inner.last_notices = Instant::now();
        }
        let moving = inner.sim.is_moving();
        let state = inner.sim.snapshot(at);
        let park_changed = inner.last_state.as_ref().is_some_and(|last| last.at_park != state.at_park);
        let push = inner.last_state.as_ref() != Some(&state) && (moving || park_changed || inner.last_push.elapsed() >= TICK_RESTING);
        let pushed = if push {
            inner.last_state = Some(state.clone());
            inner.last_push = Instant::now();
            Some(state)
        } else {
            None
        };
        if inner.last_save.elapsed() >= SAVE_EVERY {
            if let Err(e) = persist(&inner, at) {
                warning!("save failed: {e:#}");
            }
            inner.last_save = Instant::now();
        }
        (pushed, events, moving)
    }

    /// Stops the loop and saves for the last time. Safe to call more than once.
    pub fn shut_down(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = self.lock();
        let end = now();
        let _ = inner.store.journal(end as i64, "session_end", &json!({ "secs": end - inner.started }));
        if let Err(e) = persist(&inner, end) {
            warning!("final save failed: {e:#}");
        }
        info!("life saved and stopped");
    }
}

/// The last change's way back is kept in the store beside his other documents, so closing the
/// app no longer loses it. It never enters an export (the store excludes the document).
impl crate::skills::UndoArchive for Life {
    fn load(&self) -> Option<crate::skills::Undo> {
        let inner = self.lock();
        match inner.store.load::<Option<crate::skills::Undo>>("skills_undo") {
            Ok(value) => value.flatten(),
            Err(error) => {
                warning!("the last undo could not be read ({error:#}); starting without one");
                None
            }
        }
    }

    fn save(&self, undo: Option<&crate::skills::Undo>) {
        let inner = self.lock();
        if let Err(error) = inner.store.save("skills_undo", &undo, now() as i64) {
            warning!("could not save the last undo: {error:#}");
        }
    }
}

fn persist(inner: &Inner, at: f64) -> Result<()> {
    let t = at as i64;
    inner.store.save("identity", &inner.sim.identity, t)?;
    inner.store.save("life", &inner.sim.life, t)?;
    inner.store.save("settings", &inner.sim.settings, t)?;
    inner.store.save("body", &inner.sim.body(), t)?;
    inner.store.save("mind", &inner.sim.mind(), t)?;
    inner.store.save("permissions", &inner.permissions, t)?;
    inner.store.save("notices", &inner.notices, t)?;
    inner.store.backup_daily(t)?;
    Ok(())
}

/// Reads the simulation into the board. The one-shot welcome-back flag is spent here.
fn refresh_notices(inner: &mut Inner, at: f64) {
    if inner.pending_offer.as_ref().is_some_and(|offer| at >= offer.expires_at) {
        drop_pending_offer(inner, at);
    }
    if inner.pending_workflow_offer.as_ref().is_some_and(|offer| at >= offer.expires_at) {
        drop_pending_workflow_offer(inner, at);
    }
    let workflow_offer = inner.pending_workflow_offer.as_ref().map(|offer| {
        let evidence = inner.sim.shape_observation(&offer.key).map_or(Observation::default(), |(times, days, accepted, declined)| Observation {
            times,
            days,
            accepted,
            declined,
        });
        WorkflowOfferInput { id: offer.id.clone(), shape: offer.key.clone(), steps: offer.steps.clone(), evidence }
    });
    let offer =
        inner.pending_offer.as_ref().filter(|offer| !offer.standing).map(|offer| {
            let evidence = inner
                .sim
                .habit_observation(&offer.habit)
                .map_or(Observation::default(), |(times, days, accepted, declined)| Observation { times, days, accepted, declined });
            OfferInput { id: offer.id.clone(), habit: offer.habit.clone(), app: offer.app.clone(), his_idea: true, evidence }
        });
    let state = inner.sim.snapshot(at);
    let mind = inner.sim.mind();
    let input = NoticeInput {
        needs: mind.needs,
        activity: state.activity,
        user_here: state.user_here,
        quiet: state.quiet,
        food_out: mind.food_out,
        water_out: mind.water_out,
        welcome_back: std::mem::take(&mut inner.welcome_back_once),
        offer,
        workflow_offer,
    };
    if inner.notices.update(&input, at) {
        save_notices(inner, at);
    }
}

/// An unanswered offer went away (lapse, clear all, or its card was removed): the simulation
/// records it as ignored and the pending offer is dropped.
fn drop_pending_offer(inner: &mut Inner, at: f64) {
    if let Some(offer) = inner.pending_offer.take() {
        let outputs = inner.sim.offer_answered(Some(&offer.habit), Answer::Ignored, at);
        let _ = absorb(inner, outputs, at);
    }
}

/// An unanswered workflow-draft offer went away (lapse or clear all): the shape records the
/// ignored answer, and no draft is prepared.
fn drop_pending_workflow_offer(inner: &mut Inner, at: f64) {
    if let Some(offer) = inner.pending_workflow_offer.take() {
        let outputs = inner.sim.answer_workflow_offer(&offer.key, Answer::Ignored, at);
        let _ = absorb(inner, outputs, at);
    }
}

fn save_notices(inner: &Inner, at: f64) {
    if let Err(e) = inner.store.save("notices", &inner.notices, at as i64) {
        warning!("could not save the notices: {e:#}");
    }
}

/// Saves after a mind change that did not come from a tick. A failure is logged: the panel's
/// answer still shows the change, and the next save tries again.
fn save_mind(inner: &Inner) {
    if let Err(e) = persist(inner, now()) {
        warning!("could not save the mind: {e:#}");
    }
}

fn absorb(inner: &mut Inner, outputs: Vec<Output>, at: f64) -> Vec<RendererEvent> {
    let mut events = Vec::new();
    for output in outputs {
        let stored = match output {
            Output::Journal(entry) => {
                // A long absence during a running app earns the same one welcome-back digest
                // as a relaunch after one (D-065). A short absence does not.
                if entry.kind == "user_back"
                    && entry.data.get("away_secs").and_then(serde_json::Value::as_f64).is_some_and(|secs| secs >= WELCOME_BACK_AFTER as f64)
                {
                    inner.welcome_back_once = true;
                }
                inner.store.journal(at as i64, entry.kind, &entry.data)
            }
            Output::Behaved(record) => inner.store.log_behaviour(&record),
            Output::Remember(text) => inner.store.remember(at as i64, &text, buddy_core::language::language(&text), "told").map(|_| ()),
            Output::Vocalize { kind, intensity } => {
                events.push(RendererEvent { name: "vocalize", args: json!({ "kind": kind, "intensity": intensity }) });
                Ok(())
            }
            Output::Look { at: target, secs } => {
                events.push(RendererEvent { name: "look", args: json!({ "at": target, "secs": secs }) });
                Ok(())
            }
            Output::Offer { habit, app, standing } => {
                let id = format!("{:.0}", at * 1000.0);
                inner.pending_offer = Some(PendingOffer { id, habit: habit.clone(), app: app.clone(), standing, expires_at: at + OFFER_LAPSE_SECS });
                inner.store.journal(at as i64, "offer_made", &json!({ "habit": habit, "app": app }))
            }
            Output::WorkflowOffer { key, steps } => {
                let id = format!("{:.0}", at * 1000.0);
                let count = steps.len();
                inner.pending_workflow_offer = Some(PendingWorkflowOffer { id, key: key.clone(), steps, expires_at: at + OFFER_LAPSE_SECS });
                inner.store.journal(at as i64, "workflow_offer_made", &json!({ "steps": count }))
            }
        };
        if let Err(e) = stored {
            warning!("could not record an output: {e:#}");
        }
    }
    events
}

/// Tells the overlay to show (or clear, for `secs <= 0`) the pet-to-talk listening cue and
/// turns his gaze to the person for the same time (D-064). Never a sound, never focus.
pub(crate) fn pet_talk_listening(app: &AppHandle, secs: f64) {
    let events = if secs > 0.0 {
        vec![
            RendererEvent { name: "look", args: json!({ "at": "you", "secs": secs }) },
            RendererEvent { name: "listen", args: json!({ "secs": secs }) },
        ]
    } else {
        vec![RendererEvent { name: "listen", args: json!({ "secs": 0.0 }) }]
    };
    emit_all(app, events);
}

pub(crate) fn emit_all(app: &AppHandle, events: Vec<RendererEvent>) {
    for event in events {
        let _ = app.emit("buddy-event", event);
    }
}

/// The panel's named actions, mapped to simulation commands.
pub fn command_for(action: &str) -> Result<Command, CmdError> {
    Ok(match action {
        "pet" => Command::Pet,
        "praise" => Command::Praise,
        "feed" => Command::Feed,
        "water" => Command::Water,
        "play" => Command::Play,
        "sleep" => Command::Sleep,
        "wake" => Command::Wake,
        "show" => Command::Show,
        "hide" => Command::Hide { minutes: None },
        "quiet_on" => Command::Quiet(true),
        "quiet_off" => Command::Quiet(false),
        "privacy_on" => Command::Privacy(true),
        "privacy_off" => Command::Privacy(false),
        _ => return Err(CmdError::new("internal")),
    })
}

/// A name he answers to: trimmed, 1–40 characters, no control characters.
pub fn clean_name(name: &str) -> Result<String, CmdError> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    let count = name.chars().count();
    if count == 0 || count > 40 {
        return Err(CmdError::new("bad_name"));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::notices::NoticeKind;

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(clean_name("  پشمک  ").unwrap(), "پشمک");
        assert_eq!(clean_name("Rex\u{0007}").unwrap(), "Rex");
        assert!(clean_name("   ").is_err());
        assert!(clean_name(&"x".repeat(41)).is_err());
        assert_eq!(clean_name(&"ی".repeat(40)).unwrap().chars().count(), 40, "counted in characters, not bytes");
    }

    #[test]
    fn unknown_actions_are_refused() {
        assert!(command_for("pet").is_ok());
        assert!(command_for("delete_everything").is_err());
    }

    #[test]
    fn a_new_life_is_born_persisted_and_reopened() {
        let dir = std::env::temp_dir().join(format!("gr-life-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let first = Life::open(&db, dir.display().to_string()).unwrap();
        let born = first.status().state.age_days;
        first.shut_down();
        drop(first);
        let second = Life::open(&db, dir.display().to_string()).unwrap();
        assert!(second.status().state.age_days >= born, "the same dog, not a new one");
        second.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // D-039: the setting is persisted with the rest of his settings and reaches both the
    // launch decision (through `settings`) and the panel (through `status`).
    #[test]
    fn a_fullscreen_app_ducks_him_and_leaving_it_brings_him_back() {
        let dir = std::env::temp_dir().join(format!("gr-life-fullscreen-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        assert!(!life.status().state.ducked);
        life.sense_fullscreen(true);
        assert!(life.status().state.ducked, "he steps aside for a full-screen app");
        life.sense_fullscreen(false);
        assert!(!life.status().state.ducked, "and returns when it closes");
        life.update_settings(|s| s.privacy_mode = true).unwrap();
        life.sense_fullscreen(true);
        assert!(!life.status().state.ducked, "privacy mode never takes the reading");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn camera_presence_reaches_the_simulation_only_when_the_camera_sense_is_on() {
        let dir = std::env::temp_dir().join(format!("gr-life-presence-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        assert!(life.status().state.user_here);
        // The camera sense is off by default: a presence reading is ignored.
        life.update_settings(|s| s.senses.camera = false).unwrap();
        life.sense_presence(false);
        assert!(life.status().state.user_here);
        life.update_settings(|s| s.senses.camera = true).unwrap();
        // A quiet keyboard alone looks like an empty room; the camera confirms it.
        life.sense_system(vec![Stimulus::UserIdle(90.0)]);
        life.sense_presence(false);
        assert!(!life.status().state.user_here, "no movement for a while means nobody is in front of the camera");
        life.sense_presence(true);
        assert!(life.status().state.user_here, "movement brings him back");
        life.update_settings(|s| s.privacy_mode = true).unwrap();
        life.sense_presence(false);
        assert!(life.status().state.user_here, "privacy never takes the camera reading");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_desktop_dog_setting_is_read_back_from_the_saved_settings() {
        let dir = std::env::temp_dir().join(format!("gr-life-dog-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        {
            let store = Store::open(&db).unwrap();
            store.save("settings", &Settings { show_desktop_dog: true, ..Settings::default() }, 0).unwrap();
        }
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        assert!(life.settings().show_desktop_dog, "the launch decision reads the saved setting");
        assert!(life.status().show_desktop_dog, "the panel is told the same thing");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The design's promise for an unreadable notices document: an empty board and one plain
    // error card, never a silent loss and never a lost dog.
    #[test]
    fn a_corrupt_notices_document_starts_an_empty_board_with_an_error_card() {
        let dir = std::env::temp_dir().join(format!("gr-life-notices-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        {
            let store = Store::open(&db).unwrap();
            // A JSON string is not a board: deserialising it fails, as a damaged file would.
            store.save("notices", &json!("not a board"), 0).unwrap();
        }
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        let (notices, _, _) = life.notices();
        assert!(
            notices.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Error),
            "an error card says the board could not be read: {notices:?}"
        );
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // FR-SENSE-8: the focus path cannot update the pattern record while privacy is on or the
    // desktop sense is off; with both allowed, the same samples reach the pattern engine.
    #[test]
    fn focus_updates_are_gated_by_privacy_and_the_desktop_sense() {
        let dir = std::env::temp_dir().join(format!("gr-life-focus-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        let base = now();
        let routine = ["terminal", "editor", "browser", "terminal"];
        life.apply_for_test(Command::Privacy(true));
        for (i, app) in routine.iter().enumerate() {
            life.sense_focus_for_test(app, base + 3.0 * i as f64);
        }
        assert_eq!(life.tracked_patterns_for_test(), 0, "privacy refuses the focus path");
        life.apply_for_test(Command::Privacy(false));
        life.apply_for_test(Command::Sense { source: "desktop".into(), on: false });
        for (i, app) in routine.iter().enumerate() {
            life.sense_focus_for_test(app, base + 20.0 + 3.0 * i as f64);
        }
        assert_eq!(life.tracked_patterns_for_test(), 0, "the desktop sense off refuses it");
        life.apply_for_test(Command::Sense { source: "desktop".into(), on: true });
        for (i, app) in routine.iter().enumerate() {
            life.sense_focus_for_test(app, base + 40.0 + 3.0 * i as f64);
        }
        assert_eq!(life.tracked_patterns_for_test(), 1, "the focus path reaches the pattern engine");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn offer_life(name: &str) -> (std::path::PathBuf, Life) {
        let dir = std::env::temp_dir().join(format!("gr-life-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let life = Life::open(&dir.join("buddy.db"), dir.display().to_string()).unwrap();
        (dir, life)
    }

    #[test]
    fn an_offer_output_becomes_a_notice_card() {
        let (dir, life) = offer_life("offer-card");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: false });
        let (notices, unread, _) = life.notices();
        let card = notices.iter().find(|notice| notice.kind == buddy_core::notices::NoticeKind::Offer).expect("an offer card");
        assert!(card.key.starts_with("offer-"));
        assert_eq!(card.data["habit"], "terminal > editor > browser");
        assert_eq!(card.data["app"], "browser");
        assert_eq!(card.data["his_idea"], true);
        assert_eq!(unread, 1, "the new card is unread");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offer_lapses_after_ninety_seconds() {
        let (dir, life) = offer_life("offer-lapse");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: false });
        assert!(life.notices().0.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Offer));
        life.expire_offer_for_test();
        let (notices, _, _) = life.notices();
        assert!(notices.iter().all(|notice| notice.kind != buddy_core::notices::NoticeKind::Offer), "the lapsed card is gone");
        assert!(life.take_standing_offer().is_none(), "nothing is waiting after the lapse");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_standing_offer_is_handed_to_the_loop_instead_of_a_card() {
        let (dir, life) = offer_life("offer-standing");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: true });
        assert!(life.notices().0.iter().all(|notice| notice.kind != buddy_core::notices::NoticeKind::Offer), "a standing yes does not ask again");
        assert_eq!(life.take_standing_offer(), Some(("terminal > editor > browser".into(), "browser".into())));
        assert_eq!(life.take_standing_offer(), None, "taken once");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_notices_clears_a_waiting_offer() {
        let (dir, life) = offer_life("offer-clear");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: false });
        assert!(life.notices().0.iter().any(|notice| notice.kind == buddy_core::notices::NoticeKind::Offer));
        life.notice_clear();
        assert!(
            life.notices().0.iter().all(|notice| notice.kind != buddy_core::notices::NoticeKind::Offer),
            "clear all does not bring a cleared offer back"
        );
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_standing_offer_is_not_taken_after_it_lapses_or_in_privacy() {
        let (dir, life) = offer_life("offer-standing-expiry");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: true });
        life.backdate_pending_offer_for_test();
        assert_eq!(life.take_standing_offer(), None, "a lapsed standing offer is ignored");
        let journal = life.recent_journal(20).unwrap();
        assert!(
            journal.iter().any(|row| row["kind"] == "offer_answered" && row["data"]["answer"] == "ignored"),
            "the lapse is journaled as ignored: {journal:?}"
        );
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, life) = offer_life("offer-standing-privacy");
        life.push_output_for_test(Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: true });
        life.apply_for_test(Command::Privacy(true));
        assert_eq!(life.take_standing_offer(), None, "privacy mode blocks a standing offer");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn the_tick_spends_the_welcome_back_flag_and_adds_the_digest_card() {
        let dir = std::env::temp_dir().join(format!("gr-life-tick-digest-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        let needs = buddy_core::needs::Needs { hunger: 0.9, ..Default::default() };
        life.set_needs_for_test(needs);
        let _ = life.notices();
        {
            let mut inner = life.lock();
            inner.welcome_back_once = true;
        }
        let _ = life.tick();
        let (notices, _unread, _quiet) = life.notices();
        let welcome = notices.iter().find(|notice| notice.kind == NoticeKind::WelcomeBack).expect("the tick refreshed the board");
        assert_eq!(welcome.data["digest"]["need"], 1);
        // The flag was spent, so another tick adds no second card.
        let _ = life.tick();
        let (notices, _unread, _quiet) = life.notices();
        assert_eq!(notices.iter().filter(|notice| notice.kind == NoticeKind::WelcomeBack).count(), 1);
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_return_in_a_running_app_offers_one_digest_card_and_a_short_one_does_not() {
        let dir = std::env::temp_dir().join(format!("gr-life-digest-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();

        // A short absence leaves no welcome-back card.
        life.push_output_for_test(Output::Journal(buddy_core::JournalEntry { kind: "user_back", data: json!({ "away_secs": 900.0 }) }));
        let (notices, _unread, _quiet) = life.notices();
        assert!(notices.iter().all(|notice| notice.kind != NoticeKind::WelcomeBack), "a fifteen-minute break is not a long absence");

        // One card waits on the board; a long return summarizes it in the single digest card.
        let needs = buddy_core::needs::Needs { hunger: 0.9, ..Default::default() };
        life.set_needs_for_test(needs);
        let (notices, _unread, _quiet) = life.notices();
        assert!(notices.iter().any(|notice| notice.key == "need-hunger"), "the need card is recorded");

        life.push_output_for_test(Output::Journal(buddy_core::JournalEntry { kind: "user_back", data: json!({ "away_secs": 2_400.0 }) }));
        let (notices, _unread, _quiet) = life.notices();
        let welcome = notices.iter().find(|notice| notice.kind == NoticeKind::WelcomeBack).expect("the welcome-back digest");
        assert_eq!(welcome.data["digest"]["need"], 1);
        assert_eq!(welcome.data["digest"]["waiting"], 1);
        assert_eq!(welcome.data["digest"]["total"], 1);
        assert_eq!(notices.iter().filter(|notice| notice.kind == NoticeKind::WelcomeBack).count(), 1, "one calm card, not a pile");

        let (notices, _unread, _quiet) = life.notices();
        assert!(notices.iter().any(|notice| notice.kind == NoticeKind::WelcomeBack), "the digest stays until dismissed");
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_watched_shape_offer_yes_prepares_a_draft_only_after_the_answer() {
        let dir = std::env::temp_dir().join(format!("gr-life-shape-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("buddy.db");
        let life = Life::open(&db, dir.display().to_string()).unwrap();
        life.update_settings(|settings| {
            settings.senses.accessibility = true;
            settings.senses.context = true;
            settings.senses.desktop = true;
        })
        .unwrap();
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
        let base = now();
        for index in 0..5u32 {
            let at = base + 86_400.0 * f64::from(if index >= 3 { 1 } else { 0 }) + f64::from(index) * 400.0;
            life.learn_shape_at_for_test(steps.clone(), at);
        }
        let (notices, _unread, _quiet) = life.notices();
        let card = notices.iter().find(|notice| notice.kind == NoticeKind::WorkflowOffer).expect("the draft offer card");
        assert_eq!(card.data["steps"], serde_json::json!(steps), "the card carries the semantic steps only");
        let key = card.key.clone();
        let id = card.data["id"].as_str().unwrap().to_string();
        let shape = card.data["shape"].as_str().unwrap().to_string();
        assert!(life.workflow_drafts().is_empty(), "nothing is prepared before the person answers");

        life.answer_workflow_offer(&key, &id, &shape, Answer::Yes);
        let (notices, _unread, _quiet) = life.notices();
        assert!(notices.iter().all(|notice| notice.kind != NoticeKind::WorkflowOffer), "the offer card cleared");
        let drafts = life.workflow_drafts();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].steps, steps);
        assert!(life.workflows().is_empty(), "a draft is never installed or run silently");
        assert!(life.dismiss_workflow_draft(drafts[0].id));
        assert!(life.workflow_drafts().is_empty());
        life.shut_down();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
