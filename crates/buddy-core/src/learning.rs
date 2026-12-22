//! Learning routine shapes from watched accessible actions (D-066).
//!
//! A shape is the ordered sequence of semantic steps the person repeated across apps: opening
//! an application and typing into an accessible field. It is observed by the shell through
//! the accessibility sense; nothing here touches the OS, a model or the network, and no typed
//! text is ever part of a shape or a draft. A shape becomes a habit with the same threshold
//! and answer rules as the application-order patterns (FR-PAT-1, FR-PAT-2): five occurrences
//! on two distinct days; yes, always, not now and never; three refusals or one "never" stop
//! the offers for that shape.

use crate::patterns::{HABIT_DAYS, HABIT_TIMES};
use crate::sim::Answer;
use crate::workflow::WorkflowStep;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Shapes tracked at once; the rarest is forgotten first.
pub const MAX_SHAPES: usize = 100;

/// One observed shape: its semantic steps, how often and on how many days it occurred, and the
/// person's answers about preparing a draft from it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShapeRecord {
    pub steps: Vec<WorkflowStep>,
    pub times: u32,
    pub days: u32,
    pub last_day: i64,
    pub last_seen: f64,
    pub accepted: u32,
    pub declined: u32,
    pub standing_yes: bool,
    pub never: bool,
    pub last_offer: f64,
}

impl ShapeRecord {
    pub fn is_habit(&self) -> bool {
        self.times >= HABIT_TIMES && self.days >= HABIT_DAYS
    }
}

/// What `Learning::record` learned from one finished shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeUpdate {
    pub key: String,
    /// True only on the occurrence that first crossed the habit threshold.
    pub became_habit: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Learning {
    shapes: BTreeMap<String, ShapeRecord>,
    /// The latest time any shape was offered, for the global ten-minute gap (FR-PAT-2).
    last_offer: f64,
}

impl Learning {
    /// Records one occurrence of a shape and answers whether it just became a habit.
    pub fn record(&mut self, key: &str, steps: &[WorkflowStep], now: f64) -> ShapeUpdate {
        let day = (now / 86_400.0) as i64;
        let record = self.shapes.entry(key.to_string()).or_insert_with(|| ShapeRecord { steps: steps.to_vec(), ..Default::default() });
        let was_habit = record.is_habit();
        record.times += 1;
        if record.last_day != day || record.days == 0 {
            record.days += 1;
            record.last_day = day;
        }
        record.last_seen = now;
        let became_habit = !was_habit && record.is_habit();
        self.forget_the_rarest();
        ShapeUpdate { key: key.to_string(), became_habit }
    }

    pub fn shape(&self, key: &str) -> Option<&ShapeRecord> {
        self.shapes.get(key)
    }

    pub fn latest_offer(&self) -> f64 {
        self.last_offer
    }

    /// Marks a shape as offered now, for both the global and the per-shape cooldowns.
    pub fn mark_offered(&mut self, key: &str, now: f64) {
        if let Some(record) = self.shapes.get_mut(key) {
            record.last_offer = now;
        }
        self.last_offer = now;
    }

    /// How the person answered an offer about a shape. Same rules as an application-order
    /// habit: three refusals or one "never" stop it; "always" sets the standing answer.
    pub fn answer(&mut self, key: &str, answer: Answer) {
        let Some(record) = self.shapes.get_mut(key) else { return };
        match answer {
            Answer::Yes => record.accepted += 1,
            Answer::Always => {
                record.accepted += 1;
                record.standing_yes = true;
            }
            Answer::No => {
                record.declined += 1;
                if record.declined >= 3 {
                    record.never = true;
                }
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

    fn forget_the_rarest(&mut self) {
        while self.shapes.len() > MAX_SHAPES {
            let Some(rarest) = self
                .shapes
                .iter()
                .min_by(|a, b| (a.1.times, a.1.last_seen).partial_cmp(&(b.1.times, b.1.last_seen)).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            self.shapes.remove(&rarest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> Vec<WorkflowStep> {
        vec![
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Invoices".into(),
                role: "text".into(),
                name: "Reference".into(),
                text: String::new(),
            },
        ]
    }

    #[test]
    fn a_shape_becomes_a_habit_at_five_occurrences_on_two_days() {
        let mut learning = Learning::default();
        let steps = shape();
        let day = 86_400.0;
        let mut became = Vec::new();
        for index in 0..4 {
            became.push(learning.record("k", &steps, 1_000.0 + index as f64).became_habit);
        }
        assert!(became.iter().all(|value| !value), "four times on one day is not a habit yet");
        let fourth = learning.record("k", &steps, 1_000.0 + day).became_habit;
        assert!(fourth, "the fifth occurrence on the second day makes it a habit");
        let sixth = learning.record("k", &steps, 1_000.0 + day + 60.0).became_habit;
        assert!(!sixth, "it is announced only once when it becomes a habit");
        let record = learning.shape("k").expect("the shape is kept");
        assert_eq!((record.times, record.days), (6, 2));
        assert_eq!(record.steps, steps);
    }

    #[test]
    fn answers_follow_the_habit_rules() {
        let mut learning = Learning::default();
        learning.record("k", &shape(), 1.0);
        learning.answer("k", Answer::Yes);
        assert_eq!(learning.shape("k").unwrap().accepted, 1);
        learning.answer("k", Answer::Ignored);
        assert_eq!(learning.shape("k").unwrap().accepted, 1, "an ignored offer changes nothing");

        learning.record("n", &shape(), 1.0);
        learning.answer("n", Answer::No);
        assert!(!learning.shape("n").unwrap().never, "one refusal is not never");
        learning.answer("n", Answer::No);
        learning.answer("n", Answer::No);
        assert!(learning.shape("n").unwrap().never, "three refusals stop it");
        assert!(!learning.shape("n").unwrap().standing_yes);

        learning.record("a", &shape(), 1.0);
        learning.answer("a", Answer::Always);
        assert!(learning.shape("a").unwrap().standing_yes);
        learning.answer("a", Answer::Never);
        assert!(learning.shape("a").unwrap().never && !learning.shape("a").unwrap().standing_yes);

        learning.answer("unknown", Answer::Yes);
    }

    #[test]
    fn the_rarest_shapes_are_forgotten_and_learning_round_trips() {
        let mut learning = Learning::default();
        for index in 0..(MAX_SHAPES + 5) {
            learning.record(&format!("shape-{index}"), &shape(), 1_000.0 + index as f64);
        }
        assert!(learning.shape("shape-0").is_none(), "the oldest rarest shape was forgotten");
        assert!(learning.shape(&format!("shape-{}", MAX_SHAPES + 4)).is_some());
        learning.mark_offered("shape-4", 2_000.0);
        assert_eq!(learning.latest_offer(), 2_000.0);
        let restored: Learning = serde_json::from_str(&serde_json::to_string(&learning).unwrap()).unwrap();
        assert_eq!(restored, learning);
    }
}
