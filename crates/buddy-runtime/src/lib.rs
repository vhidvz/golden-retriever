//! The pinned managed local runtime (FR-AI-8, OQ-26): small pure rules for the guided setup.
//! Downloading, extracting and starting the runtime belong to the app shell; this crate owns
//! the pinned release facts, safe extraction paths, the state file and the per-user service
//! command text, so those rules are unit-tested without a network or a 1.8 GB archive.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

/// The official pinned runtime release, read 2026-12-25 from the GitHub release metadata and
/// its `sha256sum.txt`. No test downloads an archive; the checksums pin the bytes.
pub const PINNED_VERSION: &str = "0.40.26";
pub const LICENSE_NAME: &str = "MIT";
pub const LICENSE_URL: &str = "https://github.com/ollama/ollama/blob/v0.40.26/LICENSE";
pub const DEFAULT_PORT: u16 = 11435;
pub const SERVICE_NAME: &str = "golden-retriever-runtime";
/// Environment variables the pinned runtime reads for its store and loopback address.
pub const MODELS_ENV: &str = "OLLAMA_MODELS";
pub const HOST_ENV: &str = "OLLAMA_HOST";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveKind {
    TarZst,
    Zip,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedRuntime {
    pub version: String,
    pub platform: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub archive: ArchiveKind,
    /// Path of the executable inside the extracted `<version>/` folder.
    pub executable: String,
    pub license_name: String,
    pub license_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    #[error("no pinned runtime is available for this platform")]
    UnsupportedPlatform,
    #[error("the archive size does not match the pinned release")]
    SizeInvalid,
    #[error("the archive checksum does not match the pinned release")]
    ChecksumInvalid,
    #[error("the state file is unreadable or invalid")]
    StateInvalid,
    #[error("the path escapes its folder")]
    UnsafePath,
}

/// The pinned release for a platform key (`linux-x86_64`, `windows-x86_64`).
pub fn pinned_for(platform: &str) -> Option<PinnedRuntime> {
    let (url, sha256, size, archive, executable) = match platform {
        "linux-x86_64" => (
            "https://github.com/ollama/ollama/releases/download/v0.40.26/ollama-linux-amd64.tar.zst",
            "af4d3fd9162092b20626fcf1c28903d45fffe4b32a58a10343121467122a802d",
            1_757_318_934u64,
            ArchiveKind::TarZst,
            "bin/ollama",
        ),
        "windows-x86_64" => (
            "https://github.com/ollama/ollama/releases/download/v0.40.26/ollama-windows-amd64.zip",
            "29af00634c3e9122d0c48bc4973b96b5a1fd62ce359b0a25043c36c522bfc891",
            1_812_044_673u64,
            ArchiveKind::Zip,
            "ollama.exe",
        ),
        _ => return None,
    };
    Some(PinnedRuntime {
        version: PINNED_VERSION.into(),
        platform: platform.into(),
        url: url.into(),
        sha256: sha256.into(),
        size,
        archive,
        executable: executable.into(),
        license_name: LICENSE_NAME.into(),
        license_url: LICENSE_URL.into(),
    })
}

/// The current app platform key, or `None` where no pinned build exists.
pub fn current_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x86_64")
    } else {
        None
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Checks a downloaded archive against the pinned size and SHA-256.
pub fn verify_archive(bytes: &[u8], pinned: &PinnedRuntime) -> Result<(), RuntimeError> {
    if bytes.len() as u64 != pinned.size {
        return Err(RuntimeError::SizeInvalid);
    }
    let digest = hex_lower(&Sha256::digest(bytes));
    if !digest.eq_ignore_ascii_case(&pinned.sha256) {
        return Err(RuntimeError::ChecksumInvalid);
    }
    Ok(())
}

/// Whether an archive entry may be extracted under the install folder: relative, no parent
/// traversal, no root prefix and no empty path.
pub fn entry_is_safe(entry: &Path) -> bool {
    if entry.as_os_str().is_empty() {
        return false;
    }
    entry.components().all(|component| matches!(component, Component::Normal(_)))
}

/// Resolves an archive entry under `root`, refusing any path that could escape it.
pub fn safe_join(root: &Path, entry: &Path) -> Result<PathBuf, RuntimeError> {
    if !entry_is_safe(entry) {
        return Err(RuntimeError::UnsafePath);
    }
    Ok(root.join(entry))
}

/// What `current.json` stores once a pinned runtime is extracted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeState {
    pub version: String,
    pub port: u16,
    pub executable: String,
    pub sha256: String,
}

impl RuntimeState {
    pub fn from_pinned(pinned: &PinnedRuntime, port: u16) -> RuntimeState {
        RuntimeState { version: pinned.version.clone(), port, executable: pinned.executable.clone(), sha256: pinned.sha256.clone() }
    }

    pub fn load(path: &Path) -> Result<Option<RuntimeState>, RuntimeError> {
        if !path.exists() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path).map_err(|_| RuntimeError::StateInvalid)?;
        serde_json::from_str(&text).map(Some).map_err(|_| RuntimeError::StateInvalid)
    }

    pub fn save(&self, path: &Path) -> Result<(), RuntimeError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| RuntimeError::StateInvalid)?;
        }
        let text = serde_json::to_vec_pretty(self).map_err(|_| RuntimeError::StateInvalid)?;
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, text).map_err(|_| RuntimeError::StateInvalid)?;
        std::fs::rename(&temp, path).map_err(|_| RuntimeError::StateInvalid)
    }
}

/// The Linux user unit: no root, loopback only, its own model store, one bounded restart policy.
/// `install_dir` is the extracted `<data>/runtime/<version>` folder and `models_dir` the shared
/// `<data>/models` store.
pub fn linux_user_unit(install_dir: &Path, models_dir: &Path, port: u16) -> String {
    let executable = install_dir.join("bin").join("ollama");
    format!(
        "[Unit]\nDescription=Golden Retriever local model runtime\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={}\nRestart=on-failure\nRestartSec=3\nEnvironment=\"OLLAMA_MODELS={}\"\nEnvironment=\"OLLAMA_HOST=127.0.0.1:{port}\"\n\n[Install]\nWantedBy=default.target\n",
        executable.display(),
        models_dir.display(),
    )
}

/// The Windows per-user Scheduled Task arguments: at logon, limited rights, no console window
/// wrapper left behind. The shell creates it with `schtasks`; the app also starts the same
/// executable directly when the task is unavailable.
pub fn windows_task_args(install_dir: &Path, models_dir: &Path, port: u16) -> Vec<String> {
    let executable = install_dir.join("ollama.exe");
    let command =
        format!("cmd.exe /C set OLLAMA_MODELS={}&& set OLLAMA_HOST=127.0.0.1:{port}&& \"{}\" serve", models_dir.display(), executable.display());
    vec![
        "/Create".into(),
        "/TN".into(),
        SERVICE_NAME.into(),
        "/TR".into(),
        command,
        "/SC".into(),
        "ONLOGON".into(),
        "/RL".into(),
        "LIMITED".into(),
        "/F".into(),
    ]
}

/// Picks the preferred port when it is free, otherwise the next free loopback port in a small
/// range. Binding is the test: the check uses only 127.0.0.1.
pub fn pick_port(preferred: u16) -> u16 {
    for offset in 0..100u16 {
        let Some(port) = preferred.checked_add(offset) else { break };
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    preferred
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_supported_platforms_are_pinned_with_full_checksums() {
        for platform in ["linux-x86_64", "windows-x86_64"] {
            let pinned = pinned_for(platform).expect("a pinned build");
            assert_eq!(pinned.version, PINNED_VERSION);
            assert_eq!(pinned.sha256.len(), 64);
            assert!(pinned.sha256.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(pinned.size > 1_000_000_000);
            assert_eq!(pinned.license_name, "MIT");
            assert!(pinned.url.starts_with("https://github.com/"));
        }
        assert!(pinned_for("linux-aarch64").is_none());
        assert!(pinned_for("macos-arm64").is_none());
    }

    #[test]
    fn an_archive_is_checked_by_size_then_checksum() {
        let pinned = PinnedRuntime {
            version: "1".into(),
            platform: "linux-x86_64".into(),
            url: "https://example.invalid/a".into(),
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
            size: 5,
            archive: ArchiveKind::TarZst,
            executable: "bin/ollama".into(),
            license_name: "MIT".into(),
            license_url: "https://example.invalid/license".into(),
        };
        assert!(verify_archive(b"hello", &pinned).is_ok());
        assert_eq!(verify_archive(b"hell", &pinned).unwrap_err(), RuntimeError::SizeInvalid);
        assert_eq!(verify_archive(b"world", &pinned).unwrap_err(), RuntimeError::ChecksumInvalid);
    }

    #[test]
    fn extraction_paths_never_escape_the_install_folder() {
        assert!(entry_is_safe(Path::new("bin/ollama")));
        assert!(entry_is_safe(Path::new("lib/ollama/libfoo.so")));
        assert!(!entry_is_safe(Path::new("../escape")));
        assert!(!entry_is_safe(Path::new("bin/../../escape")));
        assert!(!entry_is_safe(Path::new("/absolute/path")));
        assert!(!entry_is_safe(Path::new("")));
        assert_eq!(safe_join(Path::new("/tmp/runtime"), Path::new("../x")).unwrap_err(), RuntimeError::UnsafePath);
        assert_eq!(safe_join(Path::new("/tmp/runtime"), Path::new("bin/ollama")).unwrap(), Path::new("/tmp/runtime/bin/ollama"));
    }

    #[test]
    fn state_round_trips_and_a_broken_file_is_an_error() {
        let dir = std::env::temp_dir().join(format!("gr-runtime-{}", uuid_like()));
        let path = dir.join("current.json");
        assert_eq!(RuntimeState::load(&path).unwrap(), None);
        let pinned = pinned_for("linux-x86_64").unwrap();
        let state = RuntimeState::from_pinned(&pinned, DEFAULT_PORT);
        state.save(&path).unwrap();
        assert_eq!(RuntimeState::load(&path).unwrap(), Some(state));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(RuntimeState::load(&path).unwrap_err(), RuntimeError::StateInvalid);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_unit_is_user_level_loopback_and_uses_the_managed_store() {
        let unit =
            linux_user_unit(Path::new("/home/owner/.local/share/gr/runtime/0.40.26"), Path::new("/home/owner/.local/share/gr/models"), DEFAULT_PORT);
        assert!(unit.contains("ExecStart=/home/owner/.local/share/gr/runtime/0.40.26/bin/ollama"));
        assert!(unit.contains("OLLAMA_MODELS=/home/owner/.local/share/gr/models"));
        assert!(unit.contains("OLLAMA_HOST=127.0.0.1:11435"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("sudo"));
    }

    #[test]
    fn the_windows_task_is_per_user_and_loopback() {
        let args = windows_task_args(
            Path::new(r"C:\Users\a\AppData\Roaming\gr\runtime\0.40.26"),
            Path::new(r"C:\Users\a\AppData\Roaming\gr\models"),
            DEFAULT_PORT,
        );
        assert_eq!(args[0], "/Create");
        assert_eq!(args[1], "/TN");
        assert_eq!(args[2], SERVICE_NAME);
        let command = args.iter().find(|arg| arg.contains("OLLAMA_HOST")).expect("the runtime command");
        assert!(command.contains("OLLAMA_HOST=127.0.0.1:11435"));
        assert!(command.contains("OLLAMA_MODELS="));
        assert!(args.contains(&"/RL".to_string()) && args.contains(&"LIMITED".to_string()));
        assert!(args.contains(&"/SC".to_string()) && args.contains(&"ONLOGON".to_string()));
    }

    #[test]
    fn a_free_preferred_port_is_returned_and_a_taken_one_moves_on() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let taken = listener.local_addr().unwrap().port();
        let picked = pick_port(taken);
        assert_ne!(picked, taken);
        assert!(picked > taken);
    }

    fn uuid_like() -> u128 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    }
}
