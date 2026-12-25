//! Advances Buddy through time: his needs and mood drift, he decides what to
//! do (see `behavior`), carries it out, and remembers it.

use crate::behavior::{self, Considered, Context, Decision, Memory, Record};
use crate::language::{self, Heard, TRICKS};
use crate::model::{self, Activity, Body, Effort, Identity, Life, Settings};
use crate::mood::Mood;
use crate::needs::Needs;
use crate::patterns::{LearnedHabit, Patterns};
use crate::perception::{CONTEXT_TTL_SECS, ContextReport, Stimulus};
use crate::personality::{Personality, drift};
use crate::proto::StateMsg;
use crate::rng::Rng;
use crate::signals::{CoarseStep, LearnedShape, SignalAnswer, SignalPatterns};
use crate::training::{Response, Training};
use crate::workflow::{ActionRecording, Recording, Workflow, WorkflowStep, Workflows};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// A tick longer than this is treated as time Buddy did not live through
/// (suspend, a stalled process, a clock change): he ages, but gains no experience
/// and nothing is simulated across the gap.
pub const MAX_STEP_SECS: f64 = 5.0;

/// Height of a newborn relative to the adult.
const NEWBORN_SCALE: f64 = 0.45;
/// Loud sounds allowed in any ten minutes.
const LOUD_SOUNDS_PER_WINDOW: usize = 6;
const SOUND_WINDOW_SECS: f64 = 600.0;
const REST_SPOT_BINS: usize = 12;
/// With no input for this long, he takes it that you have gone.
pub const AWAY_AFTER_SECS: f64 = 600.0;
/// A learned routine earns at most one greeting in this long.
const ROUTINE_GREET_EVERY: f64 = 45.0 * 60.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Hide for a number of minutes, or until shown again.
    Hide {
        minutes: Option<f64>,
    },
    Show,
    Sleep,
    Wake,
    Privacy(bool),
    Quiet(bool),
    Pet,
    Praise,
    Feed,
    Water,
    Play,
    DragTo {
        x_frac: f64,
    },
    DragEnd,
    SetScreen {
        walk_px: f64,
    },
    SetAdultDays(f64),
    SetSize(f64),
    Rename(String),
    /// Turn one sense on or off.
    Sense {
        source: String,
        on: bool,
    },
    StayInFullscreen(bool),
    VisionModel(String),
    LanguageModel(String),
    AudioModel(String),
}

/// Something worth remembering; the daemon writes these to the journal.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    pub kind: &'static str,
    pub data: Value,
}

/// What a tick or command produced for the outside world.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Journal(JournalEntry),
    /// He finished (or was interrupted in) an activity.
    Behaved(Record),
    /// Something he was told to keep, in the user's own words.
    Remember(String),
    /// He makes a sound.
    Vocalize {
        kind: &'static str,
        intensity: f64,
    },
    /// He has seen the start of one of the user's habits and would like to do the next step:
    /// bring `app` to the front. `standing` means the user has said to just do it.
    Offer {
        habit: String,
        app: String,
        standing: bool,
    },
    /// He looks toward a target for about this long.
    Look {
        /// "you", "screen", "notification", "sound" or "down" (the small ear-drop look).
        at: &'static str,
        secs: f64,
    },
    /// He has seen the same routine shape often enough and would like to prepare a workflow
    /// draft for the person to review (D-066). `key` names the shape; `steps` are semantic
    /// locators only (no typed text).
    WorkflowOffer {
        key: String,
        steps: Vec<WorkflowStep>,
    },
}

fn journal(kind: &'static str, data: Value) -> Output {
    Output::Journal(JournalEntry { kind, data })
}

/// Where he likes to rest, learned from where he settles and where he is petted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Habits {
    rest_spots: [f64; REST_SPOT_BINS],
    /// The last rest-spot cycle that was shifted, so every third day he picks a new favourite.
    #[serde(default)]
    last_shift_day: Option<i64>,
}

impl Habits {
    fn note(&mut self, x_frac: f64, weight: f64) {
        for w in &mut self.rest_spots {
            *w *= 0.995; // old habits fade unless kept up
        }
        let bin = ((x_frac * REST_SPOT_BINS as f64) as usize).min(REST_SPOT_BINS - 1);
        self.rest_spots[bin] += weight;
    }

    /// Every third day his favourite resting spot moves: the old preference fades and a new
    /// spot, picked from the day, becomes the favourite (D-067). A brand-new dog with no
    /// preference yet learns its first spot from where it rests instead.
    fn shift_for_day(&mut self, day: i64) {
        let cycle = day.div_euclid(3);
        if self.last_shift_day == Some(cycle) {
            return;
        }
        let first = self.last_shift_day.is_none();
        self.last_shift_day = Some(cycle);
        if first || self.favourite().is_none() {
            return;
        }
        let current = self.rest_spots.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map(|(index, _)| index);
        let mut bin = cycle.rem_euclid(REST_SPOT_BINS as i64) as usize % REST_SPOT_BINS;
        if current == Some(bin) {
            // Never "move" the favourite to the spot it already is.
            bin = (bin + 1) % REST_SPOT_BINS;
        }
        self.rest_spots = [0.0; REST_SPOT_BINS];
        self.rest_spots[bin] = 5.5;
    }

    /// The centre of his preferred spot, once a preference has formed.
    pub fn favourite(&self) -> Option<f64> {
        let (bin, weight) = self.rest_spots.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
        (*weight > 4.0).then_some((bin as f64 + 0.5) / REST_SPOT_BINS as f64)
    }
}

/// The inner state that persists between sessions.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Mind {
    /// `None` until he is born; then fixed apart from slow drift.
    pub personality: Option<Personality>,
    pub needs: Needs,
    pub mood: Mood,
    pub habits: Habits,
    pub food_out: bool,
    pub water_out: bool,
    /// Recurring sequences of applications he has noticed.
    pub patterns: Patterns,
    /// Content-free shapes learned from coarse desktop signals (OQ-32). Older minds load
    /// with no shapes and an empty live buffer.
    #[serde(default)]
    pub signal_patterns: SignalPatterns,
    /// Application routines recorded explicitly by the user.
    pub workflows: Workflows,
    /// What words mean to him.
    pub training: Training,
}

/// How the user answered an offer of help.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    /// Yes, and no need to ask next time.
    Always,
    No,
    /// No, and do not offer this again.
    Never,
    /// The offer lapsed unanswered.
    Ignored,
}

/// The trick an activity counts as, when he does it of his own accord and is
/// rewarded for it just after hearing a new word.
fn trick_for(activity: Activity) -> Option<&'static str> {
    Some(match activity {
        Activity::Sit => "sit",
        Activity::Lie => "down",
        Activity::Stand => "stand",
        Activity::Sleep => "sleep",
        Activity::TailChase => "spin",
        Activity::Roll => "roll_over",
        Activity::PlayBow => "bow",
        Activity::Shake => "shake",
        Activity::Stretch => "stretch",
        _ => return None,
    })
}

/// The local calendar day index at a UTC instant and a local hour of day. The offset is
/// recovered from the two clocks and kept within a real timezone's range (-12..=+14 h), so
/// the favourite resting spot moves on local days rather than UTC ones.
fn local_day(now: f64, hour: f64) -> i64 {
    let local_secs = hour.rem_euclid(24.0) * 3_600.0;
    let utc_secs = now.rem_euclid(86_400.0);
    let mut offset = local_secs - utc_secs;
    if offset < -12.0 * 3_600.0 {
        offset += 86_400.0;
    }
    if offset > 14.0 * 3_600.0 {
        offset -= 86_400.0;
    }
    ((now + offset) / 86_400.0).floor() as i64
}

/// 0 by day, 1 in the middle of the night, with a small after-lunch dip.
pub fn night_pressure(hour: f64) -> f64 {
    let h = hour.rem_euclid(24.0);
    match h {
        h if !(6.0..23.5).contains(&h) => 1.0,
        h if h >= 22.0 => (h - 22.0) / 1.5,
        h if h < 8.0 => (8.0 - h) / 2.0,
        h if (13.0..15.0).contains(&h) => 0.25,
        _ => 0.0,
    }
}

/// How long a screen glance summary is kept (5 minutes, FR-SENSE-3).
pub const GLANCE_TTL_SECS: f64 = 300.0;

pub struct Sim {
    pub identity: Identity,
    pub life: Life,
    pub settings: Settings,
    pub personality: Personality,
    pub needs: Needs,
    pub mood: Mood,
    habits: Habits,
    food_out: bool,
    water_out: bool,
    memory: Memory,

    activity: Activity,
    variant: u8,
    intensity: f64,
    started: f64,
    ends: f64,
    planned: f64,
    seed: u32,
    cause: String,
    considered: Vec<Considered>,

    facing: i8,
    target_px: Option<f64>,
    /// A walk can have several legs, with a pause to look around between them.
    legs_left: u8,
    pause_until: f64,
    x_px: f64,
    v: f64,
    walk_px: f64,
    dragging: bool,

    last_tick: Option<f64>,
    hour: f64,
    greet_urge: f64,
    attended: f64,
    last_asked: f64,
    /// Grows each time a bid for attention goes unanswered, so he asks less and less.
    ask_patience: f64,
    loud_sounds: VecDeque<f64>,
    last_glance: f64,

    // What his senses currently tell him.
    patterns: Patterns,
    signal_patterns: SignalPatterns,
    workflows: Workflows,
    recording: Option<Recording>,
    action_recording: Option<ActionRecording>,
    user_away: bool,
    away_since: f64,
    busy: f64,
    idle_secs: f64,
    locked: bool,
    fullscreen: bool,
    overview: bool,
    load: f64,
    last_startle: f64,
    /// His own trip to the park (D-067): off-screen for a short while, then home again.
    at_park: bool,
    park_started: f64,
    park_until: f64,
    next_park_at: Option<f64>,
    glimpse: Option<(f64, String)>,
    /// The last debounced semantic typing report: when, a local kind, and word count.
    /// The text itself never reaches the simulation.
    typing: Option<(f64, String, u32)>,
    /// The memory-only context note: when, app, semantic kind, words and characters. Never
    /// the text itself; expires after 120 seconds and privacy mode clears it (FR-SENSE-6).
    context_note: Option<(f64, String, String, u32, u32)>,
    /// A work burst ended; he has not yet looked up from it.
    typing_look_pending: bool,
    /// When a learned routine last earned a greeting, so it stays a greeting.
    last_routine_greet: f64,

    pub training: Training,
    /// Doing something because he was asked, not because he felt like it.
    performing: bool,
    /// After "come": sit down in front of you on arriving.
    sit_on_arrival: bool,
    inhibited: Option<(Activity, f64)>,
    hushed_until: f64,
    rng: Rng,
    out: Vec<Output>,
}

impl Sim {
    pub fn new(identity: Identity, life: Life, settings: Settings, body: Body, mind: Mind, seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let walk_px = 1000.0;
        Self {
            identity,
            life,
            settings,
            personality: mind.personality.unwrap_or_else(|| Personality::born(&mut rng)),
            needs: mind.needs,
            mood: mind.mood,
            habits: mind.habits,
            food_out: mind.food_out,
            water_out: mind.water_out,
            memory: Memory::default(),
            activity: Activity::Stand,
            variant: 0,
            intensity: 0.5,
            started: 0.0,
            ends: 0.0,
            planned: 0.0,
            seed: 0,
            cause: "just arrived".into(),
            considered: Vec::new(),
            facing: if body.facing < 0 { -1 } else { 1 },
            target_px: None,
            legs_left: 0,
            pause_until: 0.0,
            x_px: body.x_frac.clamp(0.0, 1.0) * walk_px,
            v: 0.0,
            walk_px,
            dragging: false,
            last_tick: None,
            hour: 12.0,
            greet_urge: 0.0,
            attended: 0.0,
            last_asked: f64::NAN,
            ask_patience: 1.0,
            loud_sounds: VecDeque::new(),
            last_glance: 0.0,
            patterns: mind.patterns,
            signal_patterns: mind.signal_patterns,
            workflows: mind.workflows,
            recording: None,
            action_recording: None,
            user_away: false,
            away_since: 0.0,
            busy: 0.0,
            idle_secs: 0.0,
            locked: false,
            fullscreen: false,
            overview: false,
            load: 0.0,
            last_startle: f64::NEG_INFINITY,
            at_park: false,
            park_started: 0.0,
            park_until: 0.0,
            next_park_at: None,
            glimpse: None,
            typing: None,
            context_note: None,
            typing_look_pending: false,
            last_routine_greet: f64::NEG_INFINITY,
            training: mind.training,
            performing: false,
            sit_on_arrival: false,
            inhibited: None,
            hushed_until: 0.0,
            rng,
            out: Vec::new(),
        }
    }

    /// Start recording the applications the user works through. `start_app` is the app in
    /// front when recording begins, when the desktop sense can tell it (the routine's context).
    pub fn start_workflow_recording(&mut self, name: String, now: f64) -> Result<()> {
        self.start_workflow_recording_from(name, None, now)
    }

    pub fn start_workflow_recording_from(&mut self, name: String, start_app: Option<String>, now: f64) -> Result<()> {
        if self.recording.is_some() || self.action_recording.is_some() {
            bail!("a workflow is already being recorded");
        }
        let name = name.trim();
        if name.is_empty() {
            bail!("a workflow needs a name");
        }
        self.recording = Some(Recording::with_start_app(name.to_string(), now, start_app));
        Ok(())
    }

    /// Stop recording and save the routine. Fewer than two applications is an error.
    pub fn stop_workflow_recording(&mut self, now: f64) -> Result<Workflow> {
        let recording = self.recording.take().ok_or_else(|| anyhow::anyhow!("no workflow is being recorded"))?;
        let name = recording.name.clone();
        let start_app = recording.start_app.clone();
        let apps = recording.finish(now);
        let mut workflow = self.workflows.record(&name, &apps, now)?;
        if let Some(start) = start_app
            && let Some(saved) = self.workflows.get_mut(workflow.id)
        {
            saved.context.start_app = Some(start.clone());
            workflow.context.start_app = Some(start);
        }
        Ok(workflow)
    }

    pub fn cancel_workflow_recording(&mut self) -> bool {
        self.recording.take().is_some()
    }

    /// Start recording inside-application accessible actions.
    pub fn start_action_recording(&mut self, name: String, now: f64) -> Result<()> {
        if self.recording.is_some() || self.action_recording.is_some() {
            bail!("a workflow is already being recorded");
        }
        let name = name.trim();
        if name.is_empty() {
            bail!("a workflow needs a name");
        }
        self.action_recording = Some(ActionRecording::new(name.to_string(), now));
        Ok(())
    }

    pub fn capture_action_step(&mut self, step: WorkflowStep) -> Result<()> {
        let recording = self
            .action_recording
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no workflow capture is active; start one with: buddy workflow capture NAME"))?;
        // Make the application transition explicit, so a captured sequence that moves
        // between applications is a real mixed workflow rather than an implicit one.
        let app = step.app().to_string();
        if !matches!(step, WorkflowStep::OpenApp { .. }) && recording.last_app() != Some(app.as_str()) {
            recording.push(WorkflowStep::OpenApp { app: app.clone() });
        }
        recording.push(step);
        Ok(())
    }

    pub fn action_recording_len(&self) -> usize {
        self.action_recording.as_ref().map_or(0, ActionRecording::len)
    }

    pub fn has_action_recording(&self) -> bool {
        self.action_recording.is_some()
    }

    pub fn stop_action_recording(&mut self, now: f64) -> Result<Workflow> {
        let recording = self.action_recording.take().ok_or_else(|| anyhow::anyhow!("no inside-app workflow is being recorded"))?;
        let name = recording.name.clone();
        let steps = recording.finish();
        if steps.is_empty() {
            bail!("no accessible steps were captured");
        }
        self.workflows.record_steps(&name, steps, now)
    }

    pub fn cancel_action_recording(&mut self) -> bool {
        self.action_recording.take().is_some()
    }

    pub fn workflows(&self) -> &[Workflow] {
        self.workflows.list()
    }

    pub fn workflow(&self, id: u64) -> Option<Workflow> {
        self.workflows.get(id).cloned()
    }

    /// The active application-sequence recording's name and settled app count, if any.
    pub fn recording_progress(&self) -> Option<(String, usize)> {
        self.recording.as_ref().map(|recording| (recording.name.clone(), recording.count()))
    }

    /// Save a typed workflow (open-app and manual steps at this stage).
    pub fn record_workflow_steps(&mut self, name: &str, steps: Vec<WorkflowStep>, now: f64) -> Result<Workflow> {
        self.workflows.record_steps(name, steps, now)
    }

    /// Edit a saved routine, keeping its id, creation time and replay history.
    pub fn update_workflow_steps(&mut self, id: u64, name: &str, steps: Vec<WorkflowStep>) -> Result<Workflow> {
        self.workflows.update_steps(id, name, steps)
    }

    pub fn has_workflow_recording(&self) -> bool {
        self.recording.is_some() || self.action_recording.is_some()
    }

    pub fn workflow_mut(&mut self, id: u64) -> Option<&mut Workflow> {
        self.workflows.get_mut(id)
    }

    pub fn delete_workflow(&mut self, id: u64) -> bool {
        self.workflows.remove(id)
    }

    pub fn workflow_outcome(&mut self, id: u64, ok: bool, error: Option<String>, now: f64) {
        self.workflows.outcome_with_error(id, ok, error, now);
    }

    pub fn mind(&self) -> Mind {
        Mind {
            personality: Some(self.personality.clone()),
            needs: self.needs.clone(),
            mood: self.mood.clone(),
            habits: self.habits.clone(),
            food_out: self.food_out,
            water_out: self.water_out,
            patterns: self.patterns.clone(),
            signal_patterns: self.signal_patterns.clone(),
            workflows: self.workflows.clone(),
            training: self.training.clone(),
        }
    }

    /// How many application sequences the pattern engine is currently tracking.
    pub fn tracked_patterns(&self) -> usize {
        self.patterns.tracked()
    }

    /// Every habit the person gave a standing answer about, for the Skills page.
    pub fn habit_answers(&self) -> Vec<crate::patterns::HabitAnswer> {
        self.patterns.answers()
    }

    /// Counts behind an application-order offer for the one-tap Why (D-069): times, days,
    /// accepted, declined. Only what the pattern engine already keeps.
    pub fn habit_observation(&self, key: &str) -> Option<(u32, u32, u32, u32)> {
        self.patterns.habit(key).map(|seen| (seen.times, seen.days, seen.accepted, seen.declined))
    }

    /// Counts behind a watched-shape offer for the one-tap Why (D-069): times, days, accepted,
    /// declined.
    pub fn shape_observation(&self, key: &str) -> Option<(u32, u32, u32, u32)> {
        self.workflows.learning().shape(key).map(|seen| (seen.times, seen.days, seen.accepted, seen.declined))
    }

    /// Every habit he has noticed, with the person's answers, for the About page.
    pub fn learned_habits(&self) -> Vec<LearnedHabit> {
        self.patterns.learned()
    }

    /// Takes a standing answer back. True when one was there.
    pub fn clear_habit_answer(&mut self, key: &str) -> bool {
        self.patterns.clear_answer(key)
    }

    /// Observes one coarse, content-free signal step under the sense and privacy gates.
    /// Returns a journal note when the sequence first becomes a habit (five times on two
    /// days); a paused or refused step is dropped and clears the live buffer.
    pub fn observe_signal(&mut self, step: CoarseStep, now: f64) -> Vec<Output> {
        let sense = step.required_sense();
        if self.settings.privacy_mode || self.settings.senses.get(sense) != Some(true) {
            self.signal_patterns.pause();
            return Vec::new();
        }
        if let Some(learned) = self.signal_patterns.observe(step, now) {
            self.out.push(journal(
                "signal_shape_noticed",
                json!({
                    "steps": learned.steps.len(),
                    "times": learned.times,
                    "days": learned.days,
                    "safe_reversible": learned.safe_reversible,
                }),
            ));
            if self.activity != Activity::Sleep {
                self.mood.lift(0.03, 0.08);
                self.look("screen", 2.0, now);
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Forgets the live signal sequence when a listener stops or privacy turns on. Learned
    /// shapes and standing answers stay.
    pub fn pause_signals(&mut self) {
        self.signal_patterns.pause();
    }

    /// Every content-free shape he has noticed, most frequent first.
    pub fn signal_learned(&self) -> Vec<LearnedShape> {
        self.signal_patterns.learned()
    }

    /// Every shape with a standing answer, for the Senses page and revocation.
    pub fn signal_answers(&self) -> Vec<SignalAnswer> {
        self.signal_patterns.answers()
    }

    pub fn tracked_signals(&self) -> usize {
        self.signal_patterns.tracked()
    }

    pub fn signal_shape_exists(&self, key: &str) -> bool {
        self.signal_patterns.shape(key).is_some()
    }

    /// Records the person's answer about a signal shape. Only safe reversible habits with a
    /// standing yes and no refusal may run without a card.
    pub fn answer_signal(&mut self, key: &str, answer: Answer, now: f64) -> Vec<Output> {
        if self.signal_patterns.shape(key).is_none() {
            return Vec::new();
        }
        self.signal_patterns.answer(key, answer);
        self.out.push(journal("signal_answer_answered", json!({ "key": key, "answer": format!("{answer:?}").to_lowercase() })));
        if matches!(answer, Answer::Yes | Answer::Always) {
            self.look("you", 2.5, now);
        }
        std::mem::take(&mut self.out)
    }

    /// Takes a standing answer or "never" back. True when one was there.
    pub fn revoke_signal_answer(&mut self, key: &str) -> bool {
        self.signal_patterns.revoke(key)
    }

    /// Whether a standing yes covers running this learned shape without asking. The skill
    /// policy remains final; unsafe shapes always ask.
    pub fn signal_may_auto_run(&self, key: &str) -> bool {
        self.signal_patterns.may_auto_run(key)
    }

    pub fn body(&self) -> Body {
        Body { x_frac: self.x_frac(), facing: self.facing }
    }

    pub fn activity(&self) -> Activity {
        self.activity
    }

    pub fn is_moving(&self) -> bool {
        self.v.abs() > 0.5 || self.dragging
    }

    /// Restores what he remembers of his recent behaviour (oldest first).
    pub fn remember(&mut self, past: impl IntoIterator<Item = (f64, Activity, u8)>) {
        for (ts, activity, variant) in past {
            self.memory.note(ts, activity, variant);
        }
    }

    /// Call once when a session starts, with how long he was not running.
    pub fn returned_after(&mut self, away_secs: f64) {
        if away_secs > 60.0 {
            self.needs.rest_through_gap(away_secs);
        }
        if away_secs > 1800.0 {
            self.greet_urge = 1.0;
            self.mood.valence = self.mood.valence.max(0.6);
        }
    }

    fn x_frac(&self) -> f64 {
        (self.x_px / self.walk_px).clamp(0.0, 1.0)
    }

    fn age_secs(&self, now: f64) -> f64 {
        (now - self.identity.born_at as f64).max(0.0)
    }

    fn maturity(&self, now: f64) -> f64 {
        model::maturity(self.age_secs(now), self.settings.adult_days)
    }

    /// Current standing height as a fraction of the adult's.
    fn scale(&self, now: f64) -> f64 {
        NEWBORN_SCALE + (1.0 - NEWBORN_SCALE) * model::growth(self.maturity(now))
    }

    /// Pixels per second at an easy walk.
    pub fn walk_speed(&self, now: f64) -> f64 {
        0.55 * self.settings.size_px * self.scale(now)
    }

    /// Top speed for what he is doing now, as a multiple of his walk.
    fn pace(&self) -> f64 {
        match (self.activity, self.variant) {
            (Activity::Zoomies, _) => 3.4,
            (Activity::Walk, 1) => 1.9, // trot
            (Activity::Walk, 2) => 0.5, // nose down, following a scent
            _ => 1.0,
        }
    }

    pub fn tick(&mut self, now: f64, hour: f64) -> Vec<Output> {
        let dt = self.last_tick.map_or(0.0, |prev| now - prev);
        self.last_tick = Some(now);
        self.life.last_seen = now as i64;
        self.hour = hour;
        if self.last_asked.is_nan() {
            self.last_asked = now; // a new session does not open with a bid for attention
        }
        if !(0.0..=MAX_STEP_SECS).contains(&dt) {
            self.v = 0.0;
            self.returned_after(dt.max(0.0));
            // He just got back; another trip to the park waits for a fresh stretch of time.
            self.next_park_at = None;
            self.out.push(journal("gap", json!({ "secs": dt })));
            return std::mem::take(&mut self.out);
        }
        self.life.awake_secs += dt;
        let stage = model::stage(self.maturity(now));
        self.habits.shift_for_day(local_day(now, hour));
        if self.at_park {
            // Out at the park: needs still move, the boredom clears and he comes back on time.
            self.needs.advance(dt, Effort::Standing, &self.personality, stage);
            self.needs.boredom = (self.needs.boredom - dt / 300.0).max(0.0);
            if now >= self.park_until {
                self.come_back_from_park(now);
            }
            return std::mem::take(&mut self.out);
        }
        self.needs.advance(dt, self.activity.effort(), &self.personality, stage);
        self.mood.advance(dt, &self.needs, self.activity.effort());
        self.greet_urge *= (-dt / 30.0).exp();
        self.attended *= (-dt / 300.0).exp();
        if self.typing.as_ref().is_some_and(|(at, _, _)| now - at > 20.0) {
            self.typing = None;
            // The typing stopped. If he was quietly keeping you company, he looks up
            // once, then goes back to being a dog.
            let awake = self.activity != Activity::Sleep && !self.user_away && !self.settings.privacy_mode;
            if std::mem::take(&mut self.typing_look_pending) && awake && now - self.last_glance >= 12.0 {
                self.look("you", 2.0, now);
            }
        }

        let hide_expired = self.settings.hidden_until.is_some_and(|until| until != i64::MAX && now as i64 >= until);
        if hide_expired {
            self.settings.hidden_until = None;
            self.out.push(journal("shown", json!({ "reason": "timer" })));
        }

        // Every few hours, when things are calm, he takes himself for a short trip to the park
        // and comes back on his own (D-067). The person does not have to arrange it.
        if self.next_park_at.is_none() {
            self.next_park_at = Some(now + self.rng.range(2.0 * 3600.0, 6.0 * 3600.0));
        }
        if self.park_allowed() && self.next_park_at.is_some_and(|at| now >= at) {
            self.go_to_park(now);
            return std::mem::take(&mut self.out);
        }
        self.maybe_check_on_you(now, dt);
        self.maybe_offer_help(now);

        if self.dragging {
            self.v = 0.0;
        } else if self.settings.asleep_by_user {
            if self.activity != Activity::Sleep {
                self.finish(now);
                self.begin(Activity::Sleep, "you sent him to sleep", now);
            }
        } else if self.greet_urge > 0.5 && !matches!(self.activity, Activity::Greet | Activity::Invite) {
            self.finish(now);
            self.begin(Activity::Greet, "happy to see you", now);
        } else {
            match self.activity {
                Activity::Walk | Activity::Zoomies => self.step_move(now, dt),
                Activity::Sleep => {
                    let night = night_pressure(hour - self.settings.night_shift_hours);
                    let slept = now - self.started;
                    let rested = self.needs.fatigue < 0.08 && night < 0.5;
                    let napped = self.needs.fatigue < 0.2 && night < 0.2 && slept > 1200.0;
                    if rested || napped {
                        self.finish(now);
                        self.choose(now);
                    } else if self.rng.chance(dt / 900.0) {
                        self.voice("dream", 0.2, now);
                    }
                }
                _ if now >= self.ends => {
                    self.finish(now);
                    self.choose(now);
                }
                _ => {}
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Every so often, unprompted, he looks up at you. More often if he is
    /// affectionate or you have just been paying him attention; never while
    /// asleep or absorbed in something, and never twice in quick succession.
    fn maybe_check_on_you(&mut self, now: f64, dt: f64) {
        let absorbed = matches!(
            self.activity,
            Activity::Sleep | Activity::Zoomies | Activity::TailChase | Activity::Shake | Activity::Roll | Activity::Eat | Activity::Drink
        );
        // These already hold your eye as part of what they are.
        let already_looking = matches!(self.activity, Activity::Greet | Activity::SeekAttention | Activity::PlayBow);
        // And there is no point looking for someone who is not there.
        if absorbed || already_looking || self.user_away || now - self.last_glance < 12.0 {
            return;
        }
        let per_second = (0.5 + self.personality.affection) * (0.6 + 0.8 * self.attended) / 75.0;
        if self.rng.chance(per_second * dt) {
            let secs = self.rng.range(1.2, 2.5 + 2.0 * self.attended);
            self.look_at_you(secs, now);
        }
    }

    fn look_at_you(&mut self, secs: f64, now: f64) {
        self.last_glance = now + secs;
        self.out.push(Output::Look { at: "you", secs });
    }

    /// Accelerate towards his pace, then brake so he stops on the target
    /// instead of snapping to it.
    fn step_move(&mut self, now: f64, dt: f64) {
        let Some(target) = self.target_px else {
            if self.pause_until > 0.0 {
                if now >= self.pause_until {
                    self.pause_until = 0.0;
                    self.target_px = Some(self.waypoint());
                }
                return;
            }
            self.finish(now);
            self.choose(now);
            return;
        };
        let vmax = self.walk_speed(now) * self.pace();
        let accel = vmax * 2.5;
        let dist = target - self.x_px;
        let dir = if dist >= 0.0 { 1.0 } else { -1.0 };
        // The fastest speed from which he can still stop on the target, judged from
        // where this step will leave him so a coarse tick does not overshoot.
        let ahead = (dist.abs() - self.v.abs() * dt).max(0.0);
        let wanted = vmax.min((2.0 * accel * ahead).sqrt()) * dir;
        self.v += (wanted - self.v).clamp(-accel * dt, accel * dt);
        self.x_px = (self.x_px + self.v * dt).clamp(0.0, self.walk_px);
        if self.v.abs() > 1.0 {
            self.facing = if self.v > 0.0 { 1 } else { -1 };
        }
        if (target - self.x_px) * dir <= 0.3 {
            self.x_px = target;
            self.v = 0.0;
            self.target_px = None;
            if self.activity == Activity::Zoomies && now < self.ends {
                self.target_px = Some(self.somewhere_else(0.25)); // and back again
            } else if std::mem::take(&mut self.sit_on_arrival) {
                self.finish(now);
                self.perform_as(Activity::Sit, 0, 10.0, "he came when called", now);
                self.look("you", 4.0, now);
            } else if self.activity == Activity::Walk && self.legs_left > 0 {
                self.legs_left -= 1;
                self.pause_until = now + self.rng.range(0.8, 3.5);
            } else {
                self.finish(now);
                self.choose(now);
            }
        }
    }

    /// Where a walk heads next: a short step when following a scent, otherwise anywhere.
    fn waypoint(&mut self) -> f64 {
        if self.variant == 2 {
            let step = self.rng.range(0.08, 0.2) * self.walk_px * if self.rng.chance(0.5) { 1.0 } else { -1.0 };
            (self.x_px + step).clamp(0.0, self.walk_px)
        } else {
            self.somewhere_else(0.125)
        }
    }

    /// A point on the screen at least `min_frac` of its width away from him.
    fn somewhere_else(&mut self, min_frac: f64) -> f64 {
        let mut target = self.rng.range(0.0, self.walk_px);
        if (target - self.x_px).abs() < min_frac * self.walk_px {
            let hop = (min_frac + 0.15) * self.walk_px;
            target = if self.x_px < self.walk_px / 2.0 { self.x_px + hop } else { self.x_px - hop };
        }
        target.clamp(0.0, self.walk_px)
    }

    fn park_allowed(&self) -> bool {
        !self.at_park
            && !self.settings.asleep_by_user
            && !self.dragging
            && !self.performing
            && !matches!(self.activity, Activity::Sleep | Activity::Eat | Activity::Drink | Activity::Invite)
    }

    fn go_to_park(&mut self, now: f64) {
        self.finish(now);
        self.at_park = true;
        self.park_started = now;
        let secs = self.rng.range(8.0 * 60.0, 20.0 * 60.0);
        self.park_until = now + secs;
        self.v = 0.0;
        self.target_px = None;
        self.out.push(journal("park_visit", json!({ "secs": secs })));
    }

    fn come_back_from_park(&mut self, now: f64) {
        if !self.at_park {
            return;
        }
        self.at_park = false;
        self.sit_on_arrival = false;
        self.target_px = None;
        let secs = (now - self.park_started).max(0.0);
        self.needs.boredom = 0.0;
        self.mood.lift(0.25, 0.2);
        self.out.push(journal("park_back", json!({ "secs": secs })));
        self.next_park_at = Some(now + self.rng.range(6.0 * 3600.0, 14.0 * 3600.0));
        if !self.user_away && !self.settings.asleep_by_user {
            self.begin(Activity::Greet, "back from the park", now);
            self.look("you", 3.0, now);
        } else {
            self.begin(Activity::Stand, "back from the park", now);
        }
    }

    fn context(&self, now: f64) -> Context<'_> {
        let favourite = self.habits.favourite();
        Context {
            needs: &self.needs,
            mood: &self.mood,
            traits: &self.personality,
            stage: model::stage(self.maturity(now)),
            // If you are up late with him, he stays up with you.
            night: night_pressure(self.hour - self.settings.night_shift_hours) * (1.0 - self.attended),
            now,
            quiet: self.settings.quiet,
            food_out: self.food_out,
            water_out: self.water_out,
            greet_urge: self.greet_urge,
            attended: self.attended,
            secs_since_asking: (now - self.last_asked) / self.ask_patience,
            user_busy: self.busy,
            user_typing: self.typing.as_ref().is_some_and(|(at, _, _)| now - at < 15.0),
            user_away: self.user_away,
            at_favourite_spot: favourite.is_some_and(|f| (f - self.x_frac()).abs() < 0.06),
            current: self.activity,
            inhibited: self.inhibited.filter(|(_, until)| now < *until).map(|(activity, _)| activity),
        }
    }

    fn choose(&mut self, now: f64) {
        let mut rng = self.rng.clone();
        let mut decision = behavior::decide(&self.context(now), &self.memory, &mut rng);
        self.rng = rng;
        // He would rather settle in his own spot than wherever he happens to be.
        let settling = matches!(decision.activity, Activity::Lie | Activity::Sleep);
        let far_from_spot = self.habits.favourite().is_some_and(|f| (f - self.x_frac()).abs() > 0.15);
        if settling && far_from_spot && self.rng.chance(0.6) {
            decision.activity = Activity::Walk;
            decision.variant = 3;
            decision.secs = 0.0;
            decision.cause = "going to his favourite spot".into();
        }
        self.start(decision, now);
    }

    /// Start an activity that circumstances, not the decision engine, call for.
    fn begin(&mut self, activity: Activity, cause: &str, now: f64) {
        let spec = behavior::spec(activity);
        let decision = Decision {
            activity,
            variant: self.memory.pick_variant(spec, now, &mut self.rng),
            secs: if spec.secs.1 > 0.0 { self.rng.range(spec.secs.0, spec.secs.1) } else { 0.0 },
            intensity: (0.6 + 0.4 * self.mood.arousal).clamp(0.0, 1.0),
            cause: cause.to_string(),
            considered: Vec::new(),
        };
        self.start(decision, now);
    }

    fn start(&mut self, d: Decision, now: f64) {
        self.activity = d.activity;
        self.variant = d.variant;
        self.intensity = d.intensity;
        self.started = now;
        self.planned = d.secs;
        self.ends = now + d.secs;
        self.seed = (self.rng.unit() * f64::from(u32::MAX)) as u32;
        self.cause = d.cause;
        self.considered = d.considered;
        if !matches!(d.activity, Activity::Walk | Activity::Zoomies) {
            self.v = 0.0;
        }
        self.target_px = None;
        self.legs_left = 0;
        self.pause_until = 0.0;
        match d.activity {
            Activity::Walk => {
                let favourite = self.habits.favourite().filter(|_| d.variant == 3);
                self.target_px = Some(match favourite {
                    Some(spot) => spot * self.walk_px,
                    None => {
                        // A wander has up to three legs; a walk to his spot is direct.
                        self.legs_left = self.rng.below(3);
                        self.waypoint()
                    }
                });
            }
            Activity::Zoomies => {
                self.target_px = Some(self.somewhere_else(0.3));
                if self.rng.chance(0.5) {
                    self.voice("bark", 0.7, now);
                }
            }
            Activity::Lie | Activity::Sleep | Activity::Sit => {
                self.habits.note(self.x_frac(), 1.0);
                if d.activity == Activity::Lie && self.rng.chance(0.3) {
                    self.voice("sigh", 0.4, now);
                }
            }
            Activity::Greet => self.voice("bark", 0.6 + 0.4 * self.mood.arousal, now),
            // A short, soft woof: an invitation, not an alarm.
            Activity::Invite => self.voice("bark", 0.4, now),
            Activity::PlayBow => {
                if self.rng.chance(0.4) {
                    self.voice("bark", 0.5, now);
                }
            }
            // Offering a paw because he was asked is not a bid for attention.
            Activity::SeekAttention if !self.performing => {
                self.last_asked = now;
                // Unanswered, he waits twice as long before trying again (up to six hours).
                self.ask_patience = (self.ask_patience * 2.0).min(18.0);
                self.voice("whine", 0.35, now);
            }
            Activity::Yawn => self.voice("yawn", 0.5, now),
            Activity::Sniff => self.voice("sniff", 0.4, now),
            Activity::Shake => self.voice("shake", 0.6, now),
            Activity::Eat => self.voice("eat", 0.5, now),
            Activity::Drink => self.voice("drink", 0.5, now),
            _ => {}
        }
    }

    /// Close the current activity: apply what it did for him and log it.
    fn finish(&mut self, now: f64) {
        let was_performing = self.performing;
        self.performing = false;
        let secs = now - self.started;
        if self.started == 0.0 || secs < 0.3 {
            return;
        }
        let done = if self.planned > 0.0 { (secs / self.planned).clamp(0.0, 1.0) } else { 1.0 };
        let n = &mut self.needs;
        match self.activity {
            Activity::Stretch => n.stiffness *= 1.0 - 0.9 * done,
            Activity::Yawn => n.stiffness = (n.stiffness - 0.1 * done).max(0.0),
            Activity::Scratch => n.itch = (n.itch - 0.7 * done).max(0.0),
            Activity::Groom => n.itch = (n.itch - 0.5 * done).max(0.0),
            Activity::Shake => {
                n.itch = (n.itch - 0.35 * done).max(0.0);
                n.stiffness = (n.stiffness - 0.3 * done).max(0.0);
            }
            Activity::Sniff => n.boredom = (n.boredom - 0.25 * done).max(0.0),
            Activity::Roll => {
                n.itch = (n.itch - 0.3 * done).max(0.0);
                n.boredom = (n.boredom - 0.2 * done).max(0.0);
            }
            Activity::Greet => n.social = (n.social - 0.3 * done).max(0.0),
            Activity::Sleep => {
                // A natural nap, not the sleep the person asked for or a trick he was told.
                if !was_performing && self.cause != "you sent him to sleep" {
                    self.out.push(journal("napped", json!({ "secs": secs })));
                }
            }
            Activity::Eat if done > 0.8 => {
                n.hunger = 0.05;
                if self.food_out {
                    self.food_out = false;
                } else {
                    // He helped himself; nobody had to fill the bowl for him (D-067).
                    self.out.push(journal("self_fed", Value::Null));
                }
                self.mood.lift(0.1, 0.0);
            }
            Activity::Drink if done > 0.8 => {
                n.thirst = 0.05;
                if self.water_out {
                    self.water_out = false;
                } else {
                    self.out.push(journal("self_drank", Value::Null));
                }
            }
            _ => {}
        }
        self.memory.note(now, self.activity, self.variant);
        self.out.push(Output::Behaved(Record {
            ts: self.started,
            activity: self.activity,
            variant: self.variant,
            secs,
            intensity: self.intensity,
            cause: self.cause.clone(),
            x_frac: self.x_frac(),
        }));
    }

    /// Makes a sound, unless quiet mode, the hour, or his own restraint says no.
    fn voice(&mut self, kind: &'static str, intensity: f64, now: f64) {
        if self.settings.quiet || now < self.hushed_until {
            return;
        }
        if matches!(kind, "bark" | "whine") {
            while self.loud_sounds.front().is_some_and(|t| now - t > SOUND_WINDOW_SECS) {
                self.loud_sounds.pop_front();
            }
            if night_pressure(self.hour - self.settings.night_shift_hours) > 0.3 || self.loud_sounds.len() >= LOUD_SOUNDS_PER_WINDOW {
                return;
            }
            self.loud_sounds.push_back(now);
        }
        self.out.push(Output::Vocalize { kind, intensity });
    }

    pub fn apply(&mut self, cmd: Command, now: f64) -> Vec<Output> {
        if self.at_park
            && matches!(&cmd, Command::Pet | Command::Praise | Command::Feed | Command::Water | Command::Play | Command::Sleep | Command::Wake)
        {
            self.come_back_from_park(now);
        }
        match cmd {
            Command::Hide { minutes } => {
                self.settings.hidden_until = Some(match minutes {
                    Some(m) if m > 0.0 => (now + m * 60.0) as i64,
                    _ => i64::MAX,
                });
                self.out.push(journal("hidden", json!({ "minutes": minutes })));
            }
            Command::Show => {
                if self.settings.hidden_until.take().is_some() {
                    self.out.push(journal("shown", json!({ "reason": "user" })));
                }
            }
            Command::Sleep => {
                self.settings.asleep_by_user = true;
                if self.activity != Activity::Sleep {
                    self.finish(now);
                    self.begin(Activity::Sleep, "you sent him to sleep", now);
                }
                self.out.push(journal("sent_to_sleep", Value::Null));
            }
            Command::Wake => {
                self.settings.asleep_by_user = false;
                if self.activity == Activity::Sleep {
                    self.finish(now);
                    self.begin(Activity::Stand, "you woke him", now);
                }
                self.out.push(journal("woken", Value::Null));
            }
            Command::Privacy(on) => {
                if self.settings.privacy_mode != on {
                    self.settings.privacy_mode = on;
                    if on {
                        self.patterns.pause();
                        self.signal_patterns.pause();
                        // FR-SENSE-7: privacy mode clears the context note and the glance.
                        self.clear_observations();
                    }
                    self.out.push(journal("privacy_mode", json!({ "on": on })));
                }
            }
            Command::Quiet(on) => {
                if self.settings.quiet != on {
                    self.settings.quiet = on;
                    self.out.push(journal("quiet_mode", json!({ "on": on })));
                }
            }
            Command::Pet => {
                self.life.pets += 1;
                let missed_you = self.needs.social > 0.6;
                self.needs.social = (self.needs.social - 0.35).max(0.0);
                self.mood.lift(0.12, 0.25);
                self.attended = 1.0;
                self.ask_patience = 1.0;
                // Being petted, often, is what makes an affectionate dog.
                drift(&mut self.personality.affection, true, 0.003);
                drift(&mut self.personality.sociability, true, 0.002);
                self.habits.note(self.x_frac(), 2.0);
                let asleep = self.activity == Activity::Sleep;
                // A pat on a sleeping dog mostly earns a stir; it wakes him only if he was nearly done.
                if asleep && !self.settings.asleep_by_user && self.needs.fatigue <= 0.2 {
                    self.finish(now);
                    self.begin(Activity::Greet, "you woke him with a pat", now);
                } else if !asleep && missed_you {
                    self.greet_urge = 1.0;
                }
                if self.activity != Activity::Sleep {
                    let secs = self.rng.range(2.5, 4.5);
                    self.look_at_you(secs, now);
                }
                self.out.push(journal("petted", json!({ "total": self.life.pets })));
            }
            Command::Praise => {
                self.needs.social = (self.needs.social - 0.2).max(0.0);
                self.mood.lift(0.2, 0.15);
                self.attended = 1.0;
                self.ask_patience = 1.0;
                drift(&mut self.personality.confidence, true, 0.004);
                if self.activity != Activity::Sleep {
                    let secs = self.rng.range(2.0, 4.0);
                    self.look_at_you(secs, now);
                }
                self.out.push(journal("praised", Value::Null));
            }
            Command::Feed => {
                self.food_out = true;
                self.reconsider(now);
                self.out.push(journal("fed", Value::Null));
            }
            Command::Water => {
                self.water_out = true;
                self.reconsider(now);
                self.out.push(journal("watered", Value::Null));
            }
            Command::Play => {
                self.perform_as(Activity::PlayBow, 0, 4.0, "you offered to play", now);
                self.needs.boredom = (self.needs.boredom - 0.55).max(0.0);
                self.needs.social = (self.needs.social - 0.10).max(0.0);
                self.mood.lift(0.18, 0.25);
                self.attended = 1.0;
                self.ask_patience = 1.0;
                self.out.push(journal("played", Value::Null));
            }
            Command::DragTo { x_frac } => {
                if !self.dragging && matches!(self.activity, Activity::Walk | Activity::Zoomies) {
                    self.finish(now);
                    self.begin(Activity::Stand, "you picked him up", now);
                }
                self.dragging = true;
                self.target_px = None;
                self.v = 0.0;
                self.x_px = x_frac.clamp(0.0, 1.0) * self.walk_px;
            }
            Command::DragEnd => {
                if self.dragging {
                    self.dragging = false;
                    // Being put somewhere counts towards where he thinks he belongs.
                    self.habits.note(self.x_frac(), 1.0);
                    self.out.push(journal("moved_by_user", json!({ "x_frac": self.x_frac() })));
                }
            }
            Command::SetScreen { walk_px } => {
                // Keep his place proportionally when the screen changes.
                let width = walk_px.max(1.0);
                let ratio = width / self.walk_px;
                self.x_px *= ratio;
                self.target_px = self.target_px.map(|t| t * ratio);
                self.walk_px = width;
            }
            Command::SetAdultDays(days) => {
                self.settings.adult_days = days.max(1.0);
                self.out.push(journal("setting", json!({ "adult_days": self.settings.adult_days })));
            }
            Command::SetSize(px) => {
                self.settings.size_px = px.clamp(120.0, 600.0);
                self.out.push(journal("setting", json!({ "size_px": self.settings.size_px })));
            }
            Command::Sense { source, on } => {
                if self.settings.senses.set(&source, on) {
                    if source == "desktop" && !on {
                        self.patterns.pause();
                    }
                    if (source == "desktop" || source == "accessibility") && !on {
                        self.signal_patterns.pause();
                    }
                    self.out.push(journal("sense", json!({ "source": source, "on": on })));
                }
            }
            Command::StayInFullscreen(on) => self.settings.stay_in_fullscreen = on,
            Command::VisionModel(model) => self.settings.vision_model = model,
            Command::LanguageModel(model) => self.settings.language_model = model,
            Command::AudioModel(model) => self.settings.audio_model = model,
            Command::Rename(name) => {
                self.identity.name = name;
                self.out.push(journal("setting", json!({ "name": self.identity.name })));
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Something was said to him. What he makes of it depends on what he has learned.
    pub fn hear(&mut self, heard: Heard, now: f64) -> Vec<Output> {
        if self.at_park {
            // He is not at the desk to hear a cue: calling his name brings him home, and
            // anything else waits until he is back.
            if matches!(heard, Heard::Called) {
                self.come_back_from_park(now);
            } else {
                return std::mem::take(&mut self.out);
            }
        }
        self.attended = 1.0;
        self.ask_patience = 1.0;
        self.mood.confusion = 0.0;
        let asleep = self.activity == Activity::Sleep;
        match heard {
            Heard::Cue(cue) => {
                if asleep {
                    // Only being called or told to wake gets through to a sleeping dog.
                    if matches!(cue.as_str(), "wake" | "come") && !self.settings.asleep_by_user {
                        self.finish(now);
                        self.begin(Activity::Stand, "you woke him", now);
                        self.look("you", 3.0, now);
                    }
                    return std::mem::take(&mut self.out);
                }
                // A tired or over-excited dog has less attention to give.
                let focus = (1.0 - 0.5 * self.needs.fatigue - 1.6 * (self.mood.arousal - 0.75).max(0.0)).clamp(0.2, 1.0);
                match self.training.hear(&cue, &TRICKS, focus, now, &mut self.rng) {
                    Response::Does(trick) => {
                        self.perform(&trick, &cue, now);
                        // D-070: he turns toward where the cue came from (the person in front)
                        // when he understands it; the "look" trick already set its own gaze.
                        if trick != "look" {
                            self.look("screen", 2.0, now);
                        }
                    }
                    Response::Puzzled => self.puzzle(now),
                }
            }
            Heard::Praise | Heard::Treat | Heard::Approval => {
                let (amount, lift) = match heard {
                    Heard::Treat => (0.30, 0.25),
                    Heard::Praise => (0.18, 0.2),
                    _ => (0.10, 0.08),
                };
                self.needs.social = (self.needs.social - 0.2).max(0.0);
                self.mood.lift(lift, 0.15);
                drift(&mut self.personality.confidence, true, 0.004);
                // If a cue came just before, this is about that: his answer to it, or what he was doing anyway.
                let doing = if self.performing { None } else { trick_for(self.activity) };
                if let Some((cue, trick, strength)) = self.training.reward(amount, doing, &TRICKS, now) {
                    self.out.push(journal("reinforced", json!({ "cue": cue, "trick": trick, "strength": (strength * 100.0).round() / 100.0 })));
                }
                if heard == Heard::Treat {
                    self.needs.hunger = (self.needs.hunger - 0.05).max(0.0);
                    self.voice("eat", 0.4, now);
                }
                if !asleep {
                    let secs = self.rng.range(2.0, 4.0);
                    self.look("you", secs, now);
                }
                self.out.push(journal(if heard == Heard::Treat { "treated" } else { "praised" }, Value::Null));
            }
            Heard::Correction => {
                if let Some((cue, trick, strength)) = self.training.correct(&TRICKS, now) {
                    self.out.push(journal("corrected", json!({ "cue": cue, "trick": trick, "strength": (strength * 100.0).round() / 100.0 })));
                }
                // He takes it in without being crushed by it.
                self.mood.valence = (self.mood.valence - 0.05).max(-0.2);
                if self.performing && !asleep {
                    self.finish(now);
                    self.perform_as(Activity::Stand, 0, 4.0, "you said no", now);
                }
                if !asleep {
                    self.look("you", 3.0, now);
                }
            }
            Heard::Stop => {
                if !asleep {
                    // Whatever it was, he will not start it again for half an hour.
                    self.inhibited = Some((self.activity, now + 1800.0));
                    self.out.push(journal("told_to_stop", json!({ "activity": self.activity })));
                    self.finish(now);
                    self.perform_as(Activity::Sit, 0, 8.0, "you told him to stop", now);
                    self.look("you", 3.0, now);
                }
            }
            Heard::Quiet => {
                self.hushed_until = now + 1800.0;
                self.out.push(journal("hushed", json!({ "minutes": 30 })));
            }
            Heard::Remember(text) => {
                self.take_to_heart(&text);
                self.out.push(Output::Remember(text));
                if !asleep {
                    self.look("you", 3.0, now);
                }
            }
            Heard::Teach { cue, trick } => {
                let cue = language::normalise(&cue);
                if TRICKS.contains(&trick.as_str()) && !cue.is_empty() {
                    self.training.teach(&cue, &trick);
                    self.out.push(journal("taught", json!({ "cue": cue, "trick": trick })));
                } else {
                    self.puzzle(now);
                }
            }
            // With nothing on offer, "yes" is plain approval and "not now" needs no answer;
            // when there is an offer, the daemon takes these before they reach here.
            Heard::Yes | Heard::Always => {
                if let Some((cue, trick, strength)) = self.training.reward(0.10, None, &TRICKS, now) {
                    self.out.push(journal("reinforced", json!({ "cue": cue, "trick": trick, "strength": (strength * 100.0).round() / 100.0 })));
                }
                if !asleep {
                    self.look("you", 2.5, now);
                }
            }
            Heard::NotNow | Heard::NoHelp | Heard::Task { .. } => {
                // A request for the computer is carried out elsewhere; here he just gives you his attention.
                if !asleep {
                    self.look("you", 3.0, now);
                }
            }
            Heard::Called => self.notice_name(now),
            Heard::Chat => {
                if !asleep {
                    let secs = self.rng.range(2.5, 4.5);
                    self.look("you", secs, now);
                    self.mood.lift(0.03, 0.08);
                }
            }
            Heard::Unknown => {
                if !asleep {
                    self.puzzle(now);
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    /// The start of a habit he knows: offer to do the next step. At most one offer
    /// every ten minutes, and no more than hourly about the same habit; never while
    /// privacy mode is on, the desktop sense is off, to an empty room, while asleep,
    /// in quiet mode, at night, over a full-screen or overview screen, while typing or
    /// when he reads you as busy.
    /// Whether any offer (an application habit or a workflow draft) was made in the last ten
    /// minutes; both kinds share the one gap (FR-PAT-2).
    fn offer_gap_open(&self, now: f64) -> bool {
        let latest = self.patterns.latest_offer().unwrap_or(0.0).max(self.workflows.learning().latest_offer());
        latest > 0.0 && now - latest < 600.0
    }

    fn maybe_offer_help(&mut self, now: f64) {
        if self.settings.privacy_mode || !self.settings.senses.desktop {
            self.patterns.pause();
            return;
        }
        if let Some(habit) = self.patterns.settle(now) {
            self.out.push(journal("habit_noticed", json!({ "apps": habit.apps, "times": habit.times, "days": habit.days })));
        }
        let night = night_pressure(self.hour - self.settings.night_shift_hours) > 0.3;
        let typing = self.typing.as_ref().is_some_and(|(at, _, _)| now - at < 15.0);
        if self.user_away
            || self.activity == Activity::Sleep
            || self.settings.quiet
            || self.fullscreen
            || self.overview
            || typing
            || self.busy >= 0.7
            || night
            || self.offer_gap_open(now)
        {
            return;
        }
        let Some((habit, app)) = self.patterns.anticipate(now) else { return };
        let Some(record) = self.patterns.habit_mut(&habit) else { return };
        if now - record.last_offer < 3600.0 {
            return;
        }
        record.last_offer = now;
        let standing = record.standing_yes;
        if !standing {
            self.finish(now);
            self.begin(Activity::Invite, "he has seen what you are doing and wants to help", now);
        }
        self.look("you", 4.0, now);
        self.out.push(Output::Offer { habit, app, standing });
    }

    /// How the user answered an offer about a habit. Yes is remembered, no is respected:
    /// three refusals, or one "don't help me with this", and he never offers it again.
    pub fn offer_answered(&mut self, habit: Option<&str>, answer: Answer, now: f64) -> Vec<Output> {
        if let Some(record) = habit.and_then(|key| self.patterns.habit_mut(key)) {
            match answer {
                Answer::Yes => record.accepted += 1,
                Answer::Always => {
                    record.accepted += 1;
                    record.standing_yes = true;
                }
                Answer::No => {
                    record.declined += 1;
                    record.never = record.declined >= 3;
                    record.standing_yes = false;
                }
                Answer::Never => {
                    record.declined += 1;
                    record.never = true;
                    record.standing_yes = false;
                }
                Answer::Ignored => {}
            }
        }
        match answer {
            Answer::Yes | Answer::Always => {
                self.mood.lift(0.15, 0.15);
                self.look("you", 2.5, now);
            }
            Answer::No | Answer::Never => {
                // He takes no for an answer and settles, without sulking.
                if self.activity == Activity::Invite {
                    self.finish(now);
                    self.begin(Activity::Sit, "you said no thanks", now);
                }
            }
            Answer::Ignored => {}
        }
        self.out.push(journal("offer_answered", json!({ "habit": habit, "answer": format!("{answer:?}").to_lowercase() })));
        std::mem::take(&mut self.out)
    }

    /// Records one finished observed routine shape (D-066): application switches and edits to
    /// allowed accessible fields, semantic only and never typed text. When it becomes a habit
    /// and the moment allows, he offers to prepare a workflow draft; the journal notes the
    /// habit once.
    pub fn learn_shape(&mut self, steps: Vec<WorkflowStep>, now: f64) -> Vec<Output> {
        let Ok(steps) = crate::workflow::clean_draft_steps(steps) else { return Vec::new() };
        let key = crate::workflow::shape_key(&steps);
        let update = self.workflows.learning_mut().record(&key, &steps, now);
        if update.became_habit
            && let Some(record) = self.workflows.learning().shape(&key).cloned()
        {
            self.out.push(journal("shape_noticed", json!({ "times": record.times, "days": record.days })));
        }
        self.maybe_offer_workflow(&key, &steps, now);
        std::mem::take(&mut self.out)
    }

    /// Offers a workflow draft from a habit shape, with the same gating as an application-order
    /// offer (D-023, FR-PAT-2): never in privacy, quiet, away, asleep, over a full screen,
    /// at night, while typing or busy; at most one offer in ten minutes and one about the same
    /// shape per hour; not after it was accepted, refused three times or silenced.
    fn maybe_offer_workflow(&mut self, key: &str, steps: &[WorkflowStep], now: f64) {
        if self.settings.privacy_mode || !self.settings.senses.desktop || !self.settings.senses.accessibility || !self.settings.senses.context {
            return;
        }
        let night = night_pressure(self.hour - self.settings.night_shift_hours) > 0.3;
        let typing = self.typing.as_ref().is_some_and(|(at, _, _)| now - at < 15.0);
        if self.user_away
            || self.activity == Activity::Sleep
            || self.settings.quiet
            || self.fullscreen
            || self.overview
            || typing
            || self.busy >= 0.7
            || night
        {
            return;
        }
        let Some(record) = self.workflows.learning().shape(key).cloned() else { return };
        // Only three refusals or one "never" stop a shape (FR-PAT-2).
        if !record.is_habit() || record.never || record.declined >= 3 {
            return;
        }
        // A saved routine or a waiting draft of the same shape already covers it.
        if self.workflows.has_shape(key) {
            return;
        }
        if record.standing_yes {
            // "Always prepare it": a recurrence prepares the draft again without asking; it is
            // still never installed or run silently.
            if let Ok(Some(draft)) = self.workflows.add_draft(steps.to_vec(), now) {
                self.out.push(journal("workflow_draft", json!({ "id": draft.id })));
                self.mood.lift(0.05, 0.1);
            }
            return;
        }
        if self.offer_gap_open(now) {
            return;
        }
        if record.last_offer > 0.0 && now - record.last_offer < 3600.0 {
            return;
        }
        self.workflows.learning_mut().mark_offered(key, now);
        if self.activity != Activity::Sleep {
            self.finish(now);
            self.begin(Activity::Invite, "he saw a routine he could prepare", now);
        }
        self.look("you", 4.0, now);
        self.out.push(Output::WorkflowOffer { key: key.to_string(), steps: steps.to_vec() });
    }

    /// How the person answered a workflow-draft offer. Yes or always prepares a draft for the
    /// Workflows page (never installed or run silently); no and never follow the habit rules.
    pub fn answer_workflow_offer(&mut self, key: &str, answer: Answer, now: f64) -> Vec<Output> {
        self.workflows.learning_mut().answer(key, answer);
        match answer {
            Answer::Yes | Answer::Always => {
                self.mood.lift(0.15, 0.15);
                self.look("you", 2.5, now);
                if let Some(steps) = self.workflows.learning().shape(key).map(|record| record.steps.clone())
                    && let Ok(Some(draft)) = self.workflows.add_draft(steps, now)
                {
                    self.out.push(journal("workflow_draft", json!({ "id": draft.id })));
                }
            }
            Answer::No | Answer::Never => {
                if self.activity == Activity::Invite {
                    self.finish(now);
                    self.begin(Activity::Sit, "you said no thanks", now);
                }
            }
            Answer::Ignored => {}
        }
        self.out.push(journal("workflow_offer_answered", json!({ "answer": format!("{answer:?}").to_lowercase() })));
        std::mem::take(&mut self.out)
    }

    /// Routine drafts prepared from watched shapes, newest last.
    pub fn workflow_drafts(&self) -> &[crate::workflow::WorkflowDraft] {
        &self.workflows.drafts
    }

    pub fn dismiss_workflow_draft(&mut self, id: u64) -> bool {
        self.workflows.dismiss_draft(id)
    }

    /// He is waiting for you to say yes or no to something: sitting, eyes on you.
    pub fn await_answer(&mut self, now: f64) -> Vec<Output> {
        if self.activity != Activity::Sleep && self.activity != Activity::Invite {
            self.finish(now);
            self.perform_as(Activity::Sit, 0, 20.0, "he is waiting for your answer", now);
        }
        self.look("you", 4.0, now);
        std::mem::take(&mut self.out)
    }

    /// Something he did for you on the computer finished (D-070): he looks at the person on
    /// success; a failed action gets a small ear-drop look, not the puzzled head tilt.
    pub fn task_done(&mut self, worked: bool, now: f64) -> Vec<Output> {
        if worked {
            self.mood.lift(0.12, 0.2);
            self.look("you", 3.0, now);
        } else if self.activity != Activity::Sleep {
            self.mood.valence = (self.mood.valence - 0.03).max(-0.2);
            self.look("down", 1.5, now);
        }
        std::mem::take(&mut self.out)
    }

    /// His name is a recall, not a trick. The first call gets a bright greeting;
    /// after that he comes to the middle of the screen and sits. A name called while
    /// he is asleep wakes him, unless the user deliberately sent him to sleep.
    fn notice_name(&mut self, now: f64) {
        if self.activity == Activity::Sleep && self.settings.asleep_by_user {
            return;
        }
        self.life.name_calls += 1;
        self.out.push(journal("called", json!({ "total": self.life.name_calls })));
        if self.activity == Activity::Sleep {
            self.finish(now);
            self.perform_as(Activity::Stand, 0, 4.0, "you called his name", now);
            self.look("you", 3.5, now);
            return;
        }
        if self.life.name_calls == 1 {
            self.finish(now);
            self.perform_as(Activity::Greet, 0, 4.0, "you called his name", now);
            self.look("you", 3.5, now);
        } else {
            let name = self.identity.name.clone();
            self.perform("come", &name, now);
            self.look("you", 3.0, now);
        }
    }

    /// He did not understand: he looks at you and tilts his head.
    fn puzzle(&mut self, now: f64) {
        self.mood.confusion = 1.0;
        self.look("you", 3.5, now);
    }

    /// Does a trick because he was asked.
    fn perform(&mut self, trick: &str, cue: &str, now: f64) {
        let because = format!("you said \u{201c}{cue}\u{201d}");
        self.finish(now);
        match trick {
            "come" => {
                // Without a camera, "here" is the middle of the screen.
                self.perform_as(Activity::Walk, 1, 0.0, &because, now);
                self.target_px = Some(self.walk_px * 0.5);
                self.legs_left = 0;
                self.sit_on_arrival = true;
            }
            "sit" => self.perform_as(Activity::Sit, 0, 12.0, &because, now),
            "down" => self.perform_as(Activity::Lie, 0, 15.0, &because, now),
            "stand" | "wake" => self.perform_as(Activity::Stand, 2, 6.0, &because, now),
            "stay" => {
                // Holds whatever he is doing a while longer.
                self.performing = true;
                self.ends = self.ends.max(now) + 15.0;
            }
            "sleep" => self.perform_as(Activity::Sleep, 2, 0.0, &because, now),
            "speak" => {
                self.perform_as(Activity::Stand, 2, 3.0, &because, now);
                self.voice("bark", 0.7, now);
            }
            "paw" => self.perform_as(Activity::SeekAttention, 1, 6.0, &because, now),
            "spin" => self.perform_as(Activity::TailChase, 0, 3.5, &because, now),
            "roll_over" => self.perform_as(Activity::Roll, 0, 5.0, &because, now),
            "bow" => self.perform_as(Activity::PlayBow, 0, 3.0, &because, now),
            "shake" => self.perform_as(Activity::Shake, 0, 2.0, &because, now),
            "stretch" => self.perform_as(Activity::Stretch, 0, 4.0, &because, now),
            "play" => {
                self.perform_as(Activity::PlayBow, 0, 3.0, &because, now);
                self.needs.boredom = (self.needs.boredom + 0.4).min(1.0);
            }
            "look" => {
                self.perform_as(Activity::Stand, 2, 5.0, &because, now);
                self.look("screen", 4.0, now);
            }
            _ => self.puzzle(now),
        }
    }

    fn perform_as(&mut self, activity: Activity, variant: u8, secs: f64, because: &str, now: f64) {
        self.performing = true;
        self.start(Decision { activity, variant, secs, intensity: 0.8, cause: because.to_string(), considered: Vec::new() }, now);
    }

    /// A few things he is told change how he lives, not just what he knows.
    fn take_to_heart(&mut self, text: &str) {
        let said = language::normalise(text);
        let late = ["work late", "working late", "stay up late", "night owl", "شب ها کار", "شبها کار", "تا دیروقت", "دیر میخوابم"];
        if late.iter().any(|phrase| said.contains(&language::normalise(phrase))) {
            // Then his night starts two hours later too.
            self.settings.night_shift_hours = 2.0;
            self.out.push(journal("preference", json!({ "night_shift_hours": 2.0 })));
        }
    }

    /// Forgets the ephemeral observations (a glance summary, the typing note); nothing on
    /// disk holds them. Privacy mode calls this, and so does the panel's Clear button.
    pub fn clear_observations(&mut self) {
        self.glimpse = None;
        self.typing = None;
        self.context_note = None;
        self.typing_look_pending = false;
        self.signal_patterns.pause();
    }

    /// Forgets the context note and the typing signal, when the context sense or the desktop
    /// sense turns off.
    pub fn clear_context_note(&mut self) {
        self.context_note = None;
        self.typing = None;
        self.typing_look_pending = false;
    }

    /// The screen glance summary while it is fresh: kept for 300 seconds at most (FR-SENSE-3).
    pub fn last_glance(&self, now: f64) -> Option<String> {
        self.glimpse.as_ref().filter(|(at, _)| now - at < GLANCE_TTL_SECS).map(|(_, what)| what.clone())
    }

    /// The memory-only context note while it is fresh: kept for 120 seconds at most (FR-SENSE-6).
    pub fn last_context(&self, now: f64) -> Option<ContextReport> {
        self.context_note.as_ref().filter(|(at, ..)| now - at < CONTEXT_TTL_SECS).map(|(at, app, kind, words, chars)| ContextReport {
            app: app.clone(),
            kind: kind.clone(),
            words: *words,
            chars: *chars,
            age_secs: (now - at).max(0.0).floor() as u64,
        })
    }

    /// Takes in something perceived. Ignored unless that sense is allowed and privacy mode is off.
    pub fn sense(&mut self, stimulus: Stimulus, now: f64) -> Vec<Output> {
        let allowed = self.settings.senses.get(stimulus.source()) == Some(true)
            && (!matches!(stimulus, Stimulus::Glimpse { .. }) || (self.settings.senses.glances && self.settings.senses.screen))
            // FR-SENSE-8: the context path never reports while the desktop sense is off.
            && (!matches!(stimulus, Stimulus::Typing { .. }) || self.settings.senses.desktop);
        if self.settings.privacy_mode || !allowed {
            if matches!(stimulus, Stimulus::Focus { .. }) {
                self.patterns.pause();
            }
            return Vec::new();
        }
        match stimulus {
            Stimulus::UserIdle(secs) => {
                // A running impression of how steadily you are working (settles over a couple of minutes).
                let active = if secs < 3.0 { 1.0 } else { 0.0 };
                self.busy += (active - self.busy) * 0.02;
                self.idle_secs = secs;
                if !self.user_away && secs >= AWAY_AFTER_SECS {
                    self.left(now - secs);
                } else if self.user_away && !self.locked && secs < 5.0 {
                    self.came_back(now);
                }
            }
            Stimulus::Locked(on) => {
                let was_locked = std::mem::replace(&mut self.locked, on);
                if on && !self.user_away {
                    self.left(now);
                } else if was_locked && !on && self.user_away {
                    self.came_back(now);
                }
            }
            Stimulus::Fullscreen(on) => self.fullscreen = on,
            Stimulus::Overview(on) => self.overview = on,
            Stimulus::Click { .. } => {
                // A click is activity, not content. Keep it for the context layer; it
                // must not become a screen or keyboard record.
                self.attended = 1.0;
            }
            Stimulus::Focus { app } => {
                if let Some(recording) = self.recording.as_mut() {
                    recording.observe(&app, now);
                }
                if let Some(habit) = self.patterns.focus(&app, now) {
                    // He has worked out something about how you work; for now he just perks up at it.
                    self.mood.lift(0.05, 0.1);
                    self.look("screen", 2.0, now);
                    self.out.push(journal("habit_noticed", json!({ "apps": habit.apps, "times": habit.times, "days": habit.days })));
                }
                let typing = self.typing.as_ref().is_some_and(|(at, _, _)| now - at < 15.0);
                if self.patterns.in_habit(&app)
                    && now - self.last_routine_greet > ROUTINE_GREET_EVERY
                    && !self.settings.quiet
                    && !self.user_away
                    && !self.fullscreen
                    && !self.overview
                    && !typing
                    && self.busy < 0.7
                {
                    // The start of a routine he has learned is a good moment to say hello.
                    self.greet_urge = self.greet_urge.max(0.55);
                    self.last_routine_greet = now;
                    self.out.push(journal("routine_greeting", json!({ "app": app })));
                }
            }
            Stimulus::Notification { .. } => {
                if self.activity != Activity::Sleep && !self.user_away {
                    let secs = self.rng.range(1.5, 3.0);
                    self.look("notification", secs, now);
                }
            }
            Stimulus::Presence(here) => {
                if here && self.user_away && !self.locked {
                    self.came_back(now);
                } else if !here && !self.user_away && self.idle_secs > 60.0 {
                    // Sitting still at the keyboard looks like an empty room to the camera; typing says otherwise.
                    self.left(now);
                }
            }
            Stimulus::Sound { level } => {
                if level > 0.6 && now - self.last_startle > 20.0 {
                    self.last_startle = now;
                    self.mood.lift(0.0, 0.25 * level);
                    let dozing = self.activity == Activity::Sleep && self.needs.fatigue < 0.35 && !self.settings.asleep_by_user;
                    if dozing {
                        self.finish(now);
                        self.begin(Activity::Stand, "a noise woke him", now);
                    }
                    if self.activity != Activity::Sleep {
                        self.look("sound", 2.5, now);
                    }
                }
            }
            Stimulus::Glimpse { summary } => {
                self.glimpse = Some((now, summary));
                self.needs.boredom = (self.needs.boredom - 0.1).max(0.0);
                if self.activity != Activity::Sleep {
                    self.look("screen", 2.5, now);
                }
            }
            Stimulus::Load(level) => self.load = level,
            Stimulus::Typing { app, kind, words, chars } => {
                // He knows only that you are typing, roughly what kind of thing, and
                // for how long. The text stays in the daemon's short-lived note.
                self.typing = Some((now, kind.clone(), words));
                self.context_note = Some((now, app, kind, words, chars));
                self.typing_look_pending = true;
                self.busy += (1.0 - self.busy) * 0.25;
            }
        }
        std::mem::take(&mut self.out)
    }

    fn left(&mut self, since: f64) {
        self.user_away = true;
        self.away_since = since;
        self.out.push(journal("user_away", Value::Null));
    }

    fn came_back(&mut self, now: f64) {
        let away_secs = now - self.away_since;
        self.user_away = false;
        self.ask_patience = 1.0;
        if away_secs > AWAY_AFTER_SECS {
            self.greet_urge = 1.0;
        } else if self.activity != Activity::Sleep {
            self.look("you", 2.5, now);
        }
        self.out.push(journal("user_back", json!({ "away_secs": away_secs })));
    }

    fn look(&mut self, at: &'static str, secs: f64, now: f64) {
        self.last_glance = now + secs;
        self.out.push(Output::Look { at, secs });
    }

    /// Something changed that he should respond to: cut a rest short.
    fn reconsider(&mut self, now: f64) {
        let resting = matches!(self.activity, Activity::Stand | Activity::Sit | Activity::Lie);
        if resting && !self.settings.asleep_by_user {
            self.ends = now;
        }
    }

    pub fn snapshot(&self, now: f64) -> StateMsg {
        let maturity = self.maturity(now);
        StateMsg {
            name: self.identity.name.clone(),
            activity: self.activity,
            variant: self.variant,
            intensity: self.intensity,
            started: self.started,
            planned_secs: self.planned,
            seed: self.seed,
            x_frac: self.x_frac(),
            speed_px: self.v,
            facing: self.facing,
            hidden: self.settings.hidden_until.is_some(),
            privacy: self.settings.privacy_mode,
            quiet: self.settings.quiet,
            growth: model::growth(maturity),
            scale: self.scale(now),
            stage: model::stage(maturity),
            age_days: self.age_secs(now) / model::SECS_PER_DAY,
            size_px: self.settings.size_px,
            // Rounded so that slow drifts do not count as a new state every tick.
            valence: (self.mood.valence * 50.0).round() / 50.0,
            arousal: (self.mood.arousal * 50.0).round() / 50.0,
            sleepiness: (self.needs.fatigue * 50.0).round() / 50.0,
            being_dragged: self.dragging,
            ducked: self.locked || self.overview || (self.fullscreen && !self.settings.stay_in_fullscreen),
            user_here: !self.user_away,
            load: (self.load * 10.0).round() / 10.0,
            confusion: (self.mood.confusion * 10.0).round() / 10.0,
            food_out: self.food_out,
            water_out: self.water_out,
            at_park: self.at_park,
        }
    }

    /// Why he is doing what he is doing, for the user to read.
    pub fn explain(&self, now: f64) -> Value {
        json!({
            "activity": self.activity,
            "variant": self.variant,
            "because": self.cause,
            "for_secs": if self.started > 0.0 { now - self.started } else { 0.0 },
            "also_considered": self.considered,
            "needs": self.needs,
            "emotions": self.mood.emotions(&self.needs, &self.personality),
            "personality": self.personality,
            "favourite_spot": self.habits.favourite(),
            "you": { "away": self.user_away, "busy": (self.busy * 100.0).round() / 100.0 },
            "last_look_at_the_screen": self.last_glance(now),
            "typing": self.typing.as_ref().filter(|(at, _, _)| now - at < 120.0).map(|(at, kind, words)| {
                json!({ "kind": kind, "words": words, "secs_ago": (now - at).max(0.0).round() })
            }),
            "habits_noticed": self.patterns.habits(),
            "workflows": self.workflows.list(),
            "doing_as_asked": self.performing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sim(born_at: i64) -> Sim {
        let mut s = Sim::new(Identity { name: "Buddy".into(), born_at }, Life::default(), Settings::default(), Body::default(), Mind::default(), 42);
        // Most tests are about another part of his life; a park trip is scheduled only where
        // a test sets it explicitly.
        s.next_park_at = Some(f64::INFINITY);
        s
    }

    /// Runs him for a while at four ticks a second, collecting what he produced.
    fn live(s: &mut Sim, from: f64, secs: f64, hour: f64) -> (f64, Vec<Output>) {
        let (mut now, mut all) = (from, Vec::new());
        while now < from + secs {
            now += 0.25;
            all.extend(s.tick(now, hour));
        }
        (now, all)
    }

    #[test]
    fn a_gap_ages_him_without_adding_experience() {
        let mut s = sim(0);
        s.tick(1000.0, 12.0);
        s.tick(1001.0, 12.0);
        assert!((s.life.awake_secs - 1.0).abs() < 1e-9);
        // The computer was off for thirty days.
        let later = 1001.0 + 30.0 * model::SECS_PER_DAY;
        let events = s.tick(later, 12.0);
        assert!(matches!(&events[0], Output::Journal(e) if e.kind == "gap"));
        assert!((s.life.awake_secs - 1.0).abs() < 1e-9, "no experience across the gap");
        assert!(s.snapshot(later).age_days > 30.0, "but he is thirty days older");
        // He is pleased to be back, not reproachful.
        let (_, after) = live(&mut s, later, 5.0, 12.0);
        assert_eq!(s.activity(), Activity::Greet, "{after:?}");
        assert!(s.needs.hunger < 0.61 && s.mood.valence >= 0.55, "{:?} {:?}", s.needs, s.mood);
    }

    #[test]
    fn a_day_of_life_stays_on_screen_and_moves_plausibly() {
        let mut s = sim(0);
        s.apply(Command::SetScreen { walk_px: 2500.0 }, 0.0);
        let (dt, mut now) = (0.05, 10.0);
        let top = s.walk_speed(now) * 3.4;
        let (mut prev_v, mut seen, mut travelled) = (0.0f64, HashSet::new(), 0.0);
        for _ in 0..(86_400.0 / dt) as usize {
            now += dt;
            s.tick(now, (now / 3600.0) % 24.0);
            let st = s.snapshot(now);
            assert!((0.0..=1.0).contains(&st.x_frac));
            assert!(st.speed_px.abs() <= top * 1.02, "never faster than his fastest run");
            // Allowed: normal acceleration, or the last sliver of speed settling as he arrives.
            assert!((st.speed_px - prev_v).abs() <= top * 0.2, "no instant starts or stops");
            travelled += st.speed_px.abs() * dt;
            prev_v = st.speed_px;
            seen.insert(st.activity);
        }
        assert!(seen.len() >= 12, "a day shows most of his repertoire: {seen:?}");
        assert!(travelled > 5000.0);
    }

    #[test]
    fn hiding_for_a_while_ends_on_its_own() {
        let mut s = sim(0);
        s.tick(100.0, 12.0);
        s.apply(Command::Hide { minutes: Some(1.0) }, 100.0);
        assert!(s.snapshot(100.0).hidden);
        let (now, events) = live(&mut s, 100.0, 70.0, 12.0);
        assert!(events.iter().any(|e| matches!(e, Output::Journal(j) if j.kind == "shown")));
        assert!(!s.snapshot(now).hidden);
    }

    #[test]
    fn user_sleep_holds_until_woken_and_dragging_keeps_his_place() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        s.apply(Command::Sleep, 1.0);
        let (now, _) = live(&mut s, 1.0, 6.0 * 3600.0, 12.0);
        assert_eq!(s.activity(), Activity::Sleep, "even fully rested, he stays down until woken");
        s.apply(Command::Wake, now);
        assert_ne!(s.activity(), Activity::Sleep);
        s.apply(Command::DragTo { x_frac: 0.25 }, now);
        s.tick(now + 0.05, 12.0);
        s.apply(Command::DragEnd, now + 0.1);
        assert!((s.body().x_frac - 0.25).abs() < 1e-9);
        // A different monitor width keeps the same relative position.
        s.apply(Command::SetScreen { walk_px: 4000.0 }, now + 0.1);
        assert!((s.body().x_frac - 0.25).abs() < 1e-9);
    }

    #[test]
    fn play_settles_boredom_and_bows() {
        let mut s = sim(0);
        s.needs.boredom = 0.9;
        s.tick(1.0, 12.0);
        s.apply(Command::Play, 1.0);
        assert_eq!(s.activity(), Activity::PlayBow, "a play invitation is a bow");
        assert!(s.needs.boredom < 0.7, "playing should settle the urge: {}", s.needs.boredom);
    }

    #[test]
    fn a_learned_routine_earns_a_greeting_but_not_one_on_every_focus() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        let day = 86_400.0;
        for d in 0..6 {
            for (i, app) in ["terminal", "editor", "browser"].iter().enumerate() {
                s.patterns.focus(app, 1000.0 + day * f64::from(d) + 30.0 * i as f64);
            }
        }
        assert!(s.patterns.in_habit("editor"));
        s.greet_urge = 0.0;
        let first = s.sense(Stimulus::Focus { app: "editor".into() }, 300_000.0);
        assert!(s.greet_urge > 0.5, "a known routine is a right moment to greet");
        assert!(first.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "routine_greeting")));
        s.greet_urge = 0.0;
        let second = s.sense(Stimulus::Focus { app: "editor".into() }, 300_030.0);
        assert_eq!(s.greet_urge, 0.0, "not constantly");
        assert!(!second.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "routine_greeting")));
    }

    #[test]
    fn typing_keeps_him_quiet_company_and_he_looks_up_when_the_burst_ends() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        s.apply(Command::Sense { source: "context".into(), on: true }, 1.0);
        let typing = Stimulus::Typing { app: "gnome-text-editor".into(), kind: "prose".into(), words: 8, chars: 48 };
        let seen = s.sense(typing, 2.0);
        assert!(seen.is_empty(), "the report itself is not an event to show");
        assert!(s.context(2.0).user_typing);
        assert_eq!(behavior::appeal(Activity::SeekAttention, &s.context(2.0)).0, 0.0, "no pestering while you type");
        let (now, outputs) = live(&mut s, 2.0, 22.0, 12.0);
        assert!(!s.context(now).user_typing);
        assert!(!s.typing_look_pending, "the look-up happens once");
        assert!(outputs.iter().any(|output| matches!(output, Output::Look { at: "you", .. })), "after a work burst he looks up at you: {outputs:?}");
    }

    #[test]
    fn he_eats_when_fed_and_is_silent_in_quiet_mode() {
        let mut s = sim(0);
        s.needs.hunger = 0.8;
        s.tick(1.0, 12.0);
        s.apply(Command::Quiet(true), 1.0);
        s.apply(Command::Feed, 1.0);
        let (_, events) = live(&mut s, 1.0, 900.0, 12.0);
        let ate = events.iter().any(|e| matches!(e, Output::Behaved(r) if r.activity == Activity::Eat));
        assert!(ate && s.needs.hunger < 0.2 && !s.snapshot(901.0).food_out, "hunger {}", s.needs.hunger);
        assert!(!events.iter().any(|e| matches!(e, Output::Vocalize { .. })), "quiet mode means no sound at all");
    }

    #[test]
    fn the_size_setting_is_capped_for_the_baked_body() {
        let mut s = sim(0);
        s.apply(Command::SetSize(900.0), 0.0);
        assert_eq!(s.settings.size_px, 600.0);
    }

    #[test]
    fn he_never_barks_at_night_and_rations_his_barks_by_day() {
        let mut s = sim(0);
        s.tick(1.0, 2.0);
        for i in 0..40 {
            s.voice("bark", 1.0, 1.0 + f64::from(i));
        }
        assert!(s.out.is_empty(), "nothing loud at two in the morning");
        s.tick(2.0, 14.0);
        s.out.clear();
        for i in 0..40 {
            s.voice("bark", 1.0, 2.0 + f64::from(i));
        }
        assert_eq!(s.out.len(), LOUD_SOUNDS_PER_WINDOW);
    }

    #[test]
    fn a_sense_that_is_off_or_privacy_mode_perceives_nothing() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        s.sense(Stimulus::Sound { level: 1.0 }, 2.0);
        assert!(s.last_startle < 0.0, "the microphone is off by default");
        s.apply(Command::Sense { source: "microphone".into(), on: true }, 2.0);
        s.apply(Command::Privacy(true), 2.0);
        s.sense(Stimulus::Sound { level: 1.0 }, 3.0);
        s.sense(Stimulus::Locked(true), 3.0);
        assert!(s.last_startle < 0.0 && !s.snapshot(3.0).ducked, "privacy mode shuts every sense");
        s.apply(Command::Privacy(false), 3.0);
        let heard = s.sense(Stimulus::Sound { level: 1.0 }, 4.0);
        assert!(matches!(heard[..], [Output::Look { at: "sound", .. }]), "{heard:?}");
    }

    #[test]
    fn he_notices_you_leave_and_is_glad_when_you_return() {
        let mut s = sim(0);
        let (mut now, _) = live(&mut s, 0.0, 5.0, 12.0);
        assert!(s.snapshot(now).user_here);
        // Twelve minutes without a keypress.
        let gone = s.sense(Stimulus::UserIdle(720.0), now);
        assert!(gone.iter().any(|o| matches!(o, Output::Journal(j) if j.kind == "user_away")) && !s.snapshot(now).user_here);
        let (later, alone) = live(&mut s, now, 1800.0, 12.0);
        assert!(!alone.iter().any(|o| matches!(o, Output::Look { at: "you", .. })), "he does not look for someone who is not there");
        now = later;
        s.sense(Stimulus::UserIdle(0.5), now);
        live(&mut s, now, 3.0, 12.0);
        assert_eq!(s.activity(), Activity::Greet);
    }

    #[test]
    fn he_steps_aside_for_the_lock_screen_and_fullscreen() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        s.sense(Stimulus::Fullscreen(true), 2.0);
        assert!(s.snapshot(2.0).ducked);
        s.apply(Command::StayInFullscreen(true), 2.0);
        assert!(!s.snapshot(2.0).ducked, "unless told to stay");
        s.sense(Stimulus::Locked(true), 3.0);
        assert!(s.snapshot(3.0).ducked && !s.snapshot(3.0).user_here);
        s.sense(Stimulus::Locked(false), 4.0);
        assert!(!s.snapshot(4.0).ducked && s.snapshot(4.0).user_here);
    }

    #[test]
    fn a_loud_noise_wakes_a_dozing_dog_but_a_quiet_one_does_not() {
        let mut s = sim(0);
        s.apply(Command::Sense { source: "microphone".into(), on: true }, 0.0);
        s.tick(1.0, 12.0);
        s.begin(Activity::Sleep, "test", 1.0);
        s.needs.fatigue = 0.2;
        s.sense(Stimulus::Sound { level: 0.3 }, 2.0);
        assert_eq!(s.activity(), Activity::Sleep);
        s.sense(Stimulus::Sound { level: 0.9 }, 3.0);
        assert_eq!(s.activity(), Activity::Stand);
    }

    #[test]
    fn he_learns_a_cue_from_praise_and_then_does_it() {
        let mut s = sim(0);
        let mut now = 1.0;
        s.tick(now, 12.0);
        let sat = |s: &mut Sim, now: &mut f64, praise: bool| {
            let mut times = 0;
            for _ in 0..30 {
                *now += 40.0;
                s.needs.fatigue = 0.1;
                s.mood.arousal = 0.3;
                s.hear(Heard::Cue("sit".into()), *now);
                if s.activity() == Activity::Sit && s.performing {
                    times += 1;
                    if praise {
                        s.hear(Heard::Praise, *now + 2.0);
                    }
                }
                s.tick(*now + 3.0, 12.0);
            }
            times
        };
        sat(&mut s, &mut now, true);
        sat(&mut s, &mut now, true);
        let trained = sat(&mut s, &mut now, false);
        assert!(trained >= 26, "after practice he sits when told: {trained}/30");
        assert!(s.training.strength("sit", "sit", &TRICKS) > 0.9);
    }

    #[test]
    fn an_unknown_word_puzzles_him_and_stop_means_stop() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        let out = s.hear(Heard::Unknown, 2.0);
        assert!(s.snapshot(2.0).confusion > 0.9 && matches!(out[..], [Output::Look { at: "you", .. }]));
        s.begin(Activity::TailChase, "test", 3.0);
        s.hear(Heard::Stop, 4.0);
        assert_eq!(s.activity(), Activity::Sit);
        let (_, after) = live(&mut s, 4.0, 1500.0, 12.0);
        assert!(
            !after.iter().any(|o| matches!(o, Output::Behaved(r) if r.activity == Activity::TailChase && r.ts > 4.0)),
            "not again for half an hour"
        );
    }

    #[test]
    fn his_name_is_a_recall_and_becomes_familiar() {
        let mut s = sim(0);
        s.apply(Command::SetScreen { walk_px: 2000.0 }, 0.0);
        s.tick(1.0, 12.0);
        let first = s.hear(Heard::Called, 2.0);
        assert_eq!(s.life.name_calls, 1);
        assert_eq!(s.activity(), Activity::Greet);
        assert!(first.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "called")));
        let second = s.hear(Heard::Called, 3.0);
        assert_eq!(s.life.name_calls, 2);
        assert!(matches!(s.activity(), Activity::Walk | Activity::Sit), "the second call is a recall");
        assert!(second.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "called")));
    }

    #[test]
    fn he_comes_when_called_and_remembers_what_he_is_told() {
        let mut s = sim(0);
        s.apply(Command::SetScreen { walk_px: 2000.0 }, 0.0);
        s.tick(1.0, 12.0);
        s.training.teach("come", "come");
        let mut now = 1.0;
        while !(s.activity() == Activity::Walk && s.performing) {
            now += 30.0;
            s.tick(now, 12.0);
            s.hear(Heard::Cue("come".into()), now);
        }
        while s.activity() == Activity::Walk {
            now += 0.25;
            s.tick(now, 12.0);
        }
        assert!((s.body().x_frac - 0.5).abs() < 0.01 && s.activity() == Activity::Sit, "at {} doing {:?}", s.body().x_frac, s.activity());
        let out = s.hear(Heard::Remember("I prefer working late".into()), now);
        assert!(out.iter().any(|o| matches!(o, Output::Remember(text) if text == "I prefer working late")));
        assert_eq!(s.settings.night_shift_hours, 2.0, "and it changes when his night begins");
    }

    #[test]
    fn he_offers_to_finish_a_habit_and_takes_no_for_an_answer() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        // Three days of the same routine make it a habit.
        for day in 0..3 {
            let start = 100.0 + 86_400.0 * f64::from(day);
            for (i, app) in ["terminal", "editor", "browser", "terminal", "editor", "browser", "files"].iter().enumerate() {
                s.sense(Stimulus::Focus { app: app.to_string() }, start + 30.0 * i as f64);
            }
        }
        // Day four: terminal, then the editor.
        let mut now = 100.0 + 86_400.0 * 4.0;
        s.tick(now - 1.0, 12.0);
        s.sense(Stimulus::Focus { app: "terminal".into() }, now);
        s.sense(Stimulus::Focus { app: "editor".into() }, now + 30.0);
        now += 31.0;
        let mut offers = Vec::new();
        for _ in 0..40 {
            now += 0.25;
            offers.extend(s.tick(now, 12.0).into_iter().filter(|o| matches!(o, Output::Offer { .. })));
            if !offers.is_empty() {
                break;
            }
        }
        assert_eq!(offers, vec![Output::Offer { habit: "terminal > editor > browser".into(), app: "browser".into(), standing: false }]);
        assert_eq!(s.activity(), Activity::Invite);

        // "Don't help me with this": he settles, and never offers that again.
        s.offer_answered(Some("terminal > editor > browser"), Answer::Never, now);
        assert_eq!(s.activity(), Activity::Sit);
        assert!(s.mood.valence > 0.0, "and he is not crushed by it");
        let later = now + 7200.0;
        s.tick(later - 1.0, 12.0);
        s.sense(Stimulus::Focus { app: "terminal".into() }, later);
        s.sense(Stimulus::Focus { app: "editor".into() }, later + 30.0);
        let (_, after) = live(&mut s, later + 31.0, 20.0, 12.0);
        assert!(!after.iter().any(|o| matches!(o, Output::Offer { .. })));
    }

    /// Three days of the same routine make a habit; then two steps of it on day four.
    fn a_habit_mid_way(s: &mut Sim) -> f64 {
        s.tick(1.0, 12.0);
        for day in 0..3 {
            let start = 100.0 + 86_400.0 * f64::from(day);
            for (i, app) in ["terminal", "editor", "browser", "terminal", "editor", "browser", "files"].iter().enumerate() {
                s.sense(Stimulus::Focus { app: app.to_string() }, start + 30.0 * i as f64);
            }
        }
        let now = 100.0 + 86_400.0 * 4.0;
        s.tick(now - 1.0, 12.0);
        s.sense(Stimulus::Focus { app: "terminal".into() }, now);
        s.sense(Stimulus::Focus { app: "editor".into() }, now + 30.0);
        now + 31.0
    }

    fn has_offer(outputs: &[Output]) -> bool {
        outputs.iter().any(|o| matches!(o, Output::Offer { .. }))
    }

    #[test]
    fn always_means_next_time_he_does_not_ask() {
        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        let (_, first) = live(&mut s, now, 5.0, 12.0);
        assert!(first.iter().any(|o| matches!(o, Output::Offer { standing: false, .. })));
        s.offer_answered(Some("terminal > editor > browser"), Answer::Always, now + 4.0);
        assert!(s.habit_answers().iter().any(|answer| answer.standing_yes && answer.key == "terminal > editor > browser"));

        // The next day he offers the same step without asking.
        let mut later = 100.0 + 86_400.0 * 5.0;
        s.tick(later - 1.0, 12.0);
        s.sense(Stimulus::Focus { app: "terminal".into() }, later);
        s.sense(Stimulus::Focus { app: "editor".into() }, later + 30.0);
        later += 31.0;
        let (_, second) = live(&mut s, later, 5.0, 12.0);
        assert!(
            second.iter().any(|o| matches!(o, Output::Offer { standing: true, app, .. } if app == "browser")),
            "a standing yes turns the next offer into an action: {second:?}"
        );
        assert_ne!(s.activity(), Activity::Invite, "he does not wait for an answer");
    }

    #[test]
    fn the_context_note_is_bounded_expires_and_needs_context_and_desktop() {
        let mut s = sim(0);
        s.settings.senses.desktop = true;
        s.settings.senses.context = true;
        let typing = || Stimulus::Typing { app: "editor".into(), kind: "code".into(), words: 4, chars: 20 };
        assert!(s.sense(typing(), 1.0).is_empty());
        let note = s.last_context(2.0).expect("a fresh note");
        assert_eq!((note.app.as_str(), note.kind.as_str(), note.words, note.chars), ("editor", "code", 4, 20));
        let note = s.last_context(60.0).expect("still fresh inside two minutes");
        assert_eq!(note.age_secs, 59, "the age counts from the last report");
        assert!(s.last_context(121.0).is_none(), "kept for 120 seconds at most");

        // Desktop off: the context path reports nothing (FR-SENSE-8).
        s.clear_context_note();
        s.settings.senses.desktop = false;
        s.sense(typing(), 130.0);
        assert!(s.last_context(131.0).is_none(), "no context while the desktop sense is off");
        s.settings.senses.desktop = true;
        // Context off: nothing either.
        s.settings.senses.context = false;
        s.sense(typing(), 140.0);
        assert!(s.last_context(141.0).is_none(), "no context while the context sense is off");
        s.settings.senses.context = true;
        s.sense(typing(), 150.0);
        assert!(s.last_context(151.0).is_some());
        assert!(s.explain(151.0)["typing"].is_object());
        s.clear_context_note();
        assert!(s.last_context(151.0).is_none());
        assert!(s.explain(151.0)["typing"].is_null(), "turning the sense off clears the typing signal too");
        s.sense(typing(), 152.0);
        s.apply(Command::Privacy(true), 153.0);
        assert!(s.last_context(153.0).is_none(), "privacy clears the context note");
    }

    #[test]
    fn a_glance_summary_needs_the_glances_switch_expires_and_privacy_clears_it() {
        let mut s = sim(0);
        s.settings.senses.screen = true;
        s.settings.senses.glances = false;
        assert!(s.sense(Stimulus::Glimpse { summary: "a browser".into() }, 2.0).is_empty(), "glances off ignores a Glimpse");
        s.settings.senses.glances = true;
        s.sense(Stimulus::Glimpse { summary: "a browser".into() }, 3.0);
        assert_eq!(s.last_glance(3.0).as_deref(), Some("a browser"));
        assert_eq!(s.explain(3.0)["last_look_at_the_screen"], "a browser");
        assert!(s.last_glance(3.0 + GLANCE_TTL_SECS + 1.0).is_none(), "kept for five minutes at most");
        assert!(s.explain(3.0 + GLANCE_TTL_SECS + 1.0)["last_look_at_the_screen"].is_null());

        s.sense(Stimulus::Typing { app: "editor".into(), kind: "prose".into(), words: 4, chars: 20 }, 4.0);
        s.apply(Command::Privacy(true), 5.0);
        assert!(s.last_glance(5.0).is_none(), "privacy clear");
        assert!(s.explain(5.0)["typing"].is_null(), "privacy clears the typing note too");
    }

    #[test]
    fn an_offer_never_fires_while_privacy_is_on_or_the_desktop_sense_is_off() {
        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        s.apply(Command::Privacy(true), now);
        let (_, private) = live(&mut s, now, 5.0, 12.0);
        assert!(!has_offer(&private), "privacy mode stops offers: {private:?}");
        s.apply(Command::Privacy(false), now + 6.0);
        let (_, after) = live(&mut s, now + 6.0, 5.0, 12.0);
        assert!(!has_offer(&after), "a paused sequence does not offer when privacy turns off: {after:?}");

        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        s.apply(Command::Sense { source: "desktop".into(), on: false }, now);
        let (_, off) = live(&mut s, now, 5.0, 12.0);
        assert!(!has_offer(&off), "the desktop sense off stops offers: {off:?}");
    }

    #[test]
    fn an_offer_waits_for_daylight_a_free_screen_and_no_typing() {
        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        let (_, night) = live(&mut s, now, 5.0, 3.0);
        assert!(!has_offer(&night), "no offer at night: {night:?}");
        let (_, day) = live(&mut s, now + 5.0, 5.0, 12.0);
        assert!(has_offer(&day), "the habit offers by day: {day:?}");

        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        s.sense(Stimulus::Fullscreen(true), now);
        let (_, blocked) = live(&mut s, now, 5.0, 12.0);
        assert!(!has_offer(&blocked), "no offer over a full-screen app: {blocked:?}");
        s.sense(Stimulus::Fullscreen(false), now + 5.0);
        let (_, free) = live(&mut s, now + 5.0, 5.0, 12.0);
        assert!(has_offer(&free), "the offer waits for the full-screen app to close: {free:?}");

        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        s.apply(Command::Sense { source: "context".into(), on: true }, now);
        s.sense(Stimulus::Typing { app: "editor".into(), kind: "prose".into(), words: 4, chars: 20 }, now);
        let (_, typing) = live(&mut s, now, 5.0, 12.0);
        assert!(!has_offer(&typing), "no offer while typing: {typing:?}");
    }

    #[test]
    fn a_long_break_ends_a_sequence_waiting_in_quiet_mode() {
        let mut s = sim(0);
        let now = a_habit_mid_way(&mut s);
        s.apply(Command::Quiet(true), now);
        let (_, quiet) = live(&mut s, now, 5.0, 12.0);
        assert!(!has_offer(&quiet));
        s.apply(Command::Quiet(false), now + 16.0 * 60.0);
        let (_, after) = live(&mut s, now + 16.0 * 60.0, 5.0, 12.0);
        assert!(!has_offer(&after), "a 16-minute break ended the sequence: {after:?}");
    }

    #[test]
    fn where_he_is_petted_becomes_his_spot() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        assert_eq!(s.habits.favourite(), None);
        s.apply(Command::DragTo { x_frac: 0.2 }, 1.0);
        s.apply(Command::DragEnd, 1.1);
        for i in 0..4 {
            s.apply(Command::Pet, 2.0 + f64::from(i));
        }
        let spot = s.habits.favourite().expect("a preference has formed");
        assert!((spot - 0.2).abs() < 0.06);
    }

    #[test]
    fn focus_events_are_recorded_while_a_recording_is_active() {
        let mut s = sim(0);
        s.start_workflow_recording_from("morning".into(), Some("browser".into()), 0.0).unwrap();
        s.sense(Stimulus::Focus { app: "terminal".into() }, 0.0);
        s.sense(Stimulus::Focus { app: "editor".into() }, 30.0);
        let workflow = s.stop_workflow_recording(40.0).unwrap();
        assert_eq!(workflow.apps, vec!["terminal", "editor"]);
        assert_eq!(workflow.context.start_app.as_deref(), Some("browser"), "the app in front when recording began is kept as context");
        assert_eq!(workflow.context.apps, vec!["terminal", "editor"]);
        assert_eq!(workflow.outcome.as_ref().map(|o| o.app.as_str()), Some("editor"));
        assert_eq!(s.workflows().len(), 1);
    }

    #[test]
    fn a_recorded_workflow_survives_a_restart() {
        let mut s = sim(0);
        s.start_workflow_recording("morning".into(), 0.0).unwrap();
        s.sense(Stimulus::Focus { app: "terminal".into() }, 0.0);
        s.sense(Stimulus::Focus { app: "editor".into() }, 30.0);
        s.stop_workflow_recording(40.0).unwrap();
        let mind = s.mind();
        let restored = Sim::new(s.identity.clone(), s.life.clone(), s.settings.clone(), s.body(), mind, 42);
        assert_eq!(restored.workflows().len(), 1);
        assert_eq!(restored.workflows()[0].apps, vec!["terminal", "editor"]);
    }

    #[test]
    fn an_inside_app_recording_captures_actions_text_and_manual_steps() {
        let mut s = sim(0);
        s.start_action_recording("press".into(), 0.0).unwrap();
        s.capture_action_step(WorkflowStep::Activate {
            app: "local.buddy.A11yProbe".into(),
            frame: "Buddy A11y Probe".into(),
            role: "button".into(),
            name: "Press me".into(),
        })
        .unwrap();
        s.capture_action_step(WorkflowStep::TypeText {
            app: "local.buddy.A11yProbe".into(),
            frame: "Buddy A11y Probe".into(),
            role: "text".into(),
            name: "".into(),
            text: "hello".into(),
        })
        .unwrap();
        s.capture_action_step(WorkflowStep::Manual { app: "telegram-desktop".into(), note: "send the file".into() }).unwrap();
        let workflow = s.stop_action_recording(1.0).unwrap();
        assert_eq!(workflow.steps.len(), 5);
        assert!(matches!(workflow.steps[0], WorkflowStep::OpenApp { .. }));
        assert_eq!(workflow.apps, vec!["local.buddy.A11yProbe", "telegram-desktop"]);
        assert!(Workflows::has_actions(&workflow));
        assert!(Workflows::needs_accessibility(&workflow));
        assert!(!s.has_action_recording());
    }
    #[test]
    fn a_repeated_watched_shape_becomes_a_habit_then_a_draft_after_a_yes() {
        let mut s = sim(0);
        s.settings.senses.accessibility = true;
        s.settings.senses.context = true;
        s.settings.senses.desktop = true;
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
        let day = 86_400.0;
        let mut offers = Vec::new();
        let mut noticed = 0;
        for index in 0..5u32 {
            let now = 36_000.0 + day * f64::from(index.min(2)) + f64::from(index) * 600.0;
            let outputs = s.learn_shape(steps.clone(), now);
            for output in outputs {
                match output {
                    Output::WorkflowOffer { key, steps: offered } => {
                        assert_eq!(offered, steps);
                        assert!(!key.is_empty());
                        offers.push(key);
                    }
                    Output::Journal(entry) if entry.kind == "shape_noticed" => noticed += 1,
                    _ => {}
                }
            }
            s.out.clear();
        }
        assert_eq!(noticed, 1, "the habit is announced once");
        assert_eq!(offers.len(), 1, "one offer when the shape becomes a habit");
        let key = offers[0].clone();
        // The same shape is not offered again while the hourly cooldown holds.
        let offer_at = 36_000.0 + day * 2.0 + 2_400.0;
        let again = s.learn_shape(steps.clone(), offer_at + 600.0);
        assert!(!again.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        // Yes prepares a draft for review; nothing is saved as a runnable routine.
        let outputs = s.answer_workflow_offer(&key, Answer::Yes, offer_at + 630.0);
        assert!(outputs.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "workflow_draft")));
        assert_eq!(s.workflow_drafts().len(), 1);
        assert_eq!(s.workflow_drafts()[0].steps, steps);
        assert_eq!(s.workflows.items.len(), 0, "a draft is never installed silently");
        assert_eq!(s.workflows.learning().shape(&key).unwrap().accepted, 1);
        // Once accepted, the same shape is not offered again.
        for index in 0..6u32 {
            let now = 36_000.0 + day * 4.0 + f64::from(index) * 700.0;
            let outputs = s.learn_shape(steps.clone(), now);
            assert!(!outputs.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        }
    }

    #[test]
    fn a_workflow_offer_waits_for_quiet_away_privacy_and_three_refusals_stop_it() {
        let mut s = sim(0);
        s.settings.senses.accessibility = true;
        let steps = vec![WorkflowStep::OpenApp { app: "browser".into() }, WorkflowStep::OpenApp { app: "editor".into() }];
        // Five occurrences across two days while quiet: habit forms, no offer.
        for index in 0..5u32 {
            let now = 36_000.0 + 86_400.0 * f64::from(index.min(1)) + f64::from(index) * 400.0;
            s.settings.quiet = true;
            let outputs = s.learn_shape(steps.clone(), now);
            assert!(!outputs.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })), "quiet holds the offer");
        }
        let key = crate::workflow::shape_key(&steps);
        assert!(s.workflows.learning().shape(&key).unwrap().is_habit());
        // Privacy mode and stepping away hold the offer too.
        s.settings.privacy_mode = true;
        assert!(!s.learn_shape(steps.clone(), 300_000.0).iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        s.settings.privacy_mode = false;
        s.user_away = true;
        assert!(!s.learn_shape(steps.clone(), 300_001.0).iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        s.user_away = false;
        // The typing context sense is required for the watch and the offer.
        s.settings.senses.context = false;
        assert!(!s.learn_shape(steps.clone(), 300_002.0).iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        s.settings.senses.context = true;
        // With the moment allowed, the habit offers a draft once.
        s.settings.quiet = false;
        let offered = s.learn_shape(steps.clone(), 400_000.0);
        assert!(offered.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })), "the moments allow the offer");
        s.out.clear();
        // Three refusals stop the shape.
        s.answer_workflow_offer(&key, Answer::No, 400_010.0);
        s.answer_workflow_offer(&key, Answer::No, 400_011.0);
        assert!(!s.workflows.learning().shape(&key).unwrap().never);
        s.answer_workflow_offer(&key, Answer::No, 400_012.0);
        assert!(s.workflows.learning().shape(&key).unwrap().never);
        s.workflows.learning_mut().mark_offered(&key, 0.0);
        let outputs = s.learn_shape(steps, 500_000.0);
        assert!(!outputs.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })), "a stopped shape is never offered again");
    }

    #[test]
    fn always_prepares_the_draft_again_on_recurrence_and_a_saved_routine_stops_it() {
        let mut s = sim(0);
        s.settings.senses.accessibility = true;
        s.settings.senses.context = true;
        s.settings.senses.desktop = true;
        let steps = vec![WorkflowStep::OpenApp { app: "browser".into() }, WorkflowStep::OpenApp { app: "editor".into() }];
        let key = crate::workflow::shape_key(&steps);
        let day = 86_400.0;
        for index in 0..5u32 {
            let now = 36_000.0 + day * f64::from(index.min(1)) + f64::from(index) * 300.0;
            s.learn_shape(steps.clone(), now);
            s.out.clear();
        }
        // The person answers "always" on the offer: a draft waits, still not installed.
        s.answer_workflow_offer(&key, Answer::Always, 36_000.0 + day + 1_400.0);
        assert_eq!(s.workflow_drafts().len(), 1);
        assert!(s.workflows.items.is_empty());
        // Discarding the draft and repeating the routine prepares a fresh draft silently.
        let draft_id = s.workflow_drafts()[0].id;
        assert!(s.dismiss_workflow_draft(draft_id));
        let outputs = s.learn_shape(steps.clone(), 36_000.0 + day * 2.0);
        assert!(outputs.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "workflow_draft")));
        assert_eq!(s.workflow_drafts().len(), 1, "always prepares it again without a card");
        // Saving a routine of the same shape stops drafts and offers.
        let saved_steps = s.workflow_drafts()[0].steps.clone();
        s.workflows.record_steps("Invoices", saved_steps, 36_000.0 + day * 2.0 + 10.0).unwrap();
        let draft_id = s.workflow_drafts()[0].id;
        assert!(s.dismiss_workflow_draft(draft_id));
        let outputs = s.learn_shape(steps, 36_000.0 + day * 2.0 + 20.0);
        assert!(!outputs.iter().any(|output| matches!(output, Output::WorkflowOffer { .. })));
        assert!(s.workflow_drafts().is_empty());
    }
    #[test]
    fn he_feeds_and_waters_himself_and_a_bowl_from_the_person_is_a_gift() {
        let mut s = sim(0);
        s.needs.hunger = 0.85;
        s.food_out = false;
        s.begin(Activity::Eat, "hungry", 100.0);
        s.started = 100.0;
        s.planned = 10.0;
        s.finish(109.0);
        let out = std::mem::take(&mut s.out);
        assert!(s.needs.hunger < 0.1, "hunger cleared without waiting for the person");
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "self_fed")));
        assert!(!out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "fed")));

        // With a bowl out from the person, he eats it as their gift and no self_fed is noted.
        let mut s = sim(0);
        s.needs.hunger = 0.85;
        s.food_out = true;
        s.begin(Activity::Eat, "his bowl is out", 100.0);
        s.started = 100.0;
        s.planned = 10.0;
        s.finish(109.0);
        let out = std::mem::take(&mut s.out);
        assert!(!s.food_out, "the bowl is finished");
        assert!(!out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "self_fed")));

        let mut s = sim(0);
        s.needs.thirst = 0.9;
        s.water_out = false;
        s.begin(Activity::Drink, "thirsty", 100.0);
        s.started = 100.0;
        s.planned = 8.0;
        s.finish(107.5);
        let out = std::mem::take(&mut s.out);
        assert!(s.needs.thirst < 0.1);
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "self_drank")));
    }

    #[test]
    fn he_takes_himself_to_the_park_and_comes_back_or_is_called_home() {
        let mut s = sim(0);
        s.user_away = false;
        s.next_park_at = Some(10.0);
        let out = s.tick(10.0, 12.0);
        assert!(s.at_park, "he left for the park by himself");
        assert!(s.snapshot(10.0).at_park);
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "park_visit")));

        // Time passes off-screen; he comes back on his own.
        s.park_until = 11.0;
        let out = s.tick(10.5, 12.0);
        assert!(s.at_park);
        assert!(out.is_empty(), "nothing happens on screen while he is out");
        let out = s.tick(11.0, 12.0);
        assert!(!s.at_park, "he came back");
        assert!(s.snapshot(11.0).activity == Activity::Greet, "he greets you on the way back");
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "park_back")));
        assert!(s.next_park_at.is_some_and(|at| at > 11.0), "another trip is scheduled later");

        // Calling him home brings him back early, and a cue sent while he is away waits.
        let mut s = sim(0);
        s.next_park_at = Some(10.0);
        s.tick(10.0, 12.0);
        assert!(s.at_park);
        assert!(s.hear(Heard::Cue("sit".into()), 10.5).is_empty(), "a cue is ignored while he is at the park");
        assert!(s.at_park && s.activity != Activity::Sit);
        s.sit_on_arrival = true;
        let out = s.hear(Heard::Called, 10.6);
        assert!(!s.at_park, "his name calls him home");
        assert!(!s.sit_on_arrival, "a stale arrival flag is cleared");
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "park_back")));
        s.out.clear();

        let mut s = sim(0);
        s.next_park_at = Some(10.0);
        s.tick(10.0, 12.0);
        assert!(s.at_park);
        let out = s.apply(Command::Pet, 12.0);
        assert!(!s.at_park, "a pat called him home");
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "park_back")));
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "petted")));
    }

    #[test]
    fn his_favourite_resting_spot_shifts_every_few_days() {
        let mut s = sim(0);
        s.habits.shift_for_day(0);
        s.habits.note(0.2, 6.0);
        let first = s.habits.favourite().expect("a spot");
        assert!((first - (2.0 + 0.5) / 12.0).abs() < 0.01);
        s.habits.shift_for_day(3);
        let second = s.habits.favourite().expect("still a favourite");
        assert!((second - first).abs() > 0.05, "the favourite moved: {first} -> {second}");
        s.habits.shift_for_day(3);
        assert_eq!(s.habits.favourite(), Some(second), "it moves once per cycle, not every tick");
    }
    #[test]
    fn park_trips_wait_for_a_calm_moment_and_survive_a_gap() {
        let mut s = sim(0);
        s.next_park_at = Some(10.0);
        s.settings.asleep_by_user = true;
        s.tick(10.0, 12.0);
        assert!(!s.at_park, "he does not leave while sent to sleep");
        s.settings.asleep_by_user = false;
        s.dragging = true;
        s.tick(10.1, 12.0);
        assert!(!s.at_park, "he does not leave while being dragged");
        s.dragging = false;
        s.performing = true;
        s.tick(10.2, 12.0);
        assert!(!s.at_park, "he does not leave mid-trick");
        s.performing = false;
        s.activity = Activity::Invite;
        assert!(!s.park_allowed(), "he stays for an offer");
        s.activity = Activity::Stand;
        s.ends = 100.0;
        s.tick(10.5, 12.0);
        assert!(s.at_park, "a calm moment lets him go");
        // The computer sleeps while he is out: he comes back on the next live tick.
        let _ = s.tick(10.5 + 3_000.0, 12.0);
        assert!(s.at_park, "a gap keeps him out until the next tick resolves it");
        let out = s.tick(10.5 + 3_000.25, 12.0);
        assert!(!s.at_park);
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "park_back")));
    }

    #[test]
    fn sleep_sent_by_the_person_or_a_trick_is_not_a_nap() {
        let mut s = sim(0);
        s.tick(10.0, 12.0);
        s.out.clear();
        s.apply(Command::Sleep, 10.1);
        let _ = std::mem::take(&mut s.out);
        s.apply(Command::Wake, 10.2);
        let out = std::mem::take(&mut s.out);
        assert!(!out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "napped")), "user-sent sleep is not a nap");
        // A natural sleep does count.
        s.begin(Activity::Sleep, "tired", 20.0);
        s.started = 20.0;
        s.planned = 40.0;
        s.finish(60.0);
        let out = std::mem::take(&mut s.out);
        assert!(out.iter().any(|output| matches!(output, Output::Journal(entry) if entry.kind == "napped")));
    }
    #[test]
    fn he_looks_toward_the_source_when_he_understands_a_cue() {
        let mut s = sim(0);
        s.training.teach("mycue", "sit");
        let mut now = 1.0;
        let mut looked = false;
        for _ in 0..40 {
            now += 40.0;
            s.needs.fatigue = 0.0;
            s.mood.arousal = 0.3;
            let out = s.hear(Heard::Cue("mycue".into()), now);
            if out.iter().any(|output| matches!(output, Output::Look { at: "screen", .. })) {
                looked = true;
                break;
            }
        }
        assert!(looked, "an understood cue turns him toward the source");
    }

    #[test]
    fn a_finished_task_looks_at_you_and_a_failed_one_gets_an_ear_drop_look() {
        let mut s = sim(0);
        s.tick(1.0, 12.0);
        let done = s.task_done(true, 1.1);
        assert!(done.iter().any(|output| matches!(output, Output::Look { at: "you", .. })), "{done:?}");
        let before = s.mood.valence;
        let failed = s.task_done(false, 1.2);
        assert!(failed.iter().any(|output| matches!(output, Output::Look { at: "down", secs } if *secs > 0.0)), "{failed:?}");
        assert!(s.mood.valence <= before, "a failure is felt slightly, never pressed");
        assert!(s.snapshot(1.2).confusion < 0.1, "a failed action is not the puzzled head tilt");
    }

    fn learn_signal_habit(s: &mut Sim, steps: &[CoarseStep], start: f64) -> String {
        let mut learned = false;
        for occurrence in 0..5u32 {
            let day = if occurrence == 4 { 86_400.0 } else { 0.0 };
            let base = start + day + f64::from(occurrence) * 300.0;
            for (index, step) in steps.iter().enumerate() {
                if s.observe_signal(step.clone(), base + index as f64)
                    .iter()
                    .any(|output| matches!(output, Output::Journal(entry) if entry.kind == "signal_shape_noticed"))
                {
                    learned = true;
                }
            }
        }
        assert!(learned, "the full shape becomes a habit on the fifth occurrence across two days");
        crate::signals::shape_key(steps)
    }

    #[test]
    fn signal_patterns_persist_with_the_mind_and_older_minds_get_defaults() {
        let mut s = sim(0);
        let steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::click(1, "3:2")];
        let key = learn_signal_habit(&mut s, &steps, 1_000.0);
        let mind = s.mind();
        let json = serde_json::to_string(&mind).unwrap();
        assert!(json.contains("signal_patterns"), "the mind carries the learned signals: {json}");
        let restored: Mind = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.signal_patterns.learned(), mind.signal_patterns.learned());
        assert_eq!(restored.signal_patterns.shape(&key).unwrap().steps, steps);
        // A mind saved before signals existed loads with an empty store, not an error.
        let mut old = serde_json::to_value(&mind).unwrap();
        old.as_object_mut().unwrap().remove("signal_patterns");
        let migrated: Mind = serde_json::from_value(old).unwrap();
        assert_eq!(migrated.signal_patterns.tracked(), 0);
        // The live buffer is never part of the saved mind.
        s.observe_signal(CoarseStep::overview(true), 400_000.0);
        let json = serde_json::to_string(&s.mind()).unwrap();
        assert!(!json.contains("recent") && !json.contains("last_step"), "live signal state is memory only: {json}");
    }

    #[test]
    fn signal_steps_are_gated_by_their_sense_and_privacy() {
        use crate::signals::shape_key;
        let mut s = sim(0);
        let click = CoarseStep::click(1, "0:0");
        let second = CoarseStep::click(2, "1:1");
        s.apply(Command::Privacy(true), 100.0);
        s.observe_signal(click.clone(), 101.0);
        s.observe_signal(second.clone(), 102.0);
        assert_eq!(s.tracked_signals(), 0, "privacy refuses every signal");
        s.apply(Command::Privacy(false), 103.0);
        s.apply(Command::Sense { source: "desktop".into(), on: false }, 104.0);
        s.observe_signal(click.clone(), 105.0);
        s.observe_signal(second.clone(), 106.0);
        assert_eq!(s.tracked_signals(), 0, "the desktop sense off refuses pointer signals");
        s.apply(Command::Sense { source: "desktop".into(), on: true }, 107.0);
        s.observe_signal(click.clone(), 108.0);
        s.observe_signal(second.clone(), 109.0);
        assert!(s.signal_patterns.shape(&shape_key(&[click.clone(), second.clone()])).is_some());

        // Accessibility activations need the accessibility sense, independent of desktop.
        let mut s = sim(0);
        let save = CoarseStep::accessibility_activation("editor", "button", "Save");
        let open = CoarseStep::accessibility_activation("editor", "button", "Open");
        s.observe_signal(save.clone(), 100.0);
        s.observe_signal(open.clone(), 101.0);
        assert_eq!(s.tracked_signals(), 0, "the accessibility sense starts off");
        s.apply(Command::Sense { source: "accessibility".into(), on: true }, 102.0);
        s.observe_signal(save.clone(), 103.0);
        s.observe_signal(open.clone(), 104.0);
        assert!(s.signal_patterns.shape(&shape_key(&[save.clone(), open.clone()])).is_some());
        assert!(s.signal_patterns.shape(&shape_key(&[save, open])).unwrap().steps.iter().all(|step| step.required_sense() == "accessibility"));
    }

    #[test]
    fn privacy_and_a_sense_switch_off_clear_the_live_signal_buffer_only() {
        use crate::signals::shape_key;
        let mut s = sim(0);
        let a = CoarseStep::opened_app("gnome-text-editor");
        let b = CoarseStep::opened_app("gnome-calculator");
        let c = CoarseStep::click(1, "2:3");
        let learned_key = learn_signal_habit(&mut s, &[a.clone(), b.clone()], 1_000.0);
        assert!(s.signal_patterns.shape(&learned_key).is_some());

        // A step before privacy never joins a step after it.
        s.observe_signal(c.clone(), 300_000.0);
        s.apply(Command::Privacy(true), 300_001.0);
        s.apply(Command::Privacy(false), 300_002.0);
        let overview = CoarseStep::overview(true);
        s.observe_signal(overview.clone(), 300_003.0);
        assert!(s.signal_patterns.shape(&shape_key(&[c.clone(), overview.clone()])).is_none(), "privacy cleared the live buffer");
        s.observe_signal(CoarseStep::overview(false), 300_004.0);
        assert!(s.signal_patterns.shape(&shape_key(&[overview.clone(), CoarseStep::overview(false)])).is_some());
        assert!(s.signal_patterns.shape(&learned_key).is_some(), "learned shapes survive privacy");

        // Turning the desktop sense off clears the live buffer too.
        s.observe_signal(CoarseStep::notification("chat"), 300_005.0);
        s.apply(Command::Sense { source: "desktop".into(), on: false }, 300_006.0);
        s.apply(Command::Sense { source: "desktop".into(), on: true }, 300_007.0);
        s.observe_signal(CoarseStep::shortcut("ctrl+s"), 300_008.0);
        assert!(
            s.signal_patterns.shape(&shape_key(&[CoarseStep::notification("chat"), CoarseStep::shortcut("ctrl+s")])).is_none(),
            "sense off cleared the live buffer"
        );
        // A disallowed observation pauses the buffer as well.
        s.observe_signal(CoarseStep::file_op("files", crate::signals::FileOpKind::Save), 300_009.0);
        s.apply(Command::Privacy(true), 300_010.0);
        s.observe_signal(CoarseStep::menu_item("browser", "Save"), 300_011.0);
        s.apply(Command::Privacy(false), 300_012.0);
        s.observe_signal(CoarseStep::shortcut("ctrl+p"), 300_013.0);
        assert!(s.signal_patterns.shape(&shape_key(&[CoarseStep::menu_item("browser", "Save"), CoarseStep::shortcut("ctrl+p")])).is_none());
    }

    #[test]
    fn a_signal_shape_becomes_a_habit_five_times_on_two_days_and_announces_once() {
        let mut s = sim(0);
        let steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("gnome-calculator")];
        let mut events = 0;
        for occurrence in 0..4u32 {
            let base = 1_000.0 + f64::from(occurrence) * 300.0;
            for (index, step) in steps.iter().enumerate() {
                let out = s.observe_signal(step.clone(), base + index as f64);
                events += out.iter().filter(|output| matches!(output, Output::Journal(entry) if entry.kind == "signal_shape_noticed")).count();
            }
        }
        assert_eq!(events, 0, "four times on one day is not a habit");
        assert!(s.signal_learned().is_empty());
        let base = 1_000.0 + 86_400.0 + 4.0 * 300.0;
        s.observe_signal(steps[0].clone(), base);
        let out = s.observe_signal(steps[1].clone(), base + 1.0);
        assert!(out.iter().any(|o| matches!(o, Output::Journal(entry) if entry.kind == "signal_shape_noticed")));
        assert!(out.iter().any(|o| matches!(o, Output::Look { at: "screen", .. })), "he notices the habit");
        let learned = s.signal_learned();
        assert_eq!(learned.len(), 1);
        assert_eq!((learned[0].times, learned[0].days), (5, 2));
        assert_eq!(learned[0].steps, steps);
        assert!(learned[0].safe_reversible);
        assert_eq!(learned[0].last_seen, 86_400.0, "timestamps are rounded to the day");
        // A sixth occurrence does not announce the habit again.
        let base = 2_000.0 + 86_400.0 + 5.0 * 300.0;
        s.observe_signal(steps[0].clone(), base);
        let out = s.observe_signal(steps[1].clone(), base + 1.0);
        assert!(!out.iter().any(|o| matches!(o, Output::Journal(entry) if entry.kind == "signal_shape_noticed")));
        assert_eq!(s.signal_learned()[0].times, 6);
    }

    #[test]
    fn a_standing_yes_auto_runs_only_safe_reversible_signal_shapes_and_can_be_revoked() {
        let mut s = sim(0);
        let safe_steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("gnome-calculator")];
        let safe = learn_signal_habit(&mut s, &safe_steps, 1_000.0);
        assert!(!s.signal_may_auto_run(&safe), "no standing yes yet");
        s.answer_signal(&safe, Answer::Always, 200_000.0);
        assert!(s.signal_may_auto_run(&safe), "a safe reversible habit may run without a card");
        assert_eq!(s.signal_answers().len(), 1);
        assert_eq!(s.signal_answers()[0].key, safe);
        assert!(s.signal_answers()[0].safe_reversible && s.signal_answers()[0].standing_yes);
        assert!(s.revoke_signal_answer(&safe));
        assert!(!s.signal_may_auto_run(&safe), "revoking takes the automatic run back");
        assert!(s.signal_answers().is_empty());

        // A click shape or a sensitive app always asks, even with "always".
        let click_steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::click(1, "0:0")];
        let click = learn_signal_habit(&mut s, &click_steps, 500_000.0);
        s.answer_signal(&click, Answer::Always, 700_000.0);
        assert!(!s.signal_may_auto_run(&click), "a click is never auto-run");
        let sensitive_steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("1password")];
        let sensitive = learn_signal_habit(&mut s, &sensitive_steps, 900_000.0);
        assert!(!s.signal_learned().iter().find(|shape| shape.key == sensitive).unwrap().safe_reversible);
        s.answer_signal(&sensitive, Answer::Always, 1_200_000.0);
        assert!(!s.signal_may_auto_run(&sensitive), "a standing yes never covers a credential window");
        assert!(s.signal_learned().iter().find(|shape| shape.key == sensitive).unwrap().standing_yes);
        // "Never" stops automatic runs for the same shape.
        s.answer_signal(&safe, Answer::Always, 1_300_000.0);
        assert!(s.signal_may_auto_run(&safe));
        s.answer_signal(&safe, Answer::Never, 1_300_001.0);
        assert!(!s.signal_may_auto_run(&safe));
    }
}
