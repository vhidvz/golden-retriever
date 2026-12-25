//! Content-free desktop signal steps and the bounded patterns learned from them (OQ-32).
//!
//! This module is pure: it has no OS listeners, no window access, no model calls and no
//! network. The shell feeds it coarse steps; names of menu items and accessible controls are
//! hashed before they enter a step, and no text, path, clipboard value, full key sequence or
//! coordinate history can be represented here. Repetition uses the same habit thresholds and
//! bounded storage rules as the application-order patterns and watched shapes.
//!
//! Safety classification is deliberately separate and conservative: a shape is marked safe
//! and reversible only when every step is on the allowlist. The shell's skill policy remains
//! the final authority.

use crate::patterns::{HABIT_DAYS, HABIT_TIMES};
use crate::sim::Answer;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// Shapes tracked at once; the rarest shape is forgotten first.
pub const MAX_SHAPES: usize = 400;
/// Longest shape kept; longer live sequences drop their oldest steps.
pub const MAX_SHAPE_STEPS: usize = 8;
/// A gap longer than this ends the current sequence and clears the live buffer.
pub const MAX_GAP_SECS: f64 = 120.0;
/// A single step is not a shape; shapes are sequences of at least two coarse steps.
pub const MIN_SHAPE_STEPS: usize = 2;

/// A stable, content-free identifier for a menu label or accessible name.
///
/// The text is normalized (trimmed, lowercased, whitespace collapsed, Arabic/Persian letter
/// and digit variants unified) and hashed with FNV-1a. The raw name is never retained.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NameHash(String);

impl NameHash {
    pub fn of(text: &str) -> Self {
        Self(stable_hash(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NameHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Hashes a menu label or accessible name without retaining it. Stable across runs and
/// platforms; the same normalized name always produces the same hex digest.
pub fn stable_hash(text: &str) -> String {
    let normalized = normalize_name(text);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn normalize_name(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.trim().chars() {
        let mapped = match ch {
            'ي' => 'ی',
            'ك' => 'ک',
            '٠'..='٩' => char::from(b'0' + (ch as u32 - '٠' as u32) as u8),
            '۰'..='۹' => char::from(b'0' + (ch as u32 - '۰' as u32) as u8),
            _ => ch,
        };
        for lower in mapped.to_lowercase() {
            if lower.is_whitespace() {
                pending_space = !out.is_empty();
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(lower);
            }
        }
    }
    out
}

fn trimmed(value: impl Into<String>) -> String {
    value.into().trim().to_string()
}

/// The coarse kind of a file operation. Paths and file names are never part of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileOpKind {
    Open,
    Save,
    Create,
    Copy,
    Move,
    Rename,
    Delete,
    Other,
}

/// One coarse, content-free desktop step. There are deliberately no fields for typed text,
/// paths, clipboard content, full key sequences or coordinate history.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum CoarseStep {
    /// An application came to the front.
    OpenedApp { app: String },
    /// A click reduced to the button number and a coarse screen region.
    Click { button: u32, region: String },
    /// A canonical shortcut class, for example `ctrl+s`, never a keystroke stream.
    Shortcut { class: String },
    /// A menu item identified by its application and a stable hash of its label.
    MenuItem { app: String, item: NameHash },
    /// A file operation reduced to its application and operation kind.
    FileOp { app: String, kind: FileOpKind },
    /// A notification's owning application, never its text.
    Notification { app: String },
    /// Whether the desktop overview opened or closed.
    Overview { open: bool },
    /// An accessible control activation: application, role and a stable hash of its name.
    AccessibilityActivation { app: String, role: String, name_hash: NameHash },
}

impl CoarseStep {
    /// The sense whose switch gates this step: accessibility activations need the
    /// accessibility sense, every other coarse desktop signal needs the desktop sense.
    pub fn required_sense(&self) -> &'static str {
        match self {
            Self::AccessibilityActivation { .. } => "accessibility",
            _ => "desktop",
        }
    }

    pub fn opened_app(app: impl Into<String>) -> Self {
        Self::OpenedApp { app: trimmed(app) }
    }

    pub fn click(button: u32, region: impl Into<String>) -> Self {
        Self::Click { button, region: trimmed(region) }
    }

    pub fn shortcut(class: impl Into<String>) -> Self {
        Self::Shortcut { class: normalize_name(&class.into()) }
    }

    pub fn menu_item(app: impl Into<String>, label: &str) -> Self {
        Self::MenuItem { app: trimmed(app), item: NameHash::of(label) }
    }

    pub fn file_op(app: impl Into<String>, kind: FileOpKind) -> Self {
        Self::FileOp { app: trimmed(app), kind }
    }

    pub fn notification(app: impl Into<String>) -> Self {
        Self::Notification { app: trimmed(app) }
    }

    pub fn overview(open: bool) -> Self {
        Self::Overview { open }
    }

    pub fn accessibility_activation(app: impl Into<String>, role: impl Into<String>, name: &str) -> Self {
        Self::AccessibilityActivation { app: trimmed(app), role: normalize_name(&role.into()), name_hash: NameHash::of(name) }
    }
}

/// Canonical key for a shape: only its coarse steps, with no raw content anywhere in it.
pub fn shape_key(steps: &[CoarseStep]) -> String {
    serde_json::to_string(steps).unwrap_or_default()
}

/// What one shape has been seen to do, with the person's answers. Only coarse steps, counts,
/// day-rounded timestamps and flags are kept.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SignalShapeRecord {
    pub steps: Vec<CoarseStep>,
    pub times: u32,
    /// Distinct days it occurred on; a habit recurs across days, a burst does not.
    pub days: u32,
    pub last_day: i64,
    /// Start of the last day seen, rounded to the day; never a raw event timestamp.
    pub last_seen: f64,
    pub accepted: u32,
    pub declined: u32,
    /// "Always do that": he may go ahead without asking when the shape is safe.
    pub standing_yes: bool,
    /// "Don't help me with this", or declined three times: he never offers again.
    pub never: bool,
}

impl SignalShapeRecord {
    pub fn is_habit(&self) -> bool {
        self.times >= HABIT_TIMES && self.days >= HABIT_DAYS
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SignalPatterns {
    /// Canonical shape key to how often that sequence has occurred.
    shapes: BTreeMap<String, SignalShapeRecord>,
    /// Live buffer for the current sequence; memory only, never serialized.
    #[serde(skip)]
    recent: VecDeque<CoarseStep>,
    /// Last observed timestamp; memory only, never serialized.
    #[serde(skip)]
    last_step: Option<f64>,
}

/// How the shell may treat a learned shape. The module only classifies; the existing skill
/// policy remains final.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionSafety {
    /// Safe and reversible: a standing yes may let the shell run it without a card.
    SafeReversible,
    /// Always ask; a standing answer never covers this shape.
    Ask,
}

/// Conservative allowlist: only opening a non-sensitive application is considered safe and
/// reversible. Clicks, shortcuts, menu items, file operations, notifications, overview
/// changes and accessibility activations always ask because their coarse fields cannot prove
/// they are not destructive, financial, credential-related or outside approved folders.
/// An empty shape or an empty/unknown app identifier also asks.
pub fn classify_safety(steps: &[CoarseStep]) -> ActionSafety {
    if steps.is_empty() {
        return ActionSafety::Ask;
    }
    let safe = steps.iter().all(|step| matches!(step, CoarseStep::OpenedApp { app } if benign_app(app)));
    if safe { ActionSafety::SafeReversible } else { ActionSafety::Ask }
}

pub fn is_safe_reversible(steps: &[CoarseStep]) -> bool {
    classify_safety(steps) == ActionSafety::SafeReversible
}

fn benign_app(app: &str) -> bool {
    let text = normalize_name(app);
    if text.is_empty() {
        return false;
    }
    const SENSITIVE: &[&str] = &[
        // Credential stores and authentication tools.
        "1password",
        "bitwarden",
        "keepass",
        "dashlane",
        "lastpass",
        "nordpass",
        "proton pass",
        "keychain",
        "keyring",
        "seahorse",
        "kwallet",
        "keeper",
        "enpass",
        "roboform",
        "pinentry",
        "gpg",
        "password",
        "credential",
        "authenticator",
        "2fa",
        "otp",
        // Terminals, shells and remotes.
        "terminal",
        "konsole",
        "xterm",
        "kitty",
        "wezterm",
        "alacritty",
        "iterm",
        "mintty",
        "terminator",
        "tilix",
        "ghostty",
        "termite",
        "guake",
        "yakuake",
        "sakura",
        "powershell",
        "pwsh",
        "cmd.exe",
        "wt.exe",
        "bash",
        "zsh",
        "fish",
        "shell",
        "ssh",
        // Sign-in, consent and our own windows.
        "login",
        "sign in",
        "sign-in",
        "signin",
        "log in",
        "user account control",
        "uac",
        "consent",
        "authentication",
        "ورود",
        "ثبت‌نام",
        "احراز هویت",
        "رمز عبور",
        "golden retriever",
        "golden-retriever",
        "io.github.vhidvz.golden-retriever",
        // Money and purchases.
        "bank",
        "payment",
        "checkout",
        "purchase",
        "wallet",
        "billing",
        "invoice",
        "paypal",
        "stripe",
        "withdraw",
        "deposit",
        "transfer",
        "subscribe",
        "subscription",
        "credit card",
        "debit card",
        "crypto",
        "coinbase",
        "binance",
        // Destructive or disk-level tools.
        "gparted",
        "partition",
        "disk utility",
        "gnome-disks",
        "wipe",
        "destroy",
        "delete",
    ];
    !SENSITIVE.iter().any(|word| text.contains(word))
}

/// A learned shape returned by [`SignalPatterns::learned`] and when one first becomes a habit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LearnedShape {
    pub key: String,
    pub steps: Vec<CoarseStep>,
    pub times: u32,
    pub days: u32,
    pub accepted: u32,
    pub declined: u32,
    pub standing_yes: bool,
    pub never: bool,
    /// Rounded to the start of the last day seen.
    pub last_seen: f64,
    /// Recomputed from the allowlist, not trusted from storage.
    pub safe_reversible: bool,
}

impl LearnedShape {
    fn from_record(key: &str, record: &SignalShapeRecord) -> Self {
        Self {
            key: key.to_string(),
            steps: record.steps.clone(),
            times: record.times,
            days: record.days,
            accepted: record.accepted,
            declined: record.declined,
            standing_yes: record.standing_yes,
            never: record.never,
            last_seen: record.last_seen,
            safe_reversible: is_safe_reversible(&record.steps),
        }
    }
}

/// A habit with a standing answer, for the Skills/About views and revocation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SignalAnswer {
    pub key: String,
    pub steps: Vec<CoarseStep>,
    pub standing_yes: bool,
    pub never: bool,
    pub safe_reversible: bool,
}

impl SignalPatterns {
    /// Observes one coarse step at `now`. Returns the shape the moment it first becomes a
    /// habit (five occurrences on two distinct days), never for later occurrences.
    ///
    /// Consecutive identical steps are collapsed. A gap longer than [`MAX_GAP_SECS`], or a
    /// clock that moves backwards, clears the live buffer. Non-finite timestamps are ignored
    /// without changing state.
    pub fn observe(&mut self, step: CoarseStep, now: f64) -> Option<LearnedShape> {
        if !now.is_finite() {
            return None;
        }
        let split = match self.last_step {
            Some(last) => now < last || now - last > MAX_GAP_SECS,
            None => true,
        };
        if split {
            self.recent.clear();
        }
        self.last_step = Some(now);
        if self.recent.back() == Some(&step) {
            return None;
        }
        self.recent.push_back(step);
        while self.recent.len() > MAX_SHAPE_STEPS {
            self.recent.pop_front();
        }
        if self.recent.len() < MIN_SHAPE_STEPS {
            return None;
        }
        let steps: Vec<CoarseStep> = self.recent.iter().cloned().collect();
        self.record(&steps, now)
    }

    fn record(&mut self, steps: &[CoarseStep], now: f64) -> Option<LearnedShape> {
        if steps.len() < MIN_SHAPE_STEPS || steps.len() > MAX_SHAPE_STEPS {
            return None;
        }
        let key = shape_key(steps);
        let day = (now / 86_400.0).floor() as i64;
        let seen = self.shapes.entry(key.clone()).or_insert_with(|| SignalShapeRecord { steps: steps.to_vec(), ..Default::default() });
        let was_habit = seen.is_habit();
        seen.times = seen.times.saturating_add(1);
        if seen.last_day != day || seen.days == 0 {
            seen.days = seen.days.saturating_add(1);
            seen.last_day = day;
        }
        seen.last_seen = day as f64 * 86_400.0;
        let learned = (!was_habit && seen.is_habit()).then(|| LearnedShape::from_record(&key, seen));
        self.forget_the_rarest();
        learned
    }

    fn forget_the_rarest(&mut self) {
        while self.shapes.len() > MAX_SHAPES {
            let Some(rarest) = self
                .shapes
                .iter()
                .min_by(|a, b| a.1.times.cmp(&b.1.times).then_with(|| a.1.last_seen.total_cmp(&b.1.last_seen)).then_with(|| a.0.cmp(b.0)))
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            self.shapes.remove(&rarest);
        }
    }

    /// Forgets the live sequence when the desktop sense or privacy mode pauses sensing.
    /// Learned shapes and answers stay.
    pub fn pause(&mut self) {
        self.recent.clear();
        self.last_step = None;
    }

    pub fn tracked(&self) -> usize {
        self.shapes.len()
    }

    pub fn shape(&self, key: &str) -> Option<&SignalShapeRecord> {
        self.shapes.get(key)
    }

    /// Every habit he has noticed, most frequent first.
    pub fn learned(&self) -> Vec<LearnedShape> {
        let mut found: Vec<LearnedShape> =
            self.shapes.iter().filter(|(_, seen)| seen.is_habit()).map(|(key, seen)| LearnedShape::from_record(key, seen)).collect();
        found.sort_by(|a, b| b.times.cmp(&a.times).then_with(|| b.days.cmp(&a.days)).then_with(|| a.key.cmp(&b.key)));
        found
    }

    /// Every habit with a standing answer, in key order.
    pub fn answers(&self) -> Vec<SignalAnswer> {
        self.shapes
            .iter()
            .filter(|(_, seen)| seen.standing_yes || seen.never)
            .map(|(key, seen)| SignalAnswer {
                key: key.clone(),
                steps: seen.steps.clone(),
                standing_yes: seen.standing_yes,
                never: seen.never,
                safe_reversible: is_safe_reversible(&seen.steps),
            })
            .collect()
    }

    /// Applies the existing answer rules: three refusals or one "never" stop offers;
    /// "always" sets the standing yes.
    pub fn answer(&mut self, key: &str, answer: Answer) {
        let Some(seen) = self.shapes.get_mut(key) else { return };
        match answer {
            Answer::Yes => seen.accepted = seen.accepted.saturating_add(1),
            Answer::Always => {
                seen.accepted = seen.accepted.saturating_add(1);
                seen.standing_yes = true;
            }
            Answer::No => {
                seen.declined = seen.declined.saturating_add(1);
                if seen.declined >= 3 {
                    seen.never = true;
                }
                seen.standing_yes = false;
            }
            Answer::Never => {
                seen.declined = seen.declined.saturating_add(1);
                seen.never = true;
                seen.standing_yes = false;
            }
            Answer::Ignored => {}
        }
    }

    /// Takes a standing answer back. True when one was there.
    pub fn clear_answer(&mut self, key: &str) -> bool {
        let Some(seen) = self.shapes.get_mut(key) else { return false };
        let changed = seen.standing_yes || seen.never;
        seen.standing_yes = false;
        seen.never = false;
        changed
    }

    /// Revokes a standing answer or a "never" for a shape; same as [`Self::clear_answer`].
    pub fn revoke(&mut self, key: &str) -> bool {
        self.clear_answer(key)
    }

    /// Whether a standing yes covers running this shape without a card. Only a habit that is
    /// safe and reversible, still standing and not marked never qualifies.
    pub fn may_auto_run(&self, key: &str) -> bool {
        self.shapes.get(key).is_some_and(|seen| seen.is_habit() && seen.standing_yes && !seen.never && is_safe_reversible(&seen.steps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routine() -> Vec<CoarseStep> {
        vec![CoarseStep::opened_app("gnome-text-editor"), CoarseStep::shortcut("ctrl+s")]
    }

    fn learn_habit(patterns: &mut SignalPatterns, steps: &[CoarseStep]) -> LearnedShape {
        let mut noticed = None;
        for occurrence in 0..5 {
            let day_offset = if occurrence == 4 { 86_400.0 } else { 0.0 };
            let base = 1_000.0 + day_offset + occurrence as f64 * 200.0;
            for (index, step) in steps.iter().enumerate() {
                if let Some(learned) = patterns.observe(step.clone(), base + index as f64) {
                    noticed = Some(learned);
                }
            }
        }
        noticed.expect("the full shape becomes a habit on the fifth occurrence across two days")
    }

    #[test]
    fn coarse_steps_keep_only_content_free_shapes() {
        let menu = CoarseStep::menu_item("browser", "  Transfer   Funds Now ");
        let activation = CoarseStep::accessibility_activation("editor", "Button", "Reveal Password Value");
        let again = CoarseStep::accessibility_activation("editor", "button", "reveal password value");
        assert_eq!(activation, again, "names are hashed after normalization");
        assert_ne!(CoarseStep::menu_item("browser", "Save"), CoarseStep::menu_item("browser", "Delete"));
        let json = serde_json::to_string(&menu).unwrap();
        assert!(!json.contains("Transfer"), "the raw menu label is not in the step: {json}");
        assert!(json.contains("\"step\":\"menu_item\""), "{json}");
        let activation_json = serde_json::to_string(&activation).unwrap();
        assert!(!activation_json.contains("Reveal") && !activation_json.contains("Password Value"), "{activation_json}");
        assert_eq!(CoarseStep::menu_item("browser", "Save As"), CoarseStep::menu_item("browser", "save as"));
        assert_eq!(CoarseStep::shortcut(" Ctrl + S "), CoarseStep::shortcut("ctrl + s"));
        assert_eq!(NameHash::of("كتاب"), NameHash::of("کتاب"), "Arabic and Persian letters match");
        assert_eq!(NameHash::of("ITEM ۱۲").as_str(), NameHash::of("item 12").as_str(), "Persian digits match ASCII");
        assert_eq!(NameHash::of("x").as_str().len(), 16);
    }

    #[test]
    fn a_shape_becomes_a_habit_at_five_occurrences_on_two_days() {
        let mut patterns = SignalPatterns::default();
        let steps = routine();
        let mut noticed = Vec::new();
        for occurrence in 0..4 {
            let base = 1_000.0 + occurrence as f64 * 200.0;
            for (index, step) in steps.iter().enumerate() {
                if let Some(learned) = patterns.observe(step.clone(), base + index as f64) {
                    noticed.push(learned);
                }
            }
        }
        assert!(noticed.is_empty(), "four times on one day is not a habit");
        assert!(patterns.learned().is_empty());

        let base = 1_000.0 + 86_400.0 + 4.0 * 200.0;
        patterns.observe(steps[0].clone(), base);
        let learned = patterns.observe(steps[1].clone(), base + 1.0).expect("the fifth occurrence on the second day makes it a habit");
        assert_eq!((learned.times, learned.days), (5, 2));
        assert_eq!(learned.steps, steps);
        assert_eq!(learned.key, shape_key(&steps));
        assert_eq!(learned.last_seen, 86_400.0, "timestamps are rounded to the day");

        let sixth = patterns.observe(steps[0].clone(), base + 200.0);
        assert!(sixth.is_none(), "a habit is announced once");
        let sixth = patterns.observe(steps[1].clone(), base + 201.0);
        assert!(sixth.is_none());
        assert_eq!(patterns.shape(&learned.key).unwrap().times, 6);
        assert!(patterns.learned().iter().all(|h| h.times >= HABIT_TIMES && h.days >= HABIT_DAYS));
    }

    #[test]
    fn a_gap_over_the_limit_splits_sequences() {
        let mut patterns = SignalPatterns::default();
        let a = CoarseStep::opened_app("a");
        let b = CoarseStep::opened_app("b");
        let c = CoarseStep::opened_app("c");
        assert!(patterns.observe(a.clone(), 100.0).is_none());
        assert!(patterns.observe(b.clone(), 110.0).is_none());
        assert!(patterns.shape(&shape_key(&[a.clone(), b.clone()])).is_some());

        // Exactly the limit still belongs to the same sequence.
        patterns.observe(c.clone(), 230.0);
        assert!(patterns.shape(&shape_key(&[a.clone(), b.clone(), c.clone()])).is_some());

        // One millisecond beyond the limit starts a fresh buffer.
        patterns.observe(a.clone(), 230.0 + MAX_GAP_SECS + 0.001);
        assert_eq!(patterns.recent.len(), 1);
        assert!(patterns.shape(&shape_key(&[b.clone(), c.clone(), a.clone()])).is_none());
    }

    #[test]
    fn live_sequences_are_capped_at_eight_steps_and_duplicates_collapse() {
        let mut patterns = SignalPatterns::default();
        let a = CoarseStep::opened_app("a");
        let b = CoarseStep::opened_app("b");
        patterns.observe(a.clone(), 100.0);
        patterns.observe(a.clone(), 101.0);
        patterns.observe(b.clone(), 102.0);
        assert_eq!(patterns.recent.len(), 2, "consecutive identical steps are collapsed");
        assert!(patterns.shape(&shape_key(&[a, b])).is_some());

        let mut capped = SignalPatterns::default();
        for index in 0..12 {
            capped.observe(CoarseStep::opened_app(format!("app-{index}")), 100.0 + index as f64);
        }
        assert_eq!(capped.recent.len(), MAX_SHAPE_STEPS);
        assert!(capped.shapes.keys().all(|key| {
            let steps: Vec<CoarseStep> = serde_json::from_str(key).unwrap();
            steps.len() <= MAX_SHAPE_STEPS
        }));
        let last_key = shape_key(&(4..12).map(|index| CoarseStep::opened_app(format!("app-{index}"))).collect::<Vec<_>>());
        assert!(capped.shape(&last_key).is_some(), "the newest eight-step window is recorded");
    }

    #[test]
    fn the_rarest_and_oldest_shapes_are_forgotten_when_storage_is_full() {
        let mut patterns = SignalPatterns::default();
        for index in 0..(MAX_SHAPES + 5) {
            let base = 1_000.0 + index as f64 * 86_400.0;
            let first = CoarseStep::opened_app(format!("app-{index}"));
            let second = CoarseStep::opened_app(format!("tool-{index}"));
            patterns.observe(first, base);
            patterns.observe(second, base + 1.0);
        }
        assert_eq!(patterns.tracked(), MAX_SHAPES);
        for index in 0..5 {
            let gone = shape_key(&[CoarseStep::opened_app(format!("app-{index}")), CoarseStep::opened_app(format!("tool-{index}"))]);
            assert!(patterns.shape(&gone).is_none(), "oldest rarest shape {index} was forgotten");
        }
        let kept = shape_key(&[CoarseStep::opened_app("app-5"), CoarseStep::opened_app("tool-5")]);
        assert!(patterns.shape(&kept).is_some(), "the newer stored shape stays");
        let newest =
            shape_key(&[CoarseStep::opened_app(format!("app-{}", MAX_SHAPES + 4)), CoarseStep::opened_app(format!("tool-{}", MAX_SHAPES + 4))]);
        assert!(patterns.shape(&newest).is_some());

        // A more frequent shape is not forgotten ahead of rarer ones.
        let mut frequent = SignalPatterns::default();
        for repeat in 0..3 {
            let first = CoarseStep::opened_app("frequent-a");
            let second = CoarseStep::opened_app("frequent-b");
            let base = 1_000.0 + repeat as f64 * 200.0;
            frequent.observe(first, base);
            frequent.observe(second, base + 1.0);
        }
        for index in 0..MAX_SHAPES {
            let base = 1_000.0 + 1_000.0 + index as f64 * 86_400.0;
            frequent.observe(CoarseStep::opened_app(format!("other-{index}")), base);
            frequent.observe(CoarseStep::opened_app(format!("next-{index}")), base + 1.0);
        }
        assert_eq!(frequent.tracked(), MAX_SHAPES);
        let frequent_key = shape_key(&[CoarseStep::opened_app("frequent-a"), CoarseStep::opened_app("frequent-b")]);
        assert!(frequent.shape(&frequent_key).is_some(), "a repeated shape outlives one-off shapes");
    }

    #[test]
    fn pause_clears_the_live_buffer_and_keeps_learned_shapes() {
        let mut patterns = SignalPatterns::default();
        let steps = routine();
        let learned = learn_habit(&mut patterns, &steps);
        let b = steps[1].clone();
        let c = CoarseStep::overview(true);
        patterns.observe(b.clone(), 300_000.0);
        assert!(!patterns.recent.is_empty());
        patterns.pause();
        assert!(patterns.recent.is_empty());
        assert_eq!(patterns.last_step, None);
        patterns.observe(c.clone(), 300_010.0);
        assert_eq!(patterns.recent.len(), 1);
        assert!(patterns.shape(&shape_key(&[b, c])).is_none(), "nothing before a pause joins the next sequence");
        assert!(patterns.shape(&learned.key).is_some(), "learned shapes survive a pause");
    }

    #[test]
    fn answers_follow_the_habit_rules_and_revocation() {
        let mut patterns = SignalPatterns::default();
        let steps = routine();
        let learned = learn_habit(&mut patterns, &steps);
        let key = learned.key.as_str();

        patterns.answer(key, Answer::Yes);
        assert_eq!(patterns.shape(key).unwrap().accepted, 1);
        patterns.answer(key, Answer::Ignored);
        assert_eq!(patterns.shape(key).unwrap().accepted, 1);
        patterns.answer(key, Answer::No);
        assert!(!patterns.shape(key).unwrap().never);
        patterns.answer(key, Answer::Always);
        assert!(patterns.shape(key).unwrap().standing_yes);
        assert!(!patterns.shape(key).unwrap().never);
        assert_eq!(patterns.answers().len(), 1);
        assert_eq!(patterns.answers()[0].steps, steps);
        assert!(patterns.answers()[0].standing_yes && !patterns.answers()[0].never);

        patterns.answer(key, Answer::No);
        assert!(!patterns.shape(key).unwrap().standing_yes, "a refusal clears a standing yes");
        patterns.answer(key, Answer::No);
        assert!(patterns.shape(key).unwrap().never, "three refusals stop offers");
        assert!(!patterns.shape(key).unwrap().standing_yes);

        assert!(patterns.revoke(key));
        assert!(patterns.answers().is_empty());
        assert!(!patterns.shape(key).unwrap().standing_yes && !patterns.shape(key).unwrap().never);
        assert!(!patterns.revoke(key), "nothing left to take back");

        patterns.answer(key, Answer::Never);
        assert!(patterns.shape(key).unwrap().never && !patterns.shape(key).unwrap().standing_yes);
        assert!(patterns.clear_answer(key));
        patterns.answer("missing", Answer::Yes);
    }

    #[test]
    fn persistence_round_trips_without_content_or_live_history() {
        let mut patterns = SignalPatterns::default();
        let steps = vec![
            CoarseStep::menu_item("browser", "Transfer Funds Now"),
            CoarseStep::accessibility_activation("editor", "button", "Reveal Password Value"),
            CoarseStep::file_op("files", FileOpKind::Delete),
            CoarseStep::click(1, "3:2"),
            CoarseStep::shortcut("ctrl+shift+delete"),
            CoarseStep::notification("chat"),
            CoarseStep::overview(true),
        ];
        let learned = learn_habit(&mut patterns, &steps);
        patterns.answer(&learned.key, Answer::Always);
        // A step in the memory-only live buffer must never reach serialized output.
        patterns.observe(CoarseStep::opened_app("unrecorded-live-app"), 400_000.0);

        let json = serde_json::to_string(&patterns).unwrap();
        assert!(!json.contains("Transfer"), "no raw menu label in storage: {json}");
        assert!(!json.contains("Reveal"), "no raw accessible name in storage: {json}");
        assert!(!json.contains("unrecorded-live-app"), "the live buffer is not persisted: {json}");
        assert!(!json.contains("\"recent\"") && !json.contains("\"last_step\""), "live fields are skipped: {json}");
        let learned_json = serde_json::to_string(&patterns.learned()).unwrap();
        assert!(!learned_json.contains("Transfer") && !learned_json.contains("Reveal"), "{learned_json}");

        let restored: SignalPatterns = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.learned(), patterns.learned());
        assert_eq!(restored.answers(), patterns.answers());
        assert_eq!(restored.tracked(), patterns.tracked());
        assert!(restored.recent.is_empty());
        assert_eq!(restored.last_step, None);
        assert_eq!(restored.learned().iter().find(|shape| shape.steps == steps).unwrap().last_seen % 86_400.0, 0.0);
    }

    #[test]
    fn edge_and_malformed_timings_are_safe() {
        let mut patterns = SignalPatterns::default();
        let a = CoarseStep::opened_app("a");
        let b = CoarseStep::opened_app("b");
        let c = CoarseStep::opened_app("c");
        assert!(patterns.observe(a.clone(), f64::NAN).is_none());
        assert!(patterns.observe(a.clone(), f64::INFINITY).is_none());
        assert!(patterns.observe(a.clone(), f64::NEG_INFINITY).is_none());
        assert_eq!(patterns.tracked(), 0);
        assert!(patterns.recent.is_empty());

        assert!(patterns.observe(a.clone(), 500.0).is_none());
        assert!(patterns.observe(b.clone(), 510.0).is_none());
        assert!(patterns.shape(&shape_key(&[a.clone(), b.clone()])).is_some());
        // A backwards clock is a break, never a chain onto the old buffer.
        assert!(patterns.observe(c.clone(), 400.0).is_none());
        assert_eq!(patterns.recent.len(), 1);
        assert!(patterns.shape(&shape_key(&[b.clone(), c.clone()])).is_none());
        // Zero, negative and very large finite times do not panic.
        assert!(patterns.observe(a.clone(), 0.0).is_none());
        assert!(patterns.observe(b.clone(), -1.0).is_none());
        assert!(patterns.observe(a, 1e15).is_none());
        assert!(patterns.observe(b, 1e300).is_none());
    }

    #[test]
    fn safe_shapes_need_only_benign_app_openings_and_every_step_allowlisted() {
        let safe = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("org.gnome.Nautilus")];
        assert_eq!(classify_safety(&safe), ActionSafety::SafeReversible);
        assert!(is_safe_reversible(&safe));
        assert!(is_safe_reversible(&[CoarseStep::opened_app("firefox")]));

        // Money, credentials, sensitive targets, destructive tools and invalid apps ask.
        for app in ["1password", "org.gnome.Terminal", "banking", "checkout", "golden-retriever", "gparted", "  ", "رمز عبور"] {
            assert_eq!(classify_safety(&[CoarseStep::opened_app(app)]), ActionSafety::Ask, "{app} must ask");
        }

        // Every other step kind, and any mixed shape containing one, asks.
        let unsafe_shapes: Vec<Vec<CoarseStep>> = vec![
            vec![CoarseStep::click(1, "3:2")],
            vec![CoarseStep::shortcut("ctrl+s")],
            vec![CoarseStep::menu_item("browser", "Save")],
            vec![CoarseStep::file_op("files", FileOpKind::Open)],
            vec![CoarseStep::file_op("files", FileOpKind::Delete)],
            vec![CoarseStep::notification("chat")],
            vec![CoarseStep::overview(true)],
            vec![CoarseStep::accessibility_activation("browser", "button", "Pay now")],
            vec![CoarseStep::accessibility_activation("browser", "password text", "Password")],
            vec![CoarseStep::opened_app("gnome-text-editor"), CoarseStep::click(1, "3:2")],
        ];
        for shape in &unsafe_shapes {
            assert_eq!(classify_safety(shape), ActionSafety::Ask, "{shape:?} must ask");
        }
        assert_eq!(classify_safety(&[]), ActionSafety::Ask, "an empty or unknown shape asks");
    }

    #[test]
    fn a_standing_yes_auto_runs_only_safe_reversible_habits() {
        let mut patterns = SignalPatterns::default();
        let safe_steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("gnome-calculator")];
        let safe = learn_habit(&mut patterns, &safe_steps);
        assert!(safe.safe_reversible);
        assert!(!patterns.may_auto_run(&safe.key), "no standing yes yet");
        patterns.answer(&safe.key, Answer::Always);
        assert!(patterns.may_auto_run(&safe.key));

        let mut unsafe_patterns = SignalPatterns::default();
        let unsafe_steps = [CoarseStep::opened_app("gnome-text-editor"), CoarseStep::opened_app("1password")];
        let unsafe_shape = learn_habit(&mut unsafe_patterns, &unsafe_steps);
        assert!(!unsafe_shape.safe_reversible);
        unsafe_patterns.answer(&unsafe_shape.key, Answer::Always);
        assert!(!unsafe_patterns.may_auto_run(&unsafe_shape.key), "a standing yes never covers an unsafe shape");
        assert!(unsafe_patterns.answers().iter().all(|answer| !answer.safe_reversible));

        patterns.answer(&safe.key, Answer::Never);
        assert!(!patterns.may_auto_run(&safe.key), "\"never\" stops automatic runs");
    }
}
