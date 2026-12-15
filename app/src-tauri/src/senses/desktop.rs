//! Watching the focused application for the habit engine, without reading window content.

/// Remembers the last application reported, so only a real change becomes a stimulus.
#[derive(Clone, Debug, Default)]
pub struct FocusTracker {
    last: Option<String>,
}

impl FocusTracker {
    /// One sample: the app name when it differs from the last reported one.
    pub fn observe(&mut self, app: Option<&str>) -> Option<String> {
        let app = app?.trim();
        if app.is_empty() || self.last.as_deref() == Some(app) {
            return None;
        }
        self.last = Some(app.to_string());
        Some(app.to_string())
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// The polling rule: never reads while the sense is off, and starts fresh when it is back on.
#[derive(Default)]
pub struct FocusSensor {
    tracker: FocusTracker,
}

impl FocusSensor {
    pub fn new() -> Self {
        Self::default()
    }

    /// One poll. `read` is called only while tracking is allowed; turning it off resets the
    /// last app so the first poll after turning it back on reports the current app.
    pub fn poll(&mut self, allowed: bool, read: impl FnOnce() -> Option<String>) -> Option<String> {
        if !allowed {
            self.tracker.reset();
            return None;
        }
        self.tracker.observe(read().as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tracker_reports_only_changes() {
        let mut tracker = FocusTracker::default();
        assert_eq!(tracker.observe(Some("Firefox")), Some("Firefox".into()));
        assert_eq!(tracker.observe(Some("Firefox")), None);
        assert_eq!(tracker.observe(Some(" Terminal ")), Some("Terminal".into()));
        assert_eq!(tracker.observe(None), None, "unknown keeps the last app");
        assert_eq!(tracker.observe(Some("  ")), None, "a blank name is not an app");
        assert_eq!(tracker.observe(Some("Firefox")), Some("Firefox".into()));
    }

    #[test]
    fn a_disallowed_poll_does_not_read_and_resets() {
        let mut sensor = FocusSensor::new();
        let mut reads = 0;
        assert_eq!(
            sensor.poll(true, || {
                reads += 1;
                Some("Firefox".into())
            }),
            Some("Firefox".into())
        );
        assert_eq!(
            sensor.poll(false, || {
                reads += 1;
                Some("Firefox".into())
            }),
            None
        );
        assert_eq!(reads, 1, "the sense being off never touches the OS");
        assert_eq!(sensor.poll(true, || Some("Firefox".into())), Some("Firefox".into()));
    }
}
