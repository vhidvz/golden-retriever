//! The automatic screen glance schedule (FR-SENSE-3): a pure timer, tested without hardware.
//!
//! After the glances sense is enabled, he waits five minutes, then takes at most one glance
//! every twenty minutes. A glance due while the person is away or the screen is ducked is not
//! taken; the schedule stays due, so the first active poll takes it once and reschedules.
//! Switching the sense or screen off resets the wait, so turning it back on starts fresh.

/// The wait after the sense is switched on before the first glance.
pub const FIRST_AFTER: f64 = 300.0;
/// The least time between two glances.
pub const EVERY: f64 = 1_200.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlanceDecision {
    /// The glances or screen sense is off, or privacy is on: nothing is read.
    Off,
    /// Not due yet.
    Waiting,
    /// Take one frame, summarize it locally, drop the frame, and reschedule.
    Capture,
    /// Due, but the person is away or the screen is ducked; wait for an active poll.
    Skipped,
}

#[derive(Default)]
pub struct GlanceScheduler {
    next_due: Option<f64>,
}

impl GlanceScheduler {
    pub fn new() -> GlanceScheduler {
        GlanceScheduler::default()
    }

    pub fn poll(&mut self, now: f64, enabled: bool, active: bool) -> GlanceDecision {
        if !enabled {
            self.next_due = None;
            return GlanceDecision::Off;
        }
        match self.next_due {
            None => {
                self.next_due = Some(now + FIRST_AFTER);
                GlanceDecision::Waiting
            }
            Some(due) if now < due => GlanceDecision::Waiting,
            Some(_) => {
                if active {
                    self.next_due = Some(now + EVERY);
                    GlanceDecision::Capture
                } else {
                    GlanceDecision::Skipped
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_glance_waits_five_minutes_then_runs_every_twenty() {
        let mut schedule = GlanceScheduler::new();
        assert_eq!(schedule.poll(0.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(299.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(300.0, true, true), GlanceDecision::Capture);
        assert_eq!(schedule.poll(301.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(1_499.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(1_500.0, true, true), GlanceDecision::Capture);
        assert_eq!(schedule.poll(2_700.0, true, true), GlanceDecision::Capture);
    }

    #[test]
    fn a_due_glance_is_skipped_while_away_or_ducked_and_taken_when_active() {
        let mut schedule = GlanceScheduler::new();
        schedule.poll(0.0, true, true);
        assert_eq!(schedule.poll(300.0, true, false), GlanceDecision::Skipped);
        assert_eq!(schedule.poll(310.0, true, false), GlanceDecision::Skipped);
        assert_eq!(schedule.poll(320.0, true, true), GlanceDecision::Capture, "the pending glance is not lost");
        assert_eq!(schedule.poll(321.0, true, true), GlanceDecision::Waiting, "and the twenty-minute spacing starts then");
        assert_eq!(schedule.poll(1_519.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(1_520.0, true, true), GlanceDecision::Capture);
    }

    #[test]
    fn turning_glances_off_resets_the_five_minute_wait() {
        let mut schedule = GlanceScheduler::new();
        schedule.poll(0.0, true, true);
        assert_eq!(schedule.poll(299.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(300.0, false, true), GlanceDecision::Off);
        assert_eq!(schedule.poll(301.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(600.0, true, true), GlanceDecision::Waiting);
        assert_eq!(schedule.poll(601.0, true, true), GlanceDecision::Capture);
    }
}
