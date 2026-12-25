//! Content-free desktop signal listeners (OQ-32): pointer clicks on a coarse grid and
//! accessibility control activations, plus the honest availability state of every signal.
//!
//! The OS probes live here behind `cfg` blocks and the [`Platform`](super::Platform) seam, so
//! tests drive clicks and activations without a display. Nothing in this module keeps a
//! pointer history, typed text, clipboard content, a screenshot or a window path: a click is
//! only a button number and a 16x9 cell, and an activation is only its application, role and
//! hashed accessible name.

use buddy_core::LearnedShape;
use buddy_core::signals::{CoarseStep, NameHash, SignalAnswer};
use serde::Serialize;

/// Coarse screen grid for a click region: columns by rows. Neither coordinate nor path is kept.
pub const GRID_COLS: u32 = 16;
pub const GRID_ROWS: u32 = 9;

/// One raw pointer reading from the platform. `buttons` is a bitmask: bit 0 left, bit 1
/// middle, bit 2 right. Only the transitions matter; no history is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerSample {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub buttons: u8,
}

impl PointerSample {
    /// The coarse `column:row` cell on the 16x9 grid, clamped to the screen.
    pub fn region(&self) -> String {
        region_for(self.x, self.y, self.width, self.height)
    }
}

pub fn region_for(x: i32, y: i32, width: u32, height: u32) -> String {
    let width = u64::from(width.max(1));
    let height = u64::from(height.max(1));
    let x = (x.max(0) as u64).min(width - 1);
    let y = (y.max(0) as u64).min(height - 1);
    let column = (x * u64::from(GRID_COLS) / width).min(u64::from(GRID_COLS - 1));
    let row = (y * u64::from(GRID_ROWS) / height).min(u64::from(GRID_ROWS - 1));
    format!("{column}:{row}")
}

/// Turns successive pointer readings into coarse click steps: a newly pressed button becomes
/// [`CoarseStep::Click`] with its button number and coarse cell. The first reading only sets
/// the baseline, and nothing but the last button mask is kept.
#[derive(Clone, Debug, Default)]
pub struct ClickSensor {
    last_buttons: Option<u8>,
}

impl ClickSensor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets the baseline so turning the sense back on never turns a held button into a click.
    pub fn reset(&mut self) {
        self.last_buttons = None;
    }

    /// One sample: a click only for a button that was not pressed in the previous sample.
    pub fn observe(&mut self, sample: &PointerSample) -> Option<CoarseStep> {
        let current = sample.buttons & 0b111;
        let previous = self.last_buttons.replace(current)?;
        let newly_pressed = current & !previous;
        if newly_pressed == 0 {
            return None;
        }
        let bit = newly_pressed.trailing_zeros().min(2);
        let button = bit + 1;
        Some(CoarseStep::click(button, sample.region()))
    }
}

/// Turns focused accessible control changes into content-free activation steps. Only app,
/// normalized role and a stable hash of the name are kept; a secure or password control is
/// skipped and no text is ever read here.
#[derive(Clone, Debug, Default)]
pub struct ActivationTracker {
    last: Option<CoarseStep>,
}

impl ActivationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.last = None;
    }

    /// One focused control: a step only when the control differs from the previous reading.
    pub fn observe(&mut self, control: Option<&super::accessibility::AccessibleControl>) -> Option<CoarseStep> {
        let Some(control) = control else {
            self.last = None;
            return None;
        };
        if control.secure || super::accessibility::is_password_role(&control.role) {
            self.last = None;
            return None;
        }
        if control.app.trim().is_empty() || control.role.trim().is_empty() {
            self.last = None;
            return None;
        }
        let step = CoarseStep::AccessibilityActivation {
            app: control.app.trim().to_string(),
            role: super::accessibility::normalise_role(&control.role),
            name_hash: NameHash::of(&control.name),
        };
        if self.last.as_ref() == Some(&step) {
            return None;
        }
        self.last = Some(step.clone());
        Some(step)
    }
}

/// Which signal sources this platform/session can actually read. A source with no honest
/// implementation stays false and is shown as unavailable, never guessed at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SignalAvailability {
    /// Pointer clicks on the coarse grid (Linux X11/XWayland, Windows).
    pub pointer_click: bool,
    /// Accessibility control activations through AT-SPI (Linux) or UI Automation (Windows).
    pub accessibility_activation: bool,
    /// No raw keyboard hook: shortcuts are unavailable until an accessible source exposes them.
    pub shortcuts: bool,
    /// Menu items are unavailable until an accessible action exposes them.
    pub menu: bool,
    /// File operations are unavailable until a documented per-app signal exposes them.
    pub file_ops: bool,
    /// Notification source (owning app only) is unavailable where the shell exposes none.
    pub notifications: bool,
    /// Desktop overview state is unavailable where the shell exposes none.
    pub overview: bool,
}

/// One learned shape as the Senses page reads it: coarse steps, counts and answer state only.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SignalShapeView {
    pub key: String,
    pub steps: Vec<CoarseStep>,
    pub times: u32,
    pub days: u32,
    pub accepted: u32,
    pub declined: u32,
    pub standing_yes: bool,
    pub never: bool,
    /// Recomputed from the core allowlist; never trusted from storage.
    pub safe_reversible: bool,
    /// Whether a standing yes may let the shell run it without a card. Unsafe shapes always
    /// ask, and the skill policy remains final.
    pub auto_run: bool,
}

/// One standing answer on a learned shape, with its revocation key and auto-run eligibility.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SignalAnswerView {
    pub key: String,
    pub steps: Vec<CoarseStep>,
    pub standing_yes: bool,
    pub never: bool,
    pub safe_reversible: bool,
    pub auto_run: bool,
}

impl SignalShapeView {
    pub fn from_core(shape: &LearnedShape, auto_run: bool) -> Self {
        Self {
            key: shape.key.clone(),
            steps: shape.steps.clone(),
            times: shape.times,
            days: shape.days,
            accepted: shape.accepted,
            declined: shape.declined,
            standing_yes: shape.standing_yes,
            never: shape.never,
            safe_reversible: shape.safe_reversible,
            auto_run,
        }
    }
}

impl SignalAnswerView {
    pub fn from_core(answer: &SignalAnswer, auto_run: bool) -> Self {
        Self {
            key: answer.key.clone(),
            steps: answer.steps.clone(),
            standing_yes: answer.standing_yes,
            never: answer.never,
            safe_reversible: answer.safe_reversible,
            auto_run,
        }
    }
}

/// The Senses page's view of the signal listeners and learned patterns.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SignalsView {
    /// The pointer listener is sampling now (desktop sense on and privacy off).
    pub desktop_on: bool,
    /// Accessibility activations are being observed now (accessibility and desktop senses on,
    /// privacy off).
    pub accessibility_on: bool,
    pub availability: SignalAvailability,
    pub learned: Vec<SignalShapeView>,
    pub answers: Vec<SignalAnswerView>,
}

/// Reads one pointer sample from this platform, or `None` when it has no honest source.
pub fn platform_pointer_sample() -> Option<PointerSample> {
    #[cfg(target_os = "linux")]
    {
        linux::pointer_sample()
    }
    #[cfg(windows)]
    {
        windows::pointer_sample()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::PointerSample;
    use std::sync::{Mutex, OnceLock};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, KeyButMask};
    use x11rb::rust_connection::RustConnection;

    struct X11Pointer {
        connection: RustConnection,
        root: u32,
        width: u32,
        height: u32,
    }

    static POINTER: OnceLock<Mutex<Option<X11Pointer>>> = OnceLock::new();

    /// X11/XWayland pointer state through `QueryPointer` on the root window. Wayland-native
    /// sessions with no X display return `None`, so the page shows the signal unavailable.
    pub fn pointer_sample() -> Option<PointerSample> {
        let cell = POINTER.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().ok()?;
        if guard.is_none() {
            let (connection, screen_num) = x11rb::connect(None).ok()?;
            let (root, width, height) = {
                let screen = connection.setup().roots.get(screen_num)?;
                (screen.root, u32::from(screen.width_in_pixels), u32::from(screen.height_in_pixels))
            };
            if width == 0 || height == 0 {
                return None;
            }
            *guard = Some(X11Pointer { connection, root, width, height });
        }
        let pointer = guard.as_ref()?;
        let reply = match pointer.connection.query_pointer(pointer.root).ok().and_then(|cookie| cookie.reply().ok()) {
            Some(reply) => reply,
            None => {
                *guard = None;
                return None;
            }
        };
        let mask = reply.mask;
        let mut buttons = 0u8;
        if mask.contains(KeyButMask::BUTTON1) {
            buttons |= 1;
        }
        if mask.contains(KeyButMask::BUTTON2) {
            buttons |= 2;
        }
        if mask.contains(KeyButMask::BUTTON3) {
            buttons |= 4;
        }
        Some(PointerSample { x: i32::from(reply.root_x), y: i32::from(reply.root_y), width: pointer.width, height: pointer.height, buttons })
    }
}

#[cfg(windows)]
mod windows {
    use super::PointerSample;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    /// Windows pointer state: cursor position, screen size and mouse button state. No raw
    /// keyboard hook and no content are read here.
    pub fn pointer_sample() -> Option<PointerSample> {
        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        if width <= 0 || height <= 0 {
            return None;
        }
        let pressed = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        let mut buttons = 0u8;
        if pressed(VK_LBUTTON) {
            buttons |= 1;
        }
        if pressed(VK_MBUTTON) {
            buttons |= 2;
        }
        if pressed(VK_RBUTTON) {
            buttons |= 4;
        }
        Some(PointerSample { x: point.x, y: point.y, width: width as u32, height: height as u32, buttons })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::senses::accessibility::AccessibleControl;

    fn sample(x: i32, y: i32, buttons: u8) -> PointerSample {
        PointerSample { x, y, width: 1600, height: 900, buttons }
    }

    #[test]
    fn clicks_keep_only_a_button_and_a_coarse_cell_with_no_history() {
        let mut sensor = ClickSensor::new();
        // The first sample sets the baseline: a button held while the sense starts is not a click.
        assert_eq!(sensor.observe(&sample(10, 10, 1)), None);
        assert_eq!(sensor.observe(&sample(10, 10, 1)), None, "a held button is not a second click");
        // A release then a new press in another cell becomes one coarse click.
        assert_eq!(sensor.observe(&sample(10, 10, 0)), None);
        let click = sensor.observe(&sample(1599, 899, 1)).expect("a new left press");
        assert_eq!(click, CoarseStep::click(1, "15:8"));
        assert_eq!(sensor.observe(&sample(1599, 899, 1)), None, "nothing until release and press again");
        assert_eq!(sensor.observe(&sample(0, 0, 0)), None);
        assert_eq!(sensor.observe(&sample(0, 0, 2)), Some(CoarseStep::click(2, "0:0")), "middle button is 2");
        assert_eq!(sensor.observe(&sample(800, 450, 0)), None);
        assert_eq!(sensor.observe(&sample(800, 450, 4)), Some(CoarseStep::click(3, "8:4")), "right button is 3");
        // A reset clears the baseline, so turning the sense back on never invents a click.
        sensor.reset();
        assert_eq!(sensor.observe(&sample(800, 450, 1)), None);
    }

    #[test]
    fn the_grid_is_16_by_9_and_clamps_outside_coordinates() {
        assert_eq!(region_for(0, 0, 1600, 900), "0:0");
        assert_eq!(region_for(99, 99, 1600, 900), "0:0");
        assert_eq!(region_for(100, 100, 1600, 900), "1:1");
        assert_eq!(region_for(1600, 900, 1600, 900), "15:8");
        assert_eq!(region_for(-50, -50, 1600, 900), "0:0");
        assert_eq!(region_for(10, 10, 0, 0), "0:0", "a missing screen size never panics or guesses a cell");
        let click = CoarseStep::click(1, sample(1234, 567, 1).region());
        let json = serde_json::to_string(&click).unwrap();
        assert!(json.contains("\"12:5\""), "{json}");
        assert!(!json.contains("1234") && !json.contains("567"), "raw coordinates are not part of a click step: {json}");
    }

    fn control(app: &str, role: &str, name: &str, secure: bool) -> AccessibleControl {
        AccessibleControl {
            app: app.into(),
            frame: "Notes".into(),
            role: role.into(),
            name: name.into(),
            editable: role.contains("text"),
            secure,
            text: Some("hidden field text".into()),
        }
    }

    #[test]
    fn activations_keep_only_a_role_and_a_name_hash_and_skip_secure_controls() {
        let mut tracker = ActivationTracker::new();
        let save = control("editor", "push button", "Save Document", false);
        let step = tracker.observe(Some(&save)).expect("a focused control activation");
        assert_eq!(step.required_sense(), "accessibility");
        let json = serde_json::to_string(&step).unwrap();
        assert!(!json.contains("Save Document") && !json.contains("hidden field text"), "no raw name or text: {json}");
        assert_eq!(tracker.observe(Some(&save)), None, "the same control is not activated twice");
        let same_name_other_case = control("editor", "button", "  save   document ", false);
        assert_eq!(tracker.observe(Some(&same_name_other_case)), None, "names hash after normalization");
        let open = control("editor", "button", "Open Document", false);
        assert!(tracker.observe(Some(&open)).is_some());
        let password = control("editor", "password text", "Password", true);
        assert_eq!(tracker.observe(Some(&password)), None, "a password control is never a shape");
        assert_eq!(tracker.observe(None), None);
        assert!(tracker.observe(Some(&open)).is_some(), "returning to the same control after none is a new activation");
    }

    #[test]
    fn unavailable_sources_are_reported_honestly() {
        let availability = SignalAvailability::default();
        assert!(!availability.pointer_click);
        assert!(!availability.accessibility_activation);
        assert!(!availability.shortcuts);
        assert!(!availability.menu);
        assert!(!availability.file_ops);
        assert!(!availability.notifications);
        assert!(!availability.overview);
        let view = SignalsView::default();
        let json = serde_json::to_string(&view).unwrap();
        assert!(json.contains("\"pointer_click\":false"));
    }
}
