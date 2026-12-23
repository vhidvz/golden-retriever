//! The ports the app needs from the shell.
//!
//! The flow itself lives in [`crate::purchase`] without a Tauri handle or a window, so a test
//! can drive it end to end (D-020). Opening the payment page and reading the time are the two
//! things it must ask the shell for; a test records what would have been opened, and moves the
//! clock by hand.

use std::time::{Instant, SystemTime, UNIX_EPOCH};
use url::Url;

/// The app's two clocks: the wall clock for the timestamps the server understands, and a
/// monotonic clock for the app's own elapsed time. Injected so a scenario never depends on
/// real elapsed time.
pub trait Clock: Send + Sync {
    /// Unix seconds.
    fn now_unix(&self) -> i64;
    /// Seconds since a fixed point that never jumps (the app's start).
    fn mono(&self) -> f64;
}

/// The production clock: the system's wall clock, and an `Instant` taken when the state was
/// built.
pub struct SystemClock {
    started: Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock { started: Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        // `life::now()` returned this as `f64` before the clock port; seconds are seconds.
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
    }

    fn mono(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

/// A clock a test moves by hand: time never passes unless the test says so.
#[cfg(any(test, feature = "scenarios"))]
pub struct FakeClock {
    unix: std::sync::atomic::AtomicI64,
    /// `f64` seconds, stored as bits so the clock stays atomically readable.
    mono: std::sync::atomic::AtomicU64,
}

#[cfg(any(test, feature = "scenarios"))]
impl FakeClock {
    pub fn new(unix: i64, mono: f64) -> FakeClock {
        FakeClock { unix: std::sync::atomic::AtomicI64::new(unix), mono: std::sync::atomic::AtomicU64::new(mono.to_bits()) }
    }

    /// Moves both clocks forward by `seconds`.
    pub fn advance(&self, seconds: f64) {
        use std::sync::atomic::Ordering;
        self.unix.fetch_add(seconds as i64, Ordering::SeqCst);
        // A plain exchange loop: `fetch_update` is deprecated on newer toolchains and its new name
        // is not available on the workspace's minimum one.
        let mut bits = self.mono.load(Ordering::SeqCst);
        while let Err(seen) = self.mono.compare_exchange(bits, (f64::from_bits(bits) + seconds).to_bits(), Ordering::SeqCst, Ordering::SeqCst) {
            bits = seen;
        }
    }
}

#[cfg(any(test, feature = "scenarios"))]
impl Clock for FakeClock {
    fn now_unix(&self) -> i64 {
        self.unix.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn mono(&self) -> f64 {
        f64::from_bits(self.mono.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// Opens a web page in the person's browser, or a file with its usual application.
pub trait Opener: Send + Sync {
    fn open_url(&self, url: &Url) -> Result<(), String>;
    fn open_path(&self, path: &std::path::Path) -> Result<(), String>;
}

/// The shell's opener, around the app handle and the opener plugin.
pub struct AppOpener {
    app: tauri::AppHandle,
}

impl AppOpener {
    pub fn new(app: tauri::AppHandle) -> AppOpener {
        AppOpener { app }
    }
}

impl Opener for AppOpener {
    fn open_url(&self, url: &Url) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.app.opener().open_url(url.as_str(), None::<&str>).map_err(|e| e.to_string())
    }

    fn open_path(&self, path: &std::path::Path) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.app.opener().open_path(path.to_string_lossy().into_owned(), None::<&str>).map_err(|e| e.to_string())
    }
}

/// A test opener that records every page the flow would open, in order.
#[cfg(any(test, feature = "scenarios"))]
pub struct TestOpener {
    opened: std::sync::Mutex<Vec<Url>>,
    paths: std::sync::Mutex<Vec<std::path::PathBuf>>,
}

#[cfg(any(test, feature = "scenarios"))]
impl Default for TestOpener {
    fn default() -> TestOpener {
        TestOpener::new()
    }
}

#[cfg(any(test, feature = "scenarios"))]
impl TestOpener {
    pub fn new() -> TestOpener {
        TestOpener { opened: std::sync::Mutex::new(Vec::new()), paths: std::sync::Mutex::new(Vec::new()) }
    }

    pub fn opened(&self) -> Vec<Url> {
        self.opened.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn paths(&self) -> Vec<std::path::PathBuf> {
        self.paths.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

#[cfg(any(test, feature = "scenarios"))]
impl Opener for TestOpener {
    fn open_url(&self, url: &Url) -> Result<(), String> {
        self.opened.lock().unwrap_or_else(|p| p.into_inner()).push(url.clone());
        Ok(())
    }

    fn open_path(&self, path: &std::path::Path) -> Result<(), String> {
        self.paths.lock().unwrap_or_else(|p| p.into_inner()).push(path.to_path_buf());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_clock_moves_only_when_a_test_moves_it() {
        let clock = FakeClock::new(1_700_000_000, 5.0);
        assert_eq!(clock.now_unix(), 1_700_000_000);
        assert_eq!(clock.mono(), 5.0);
        clock.advance(30.0);
        assert_eq!(clock.now_unix(), 1_700_000_030);
        assert_eq!(clock.mono(), 35.0);
        // A fractional step moves the monotonic clock; Unix seconds stay whole.
        clock.advance(0.5);
        assert_eq!(clock.now_unix(), 1_700_000_030);
        assert_eq!(clock.mono(), 35.5);
    }

    #[test]
    fn the_system_clock_reads_the_wall_clock_and_a_monotonic_span() {
        let clock = SystemClock::new();
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        assert!((clock.now_unix() - wall).abs() <= 2, "the Unix clock is the system's");
        let first = clock.mono();
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert!(clock.mono() > first, "monotonic time moves forward");
    }
}
