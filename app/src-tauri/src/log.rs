//! A small, bounded log file. A Windows release build has no console, so without a file
//! nobody could ever see why something failed. Diagnostic details from the gateways go
//! here, never to the interface; credentials never reach either.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const MAX_BYTES: u64 = 1_000_000;

struct Sink {
    path: PathBuf,
    file: Option<File>,
}

static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();

pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("golden-retriever.log");
    let file = OpenOptions::new().create(true).append(true).open(&path).ok();
    let _ = SINK.set(Mutex::new(Sink { path, file }));
}

/// The file the log writes to, when it was initialized. A test uses it to search the log for
/// a secret; it never changes the sink.
#[cfg(any(test, feature = "scenarios"))]
pub fn current_path() -> Option<PathBuf> {
    SINK.get().and_then(|sink| sink.lock().ok().map(|sink| sink.path.clone()))
}

pub fn write(level: &str, message: &str) {
    let line = format!("{} {level} {message}\n", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"));
    if cfg!(debug_assertions) {
        eprint!("{line}");
    }
    let Some(sink) = SINK.get() else { return };
    let Ok(mut sink) = sink.lock() else { return };
    // Keep one previous file; a log must never fill the disk.
    if sink.file.as_ref().and_then(|f| f.metadata().ok()).is_some_and(|m| m.len() > MAX_BYTES) {
        let old = sink.path.with_extension("log.1");
        sink.file = None;
        let _ = std::fs::rename(&sink.path, old);
        sink.file = OpenOptions::new().create(true).append(true).open(&sink.path).ok();
    }
    if let Some(file) = sink.file.as_mut() {
        let _ = file.write_all(line.as_bytes());
    }
}

macro_rules! info {
    ($($arg:tt)*) => { $crate::log::write("INFO", &format!($($arg)*)) };
}
macro_rules! warning {
    ($($arg:tt)*) => { $crate::log::write("WARN", &format!($($arg)*)) };
}
pub(crate) use {info, warning};
