//! Where the app keeps things. The operating system decides the folders (on Windows
//! `%APPDATA%\<identifier>`, on Linux `~/.local/share/<identifier>`); environment overrides
//! exist for tests and second instances.

use anyhow::{Context, Result};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, Manager};

#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    /// An explicit settings file, set only by tests. When present it wins over the
    /// environment and the config folder, so a test can never be pointed at a real file.
    settings: Option<PathBuf>,
}

impl Paths {
    pub fn resolve(app: &AppHandle) -> Result<Paths> {
        let data_dir = match std::env::var_os("BUDDY_DATA_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => app.path().app_data_dir().context("no data folder for this user")?,
        };
        let config_dir = match std::env::var_os("BUDDY_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir),
            None => app.path().app_config_dir().context("no settings folder for this user")?,
        };
        std::fs::create_dir_all(&data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
        std::fs::create_dir_all(&config_dir).with_context(|| format!("creating {}", config_dir.display()))?;
        Ok(Paths { data_dir, config_dir, settings: None })
    }

    /// A `Paths` whose settings file is fixed. Tests and scenarios use it so no test can read
    /// `BUDDY_GATEWAYS_FILE` or another person's real gateways file.
    #[cfg(any(test, feature = "scenarios"))]
    pub(crate) fn with_settings_file(data_dir: PathBuf, config_dir: PathBuf, settings: PathBuf) -> Paths {
        Paths { data_dir, config_dir, settings: Some(settings) }
    }

    pub fn database(&self) -> PathBuf {
        self.data_dir.join("buddy.db")
    }

    pub fn purchases(&self) -> PathBuf {
        self.data_dir.join("purchases.json")
    }

    /// The usage store (D-017): its own SQLite file, apart from his life's database, with its
    /// sidecars and any kept-aside copy in the same folder.
    pub fn usage_database(&self) -> PathBuf {
        self.data_dir.join("usage").join("usage.db")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// The other applications' server definitions (D-028). The person writes it; the app only
    /// reads and validates it.
    pub fn mcp_file(&self) -> PathBuf {
        self.config_dir.join("mcp.json")
    }

    /// The update feed settings (FR-UPD-1): manifest and signature URLs plus the minisign key.
    pub fn update_file(&self) -> PathBuf {
        self.config_dir.join("updates.json")
    }

    /// Where a verified installer download is kept until the person opens it.
    pub fn update_download_dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    /// The marketplace's encrypted cache: only encrypted artifact bytes, wrapped keys and public
    /// version metadata live here; decrypted skill text is never written under this folder.
    pub fn marketplace_dir(&self) -> PathBuf {
        self.data_dir.join("marketplace")
    }

    pub fn marketplace_cache_dir(&self) -> PathBuf {
        self.marketplace_dir().join("cache")
    }

    /// The managed local runtime's own folder, its model store and its small state files.
    pub fn runtime_dir(&self) -> PathBuf {
        self.data_dir.join("runtime")
    }

    pub fn runtime_models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }

    pub fn runtime_state_file(&self) -> PathBuf {
        self.runtime_dir().join("current.json")
    }

    pub fn runtime_accepted_file(&self) -> PathBuf {
        self.runtime_dir().join("accepted.json")
    }

    /// The connection settings file: an explicit test path, otherwise `BUDDY_GATEWAYS_FILE`,
    /// otherwise `<config>/gateways.json`.
    pub fn settings_file(&self) -> PathBuf {
        self.settings_file_from(std::env::var_os("BUDDY_GATEWAYS_FILE").map(PathBuf::from))
    }

    /// The lookup with the environment override supplied, so a test can prove the explicit
    /// path wins without mutating a process-wide variable.
    fn settings_file_from(&self, environment: Option<PathBuf>) -> PathBuf {
        self.settings.clone().or(environment).unwrap_or_else(|| self.config_dir.join("gateways.json"))
    }
}

/// Writes a file so that a crash or power loss leaves either the old or the new content,
/// never half of one: write beside it, flush to disk, then rename over it (the rename
/// replaces an existing file on Windows too).
pub fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    replace_with_retry(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Creates a directory only the current user can open: mode 0700 on Unix, the account's
/// default profile ACL on Windows.
pub fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).with_context(|| format!("restricting {}", path.display()))?;
    }
    Ok(())
}

/// Writes a private file atomically: mode 0600 on Unix from the first open, flushed and
/// renamed so a crash leaves either the old or the new bytes and a failed write leaves no
/// temporary file behind.
pub fn write_private_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let write = || -> Result<()> {
        #[cfg(unix)]
        let options = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true).mode(0o600);
            options
        };
        #[cfg(not(unix))]
        let options = {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            options
        };
        let mut file = options.open(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        replace_with_retry(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    };
    let outcome = write();
    if outcome.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    outcome
}

const LOCK_RETRY_MS: u64 = 50;

fn transient_io(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied || matches!(error.raw_os_error(), Some(32) | Some(33))
}

pub(crate) fn replace_with_retry(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if transient_io(&e) => {
            std::thread::sleep(Duration::from_millis(LOCK_RETRY_MS));
            std::fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_settings_file_wins_over_the_environment_override() {
        let dir = std::env::temp_dir().join(format!("gr-paths-{}", uuid::Uuid::new_v4()));
        let explicit = dir.join("test-gateways.json");
        let paths = Paths::with_settings_file(dir.join("data"), dir.join("config"), explicit.clone());
        // Whatever BUDDY_GATEWAYS_FILE would say, a test's paths answer with the explicit file.
        assert_eq!(paths.settings_file_from(Some(dir.join("real-gateways.json"))), explicit);
        assert_eq!(paths.settings_file(), explicit, "the environment is never consulted when an explicit file is set");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_transient_sharing_error_is_recognised() {
        assert!(transient_io(&io::Error::from_raw_os_error(32)), "a Windows sharing violation");
        assert!(transient_io(&io::Error::from_raw_os_error(33)), "a Windows lock violation");
        assert!(!transient_io(&io::Error::from(io::ErrorKind::NotFound)), "a missing file is not a lock");
    }
}
