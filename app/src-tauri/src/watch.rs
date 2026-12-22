//! Watching accessible semantic actions for repeated routine shapes (D-066, idea 3 of the
//! companion-mind design).
//!
//! The accessibility sense polls the focused control (D-060). This module turns those samples
//! into semantic observations only: the foreground application changing after a short dwell,
//! and the focused editable field's text changing while the field is allowed (not secure, not
//! in a refused window — the adapter enforces that). No keystrokes, clicks, clipboard or
//! coordinates are read. The field's text is read only while the context sense is on, compared
//! by hash and dropped; it is never stored or put in a shape, and a draft's typed step is left
//! empty for the person to fill in. When the same shape recurs across days it is learned by the
//! simulation and may become a workflow-draft offer.

use crate::senses::accessibility::AccessibleControl;
use buddy_core::workflow::WorkflowStep;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// A pause this long ends the routine shape in progress.
pub const SHAPE_GAP_SECS: f64 = 120.0;
/// An application must stay in front this long to count as opened for a routine.
const MIN_APP_DWELL_SECS: f64 = 2.0;
/// A routine has at most eight steps (the workflow limit).
const MAX_SHAPE_STEPS: usize = 8;

/// One poll's observable facts: the foreground application and the focused control (its text
/// present only when the context sense is on).
pub struct Sample<'a> {
    pub app: Option<&'a str>,
    pub control: Option<&'a AccessibleControl>,
    pub now: f64,
}

#[derive(Default)]
pub struct Tracker {
    /// The foreground application and when it came to the front.
    app: Option<(String, f64)>,
    /// The application whose OpenApp step is already at the current shape's end.
    opened_app: Option<String>,
    steps: Vec<WorkflowStep>,
    last_action_at: f64,
    /// The focused editable control's target and the hash of its text at the last sample.
    typing: Option<(String, u64)>,
}

impl Tracker {
    pub fn reset(&mut self) {
        *self = Tracker::default();
    }

    /// Whether nothing is in progress or pending.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.app.is_none() && self.typing.is_none()
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.steps.len()
    }

    /// Feeds one sample and returns every shape that finished: the gap elapsed, or the step
    /// cap was reached and a new step started a fresh shape. Steps carry semantic locators
    /// with no typed text.
    pub fn sample(&mut self, sample: Sample<'_>) -> Vec<Vec<WorkflowStep>> {
        let mut finished: Vec<Vec<WorkflowStep>> = Vec::new();
        // A quiet stretch ends the shape in progress.
        if !self.steps.is_empty()
            && sample.now - self.last_action_at > SHAPE_GAP_SECS
            && let Some(shape) = self.finish()
        {
            finished.push(shape);
        }
        if let Some(app) = sample.app.map(str::trim).filter(|app| !app.is_empty()) {
            match &self.app {
                Some((current, since)) if current == app => {
                    let since = *since;
                    if sample.now - since >= MIN_APP_DWELL_SECS {
                        self.note_app(app, sample.now, &mut finished);
                    }
                }
                _ => {
                    self.app = Some((app.to_string(), sample.now));
                    self.opened_app = None;
                }
            }
        }
        // Typing: a changed text on the same allowed editable control. The text is hashed and
        // dropped here; only the semantic target reaches the shape.
        match sample.control {
            Some(control) if control.editable && !control.secure => {
                let target_key = format!("{}|{}|{}|{}", control.app, control.frame, control.role, control.name);
                // The context sense reads the text; without it text is None and typing is not
                // observed at all.
                match control.text.as_deref() {
                    Some(text) => {
                        let mut hasher = DefaultHasher::new();
                        target_key.hash(&mut hasher);
                        text.hash(&mut hasher);
                        let digest = hasher.finish();
                        match &self.typing {
                            Some((key, old)) if key == &target_key && old != &digest => {
                                if !text.trim().is_empty() {
                                    self.note_typing(control, sample.now, &mut finished);
                                }
                                self.typing = Some((target_key, digest));
                            }
                            _ => {
                                self.typing = Some((target_key, digest));
                            }
                        }
                    }
                    None => self.typing = None,
                }
            }
            _ => self.typing = None,
        }
        finished
    }

    fn note_app(&mut self, app: &str, now: f64, finished: &mut Vec<Vec<WorkflowStep>>) {
        if self.opened_app.as_deref() == Some(app) {
            return;
        }
        let step = WorkflowStep::OpenApp { app: app.to_string() };
        self.push(step, now, finished);
        self.opened_app = Some(app.to_string());
    }

    fn note_typing(&mut self, control: &AccessibleControl, now: f64, finished: &mut Vec<Vec<WorkflowStep>>) {
        self.ensure_open(&control.app, now, finished);
        let step = WorkflowStep::TypeText {
            app: control.app.trim().to_string(),
            frame: control.frame.trim().to_string(),
            role: control.role.trim().to_string(),
            name: control.name.trim().to_string(),
            text: String::new(),
        };
        // Repeated changes in the same field are one step; the activity clock still moves so
        // a long typing session does not split the shape.
        if self.steps.last() == Some(&step) {
            self.last_action_at = now;
            return;
        }
        self.push(step, now, finished);
    }

    fn ensure_open(&mut self, app: &str, now: f64, finished: &mut Vec<Vec<WorkflowStep>>) {
        let app = app.trim();
        if app.is_empty() || self.opened_app.as_deref() == Some(app) {
            return;
        }
        let step = WorkflowStep::OpenApp { app: app.to_string() };
        if self.steps.last() != Some(&step) {
            self.push(step, now, finished);
        }
        self.opened_app = Some(app.to_string());
    }

    fn push(&mut self, step: WorkflowStep, now: f64, finished: &mut Vec<Vec<WorkflowStep>>) {
        if self.steps.len() >= MAX_SHAPE_STEPS
            && let Some(shape) = self.finish()
        {
            finished.push(shape);
        }
        self.steps.push(step);
        self.last_action_at = now;
    }

    fn finish(&mut self) -> Option<Vec<WorkflowStep>> {
        let steps = std::mem::take(&mut self.steps);
        self.last_action_at = 0.0;
        self.opened_app = None;
        // A routine needs at least two steps; an app-only shape needs two distinct apps (the
        // same rules a saved routine uses).
        if steps.len() < 2 {
            return None;
        }
        if steps.iter().all(|step| matches!(step, WorkflowStep::OpenApp { .. })) {
            let mut apps: Vec<String> = steps
                .iter()
                .filter_map(|step| match step {
                    WorkflowStep::OpenApp { app } => Some(app.to_lowercase()),
                    _ => None,
                })
                .collect();
            apps.sort();
            apps.dedup();
            if apps.len() < 2 {
                return None;
            }
        }
        Some(steps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(app: &str, frame: &str, role: &str, name: &str, editable: bool, secure: bool, text: Option<&str>) -> AccessibleControl {
        AccessibleControl {
            app: app.into(),
            frame: frame.into(),
            role: role.into(),
            name: name.into(),
            editable,
            secure,
            text: text.map(str::to_string),
        }
    }

    #[test]
    fn a_routine_is_the_opened_app_and_the_edited_field_with_no_typed_text() {
        let mut tracker = Tracker::default();
        // The app comes to the front; less than the two-second dwell is not a step yet.
        assert!(tracker.sample(Sample { app: Some("browser"), control: None, now: 0.0 }).is_empty());
        assert!(tracker.sample(Sample { app: Some("browser"), control: None, now: 1.0 }).is_empty());
        assert_eq!(tracker.pending_len(), 0);
        assert!(tracker.sample(Sample { app: Some("browser"), control: None, now: 2.0 }).is_empty());
        assert_eq!(tracker.pending_len(), 1, "the settled app is an OpenApp step");

        // Focusing a field with existing text is not typing; a later change in that same
        // field is one TypeText step, and the text itself never enters the shape.
        let field = control("browser", "Invoices", "text", "Reference", true, false, Some(""));
        assert!(tracker.sample(Sample { app: Some("browser"), control: Some(&field), now: 3.0 }).is_empty());
        let typed = control("browser", "Invoices", "text", "Reference", true, false, Some("INV-2026"));
        assert!(tracker.sample(Sample { app: Some("browser"), control: Some(&typed), now: 4.0 }).is_empty());
        let more = control("browser", "Invoices", "text", "Reference", true, false, Some("INV-2026-07"));
        assert!(tracker.sample(Sample { app: Some("browser"), control: Some(&more), now: 5.0 }).is_empty());
        let shape = tracker
            .sample(Sample { app: Some("browser"), control: None, now: 5.0 + SHAPE_GAP_SECS + 1.0 })
            .pop()
            .expect("the gap finished the shape");
        assert_eq!(shape.len(), 2, "OpenApp then one TypeText, repeated changes collapse");
        assert_eq!(shape[0], WorkflowStep::OpenApp { app: "browser".into() });
        match &shape[1] {
            WorkflowStep::TypeText { app, frame, role, name, text } => {
                assert_eq!((app.as_str(), frame.as_str(), role.as_str(), name.as_str()), ("browser", "Invoices", "text", "Reference"));
                assert_eq!(text, "", "the typed text is never stored in a shape or draft");
            }
            other => panic!("expected TypeText, got {other:?}"),
        }
        assert!(!format!("{shape:?}").contains("INV-2026"), "no typed value is kept anywhere");
    }

    #[test]
    fn secure_and_read_only_fields_and_focus_changes_are_not_typing() {
        let mut tracker = Tracker::default();
        tracker.sample(Sample { app: Some("browser"), control: None, now: 0.0 });
        tracker.sample(Sample { app: Some("browser"), control: None, now: 3.0 });
        // A password field is refused even if the adapter somehow returned text.
        let secret_one = control("browser", "Login", "password", "Password", true, true, Some("a"));
        let secret_two = control("browser", "Login", "password", "Password", true, true, Some("ab"));
        tracker.sample(Sample { app: Some("browser"), control: Some(&secret_one), now: 4.0 });
        tracker.sample(Sample { app: Some("browser"), control: Some(&secret_two), now: 5.0 });
        // A read-only control is not typed into.
        let read_only_one = control("browser", "Invoices", "text", "Total", false, false, Some("1"));
        let read_only_two = control("browser", "Invoices", "text", "Total", false, false, Some("2"));
        tracker.sample(Sample { app: Some("browser"), control: Some(&read_only_one), now: 6.0 });
        tracker.sample(Sample { app: Some("browser"), control: Some(&read_only_two), now: 7.0 });
        // Moving focus to a field that already has text is not typing either.
        let prefilled = control("browser", "Invoices", "text", "Customer", true, false, Some("Acme"));
        tracker.sample(Sample { app: Some("browser"), control: Some(&prefilled), now: 8.0 });
        let shape = tracker.sample(Sample { app: Some("browser"), control: None, now: 200.0 }).pop();
        assert!(shape.is_none(), "only the OpenApp step existed, so no shape was finished");
    }

    #[test]
    fn two_apps_with_a_gap_between_them_make_two_steps_and_a_short_one_is_dropped() {
        let mut tracker = Tracker::default();
        tracker.sample(Sample { app: Some("browser"), control: None, now: 0.0 });
        tracker.sample(Sample { app: Some("browser"), control: None, now: 3.0 });
        tracker.sample(Sample { app: Some("editor"), control: None, now: 4.0 });
        tracker.sample(Sample { app: Some("editor"), control: None, now: 7.0 });
        let shape =
            tracker.sample(Sample { app: Some("editor"), control: None, now: 7.0 + SHAPE_GAP_SECS + 1.0 }).pop().expect("two apps make a shape");
        assert_eq!(shape, vec![WorkflowStep::OpenApp { app: "browser".into() }, WorkflowStep::OpenApp { app: "editor".into() }]);

        // A single step is never a routine.
        let mut tracker = Tracker::default();
        tracker.sample(Sample { app: Some("browser"), control: None, now: 0.0 });
        tracker.sample(Sample { app: Some("browser"), control: None, now: 3.0 });
        assert!(tracker.sample(Sample { app: Some("browser"), control: None, now: 300.0 }).is_empty());
    }

    #[test]
    fn the_step_cap_finishes_a_shape_and_reset_forgets_everything() {
        let mut tracker = Tracker::default();
        tracker.sample(Sample { app: Some("browser"), control: None, now: 0.0 });
        tracker.sample(Sample { app: Some("browser"), control: None, now: 3.0 });
        let mut finished = Vec::new();
        let mut text = String::new();
        for index in 0..8 {
            let name = format!("Field {index}");
            // A fresh field starts with an empty value, then changes to a real one.
            let empty = control("browser", "Invoices", "text", &name, true, false, Some(&text));
            tracker.sample(Sample { app: Some("browser"), control: Some(&empty), now: 10.0 + index as f64 * 2.0 });
            text.push('x');
            let typed = control("browser", "Invoices", "text", &name, true, false, Some(&text));
            let now = 11.0 + index as f64 * 2.0;
            finished.extend(tracker.sample(Sample { app: Some("browser"), control: Some(&typed), now }));
        }
        assert_eq!(finished.len(), 1, "the ninth step cap finished the eight-step shape");
        assert_eq!(finished[0].len(), 8);
        tracker.reset();
        assert!(tracker.is_empty());
    }
}
