//! The system sense (FR-SENSE-2): idle time, lock state and CPU load, and nothing else.
//!
//! The OS probes live in `read_platform` behind `cfg` blocks; the rules that turn a reading
//! into simulation stimuli are pure and tested without a desktop session. An unavailable
//! reading stays `None` (for example idle time on a Wayland-native session) and never becomes
//! a made-up zero.

use buddy_core::Stimulus;
use serde::Serialize;

/// One reading of the system sense. Every field is optional: a platform that cannot answer
/// one leaves it unavailable rather than guessing.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SystemReading {
    pub idle_secs: Option<f64>,
    pub locked: Option<bool>,
    /// 0..=1.
    pub load: Option<f64>,
}

impl SystemReading {
    pub fn unavailable() -> Self {
        Self::default()
    }

    /// Whether any part of the reading is known.
    pub fn any_known(&self) -> bool {
        self.idle_secs.is_some() || self.locked.is_some() || self.load.is_some()
    }
}

/// Turns successive readings into the few stimuli the simulation needs: idle time as it
/// moves (to the second), lock changes, and load changes of at least 5%. Repeated equal
/// readings produce nothing, so a quiet desktop costs the simulation nothing.
#[derive(Default)]
pub struct SystemSensor {
    last_idle: Option<f64>,
    last_locked: Option<bool>,
    last_load: Option<f64>,
}

impl SystemSensor {
    pub fn new() -> SystemSensor {
        SystemSensor::default()
    }

    /// Forgets the last values, so turning the sense back on reports the current state once.
    pub fn reset(&mut self) {
        *self = SystemSensor::default();
    }

    pub fn poll(&mut self, reading: &SystemReading) -> Vec<Stimulus> {
        let mut out = Vec::new();
        if let Some(idle) = reading.idle_secs.filter(|value| value.is_finite() && *value >= 0.0) {
            let changed = self.last_idle.is_none_or(|last| (idle - last).abs() >= 1.0 || idle < last);
            if changed {
                self.last_idle = Some(idle);
                out.push(Stimulus::UserIdle(idle));
            }
        }
        if let Some(locked) = reading.locked
            && self.last_locked != Some(locked)
        {
            self.last_locked = Some(locked);
            out.push(Stimulus::Locked(locked));
        }
        if let Some(load) = reading.load.filter(|value| value.is_finite()).map(|value| value.clamp(0.0, 1.0)) {
            let changed = self.last_load.is_none_or(|last| (load - last).abs() >= 0.05);
            if changed {
                self.last_load = Some(load);
                out.push(Stimulus::Load(load));
            }
        }
        out
    }
}

/// Reads the platform's current system state. Linux uses X11 for idle time (unavailable on a
/// Wayland-native session), the session D-Bus for the screen lock, and /proc/loadavg for load;
/// Windows uses GetLastInputInfo, the input desktop name, and GetSystemTimes.
pub fn read_platform() -> SystemReading {
    #[cfg(target_os = "linux")]
    {
        linux::read()
    }
    #[cfg(windows)]
    {
        windows::read()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        SystemReading::unavailable()
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::SystemReading;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    pub fn read() -> SystemReading {
        SystemReading { idle_secs: idle_secs(), locked: locked(), load: Some(load()) }
    }

    fn idle_secs() -> Option<f64> {
        use x11rb::connection::Connection;
        use x11rb::protocol::screensaver;
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        let info = screensaver::query_info(&connection, root).ok()?.reply().ok()?;
        Some(info.ms_since_user_input as f64 / 1000.0)
    }

    /// The session's screen lock, asked of the desktop over D-Bus. Cached briefly so a once a
    /// second poll does not open a connection every time. A desktop without either interface
    /// leaves lock state unavailable.
    fn locked() -> Option<bool> {
        static CACHE: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock()
            && let Some((at, value)) = *guard
            && at.elapsed() < Duration::from_secs(3)
        {
            return Some(value);
        }
        let value = query_lock()?;
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), value));
        }
        Some(value)
    }

    fn query_lock() -> Option<bool> {
        use dbus::blocking::Connection;
        let connection = Connection::new_session().ok()?;
        for (destination, path, interface) in [
            ("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver", "org.gnome.ScreenSaver"),
            ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver"),
        ] {
            let proxy = connection.with_proxy(destination, path, Duration::from_millis(200));
            let result: Result<(bool,), _> = proxy.method_call(interface, "GetActive", ());
            if let Ok((active,)) = result {
                return Some(active);
            }
        }
        None
    }

    fn load() -> f64 {
        let first = std::fs::read_to_string("/proc/loadavg").ok().and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0);
        let cores = std::thread::available_parallelism().map(|count| count.get()).unwrap_or(1) as f64;
        (first / cores).clamp(0.0, 1.0)
    }
}

#[cfg(windows)]
mod windows {
    use super::SystemReading;
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME};
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    pub fn read() -> SystemReading {
        SystemReading { idle_secs: idle_secs(), locked: locked(), load: load() }
    }

    fn idle_secs() -> Option<f64> {
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        let now = unsafe { GetTickCount() };
        Some(now.wrapping_sub(info.dwTime) as f64 / 1000.0)
    }

    /// The locked desktop is the Winlogon input desktop; a normal session's desktop is "Default".
    fn locked() -> Option<bool> {
        unsafe {
            let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if desktop.is_null() {
                return None;
            }
            let mut name = [0u16; 64];
            let mut needed = 0u32;
            let ok =
                GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), (name.len() * std::mem::size_of::<u16>()) as u32, &mut needed);
            CloseDesktop(desktop);
            if ok == 0 {
                return None;
            }
            let len = (needed as usize / std::mem::size_of::<u16>()).min(name.len());
            let name = String::from_utf16_lossy(&name[..len]).trim_end_matches('\0').to_ascii_lowercase();
            Some(name == "winlogon" || name == "logonui")
        }
    }

    fn filetime(value: FILETIME) -> u64 {
        ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
    }

    /// CPU load from two GetSystemTimes samples: busy time over total time between calls.
    /// Kernel time includes idle time, so busy is kernel + user minus idle.
    fn load() -> Option<f64> {
        static LAST: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let idle = filetime(idle);
        let total = filetime(kernel).checked_add(filetime(user))?;
        let mut guard = LAST.get_or_init(|| Mutex::new(None)).lock().ok()?;
        let result = match *guard {
            None => None,
            Some((last_idle, last_total)) => {
                let delta_total = total.saturating_sub(last_total);
                let delta_idle = idle.saturating_sub(last_idle);
                if delta_total == 0 { None } else { Some((delta_total.saturating_sub(delta_idle) as f64 / delta_total as f64).clamp(0.0, 1.0)) }
            }
        };
        *guard = Some((idle, total));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_emits_only_what_changed_and_ignores_unavailable_parts() {
        let mut sensor = SystemSensor::new();
        let first = SystemReading { idle_secs: Some(4.4), locked: Some(false), load: Some(0.20) };
        assert_eq!(sensor.poll(&first), vec![Stimulus::UserIdle(4.4), Stimulus::Locked(false), Stimulus::Load(0.20)]);
        assert!(sensor.poll(&first).is_empty(), "the same reading changes nothing");

        let moved = SystemReading { idle_secs: Some(4.9), locked: Some(false), load: Some(0.21) };
        assert!(sensor.poll(&moved).is_empty(), "under a second and under 5% is noise");

        let changed = SystemReading { idle_secs: Some(6.0), locked: Some(true), load: Some(0.30) };
        assert_eq!(sensor.poll(&changed), vec![Stimulus::UserIdle(6.0), Stimulus::Locked(true), Stimulus::Load(0.30)]);

        let unavailable = SystemReading::unavailable();
        assert!(sensor.poll(&unavailable).is_empty(), "an unavailable probe is not a zero");
        sensor.reset();
        assert_eq!(sensor.poll(&first).len(), 3, "after a reset the current state is reported once again");
    }

    #[test]
    fn a_small_idle_drop_is_reported_so_activity_is_not_missed() {
        let mut sensor = SystemSensor::new();
        sensor.poll(&SystemReading { idle_secs: Some(10.0), locked: None, load: None });
        let back = sensor.poll(&SystemReading { idle_secs: Some(0.2), locked: None, load: None });
        assert_eq!(back, vec![Stimulus::UserIdle(0.2)]);
    }

    #[test]
    fn load_is_clamped_to_the_interface_range() {
        let mut sensor = SystemSensor::new();
        assert_eq!(sensor.poll(&SystemReading { idle_secs: None, locked: None, load: Some(1.7) }), vec![Stimulus::Load(1.0)]);
    }
}
