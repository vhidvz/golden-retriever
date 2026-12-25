//! Managed local runtime (FR-AI-8, OQ-26): pinned guided download, own model store, per-user
//! loopback service and the hardware-aware model catalogue. Nothing here runs at startup; every
//! download, install, start, stop or deletion needs the person's explicit action.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::models;
use crate::paths::replace_with_retry;
use buddy_ai::LocalError;
use buddy_runtime::{
    ArchiveKind, DEFAULT_PORT, HOST_ENV, MODELS_ENV, PinnedRuntime, RuntimeState, SERVICE_NAME, current_platform, entry_is_safe, linux_user_unit,
    pick_port, pinned_for, safe_join,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tauri::State;

#[derive(Default)]
struct RuntimeInner {
    busy: bool,
    error: Option<String>,
    child: Option<std::process::Child>,
}

/// The managed runtime's mutable process/error state. The installed files and licence acceptance
/// live in small files under the data folder, so they survive restarts.
pub struct RuntimeHost {
    inner: Mutex<RuntimeInner>,
}

impl Default for RuntimeHost {
    fn default() -> Self {
        RuntimeHost { inner: Mutex::new(RuntimeInner::default()) }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ModelOfferView {
    pub name: String,
    pub min_ram_gb: u64,
    pub size_gb: u64,
    pub license: String,
    pub fits: bool,
    pub accepted: bool,
    pub installed: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RuntimeView {
    pub platform: String,
    pub supported: bool,
    pub pinned_version: Option<String>,
    pub download_size: Option<u64>,
    pub license_name: Option<String>,
    pub license_accepted: bool,
    pub installed_version: Option<String>,
    pub installed: bool,
    pub port: Option<u16>,
    /// unsupported, working, failed, license_required, not_set_up, running or stopped.
    pub state: String,
    pub error: Option<String>,
    pub ram_gb: u64,
    pub offers: Vec<ModelOfferView>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Accepted {
    runtime_version: Option<String>,
    #[serde(default)]
    models: BTreeSet<String>,
}

struct Offer {
    name: &'static str,
    min_ram_gb: u64,
    size_gb: u64,
    license: &'static str,
}

const CATALOGUE: &[Offer] = &[
    Offer { name: "gemma4:e4b", min_ram_gb: 8, size_gb: 4, license: "Model provider licence" },
    Offer { name: "qwen3-vl:8b", min_ram_gb: 12, size_gb: 6, license: "Model provider licence" },
];

fn load_accepted(path: &Path) -> Accepted {
    std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn save_accepted(path: &Path, accepted: &Accepted) -> Result<(), &'static str> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "internal")?;
    }
    let text = serde_json::to_vec_pretty(accepted).map_err(|_| "internal")?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text).map_err(|_| "internal")?;
    replace_with_retry(&temp, path).map_err(|_| "internal")
}

fn build_offers(installed: &[String], accepted: &Accepted, ram_gb: u64) -> Vec<ModelOfferView> {
    CATALOGUE
        .iter()
        .map(|offer| ModelOfferView {
            name: offer.name.into(),
            min_ram_gb: offer.min_ram_gb,
            size_gb: offer.size_gb,
            license: offer.license.into(),
            fits: ram_gb == 0 || ram_gb >= offer.min_ram_gb,
            accepted: accepted.models.contains(offer.name),
            installed: installed.iter().any(|name| name == offer.name),
        })
        .collect()
}

fn installed_executable(state: &AppState, runtime: &RuntimeState) -> PathBuf {
    state.paths.runtime_dir().join(&runtime.version).join(&runtime.executable)
}

fn read_ram_gb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    let kb: u64 = rest.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0);
                    return kb / 1_048_576;
                }
            }
        }
        0
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..unsafe { std::mem::zeroed() } };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 { status.ullTotalPhys / 1_073_741_824 } else { 0 }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        0
    }
}

async fn runtime_view(state: &AppState) -> RuntimeView {
    let platform = current_platform().unwrap_or("unsupported").to_string();
    let pinned = current_platform().and_then(pinned_for);
    let accepted = load_accepted(&state.paths.runtime_accepted_file());
    let saved = RuntimeState::load(&state.paths.runtime_state_file()).ok().flatten();
    let installed = match (&pinned, &saved) {
        (Some(pinned), Some(saved)) => saved.version == pinned.version && installed_executable(state, saved).is_file(),
        _ => false,
    };
    let (busy, error) = {
        let inner = state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner);
        (inner.busy, inner.error.clone())
    };
    let running = if installed {
        let local = state.ai.local();
        local.version().await.is_ok()
    } else {
        false
    };
    let installed_names: Vec<String> = models::cached_local_models(state).into_iter().map(|model| model.name).collect();
    let ram_gb = read_ram_gb();
    let state_name = if pinned.is_none() {
        "unsupported"
    } else if busy {
        "working"
    } else if error.is_some() {
        "failed"
    } else if accepted.runtime_version.as_deref() != pinned.as_ref().map(|p| p.version.as_str()) {
        "license_required"
    } else if !installed {
        "not_set_up"
    } else if running {
        "running"
    } else {
        "stopped"
    };
    RuntimeView {
        platform,
        supported: pinned.is_some(),
        pinned_version: pinned.as_ref().map(|p| p.version.clone()),
        download_size: pinned.as_ref().map(|p| p.size),
        license_name: pinned.as_ref().map(|p| p.license_name.clone()),
        license_accepted: accepted.runtime_version.as_deref() == pinned.as_ref().map(|p| p.version.as_str()),
        installed_version: saved.as_ref().map(|s| s.version.clone()),
        installed,
        port: saved.as_ref().map(|s| s.port),
        state: state_name.into(),
        error,
        ram_gb,
        offers: build_offers(&installed_names, &accepted, ram_gb),
    }
}

#[tauri::command]
pub async fn runtime_state(state: State<'_, Arc<AppState>>) -> Result<RuntimeView, CmdError> {
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_accept_license(state: State<'_, Arc<AppState>>, accepted: bool) -> Result<RuntimeView, CmdError> {
    let Some(pinned) = current_platform().and_then(pinned_for) else { return Ok(runtime_view(&state).await) };
    let path = state.paths.runtime_accepted_file();
    let mut licences = load_accepted(&path);
    licences.runtime_version = if accepted { Some(pinned.version) } else { None };
    save_accepted(&path, &licences).map_err(CmdError::new)?;
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_accept_model(state: State<'_, Arc<AppState>>, name: String, accepted: bool) -> Result<RuntimeView, CmdError> {
    if !CATALOGUE.iter().any(|offer| offer.name == name) {
        return Err(CmdError::new("unknown_model"));
    }
    let path = state.paths.runtime_accepted_file();
    let mut licences = load_accepted(&path);
    if accepted {
        licences.models.insert(name);
    } else {
        licences.models.remove(&name);
    }
    save_accepted(&path, &licences).map_err(CmdError::new)?;
    Ok(runtime_view(&state).await)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn archive_file_name(pinned: &PinnedRuntime) -> String {
    match pinned.archive {
        ArchiveKind::TarZst => "runtime.tar.zst".into(),
        ArchiveKind::Zip => "runtime.zip".into(),
    }
}

async fn download_archive(pinned: &PinnedRuntime, dir: &Path) -> Result<PathBuf, &'static str> {
    std::fs::create_dir_all(dir).map_err(|_| "download_failed")?;
    let temp = dir.join(format!(".{}.part-{}", archive_file_name(pinned), uuid::Uuid::new_v4()));
    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build().map_err(|_| "network")?;
    let result = async {
        let response = client.get(&pinned.url).send().await.map_err(|_| "network")?;
        if !response.status().is_success() {
            return Err("network");
        }
        let mut file = std::fs::File::create(&temp).map_err(|_| "download_failed")?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "network")?;
            written += chunk.len() as u64;
            if written > pinned.size {
                return Err("size_invalid");
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(|_| "download_failed")?;
        }
        file.sync_all().map_err(|_| "download_failed")?;
        if written != pinned.size {
            return Err("size_invalid");
        }
        let digest = sha256_hex(&hasher.finalize()[..]);
        if !digest.eq_ignore_ascii_case(&pinned.sha256) {
            return Err("checksum_invalid");
        }
        Ok(temp.clone())
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn extract_archive(pinned: &PinnedRuntime, archive: &Path, target: &Path) -> Result<(), &'static str> {
    std::fs::create_dir_all(target).map_err(|_| "extract_failed")?;
    match pinned.archive {
        ArchiveKind::TarZst => {
            let file = std::fs::File::open(archive).map_err(|_| "extract_failed")?;
            let decoder = zstd::stream::read::Decoder::new(file).map_err(|_| "extract_failed")?;
            let mut archive = tar::Archive::new(decoder);
            let entries = archive.entries().map_err(|_| "extract_failed")?;
            for entry in entries {
                let mut entry = entry.map_err(|_| "extract_failed")?;
                let path = entry.path().map_err(|_| "extract_failed")?.into_owned();
                if !entry_is_safe(&path) {
                    return Err("unsafe_archive");
                }
                let kind = entry.header().entry_type();
                if kind.is_symlink() || kind.is_hard_link() {
                    let link = entry.link_name().map_err(|_| "extract_failed")?.ok_or("unsafe_archive")?;
                    if !entry_is_safe(&link) {
                        return Err("unsafe_archive");
                    }
                }
                let out = safe_join(target, &path).map_err(|_| "unsafe_archive")?;
                if let Some(parent) = out.parent() {
                    std::fs::create_dir_all(parent).map_err(|_| "extract_failed")?;
                }
                entry.unpack(&out).map_err(|_| "extract_failed")?;
            }
            Ok(())
        }
        ArchiveKind::Zip => {
            let file = std::fs::File::open(archive).map_err(|_| "extract_failed")?;
            let mut archive = zip::ZipArchive::new(file).map_err(|_| "extract_failed")?;
            for index in 0..archive.len() {
                let mut entry = archive.by_index(index).map_err(|_| "extract_failed")?;
                let path = entry.enclosed_name().ok_or("unsafe_archive")?.to_owned();
                if !entry_is_safe(&path) {
                    return Err("unsafe_archive");
                }
                let out = safe_join(target, &path).map_err(|_| "unsafe_archive")?;
                if entry.is_dir() {
                    std::fs::create_dir_all(&out).map_err(|_| "extract_failed")?;
                } else {
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent).map_err(|_| "extract_failed")?;
                    }
                    let mut output = std::fs::File::create(&out).map_err(|_| "extract_failed")?;
                    std::io::copy(&mut entry, &mut output).map_err(|_| "extract_failed")?;
                }
            }
            Ok(())
        }
    }
}

fn stop_service(state: &AppState) {
    if let Some(mut child) = state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner).child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "stop", &format!("{SERVICE_NAME}.service")])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("schtasks")
            .args(["/End", "/TN", SERVICE_NAME])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn start_service(state: &AppState, install_dir: &Path, port: u16) -> Result<(), &'static str> {
    let models_dir = state.paths.runtime_models_dir();
    std::fs::create_dir_all(&models_dir).map_err(|_| "service_failed")?;
    #[cfg(target_os = "linux")]
    {
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        let unit_dir = config_home.ok_or("service_failed")?.join("systemd").join("user");
        std::fs::create_dir_all(&unit_dir).map_err(|_| "service_failed")?;
        let unit_path = unit_dir.join(format!("{SERVICE_NAME}.service"));
        std::fs::write(&unit_path, linux_user_unit(install_dir, &models_dir, port)).map_err(|_| "service_failed")?;
        let reload = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let enable = std::process::Command::new("systemctl")
            .args(["--user", "enable", "--now", &format!("{SERVICE_NAME}.service")])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if reload.is_ok_and(|s| s.success()) && enable.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    #[cfg(windows)]
    {
        let args = buddy_runtime::windows_task_args(install_dir, &models_dir, port);
        let created = std::process::Command::new("schtasks")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let started = std::process::Command::new("schtasks")
            .args(["/Run", "/TN", SERVICE_NAME])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if created.is_ok_and(|s| s.success()) && started.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    // Fallback: run the same loopback-only process as a child of this app.
    let executable = match current_platform().and_then(pinned_for).map(|p| p.executable) {
        Some(executable) => install_dir.join(executable),
        None => return Err("service_failed"),
    };
    let child = std::process::Command::new(executable)
        .arg("serve")
        .env(MODELS_ENV, &models_dir)
        .env(HOST_ENV, format!("127.0.0.1:{port}"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| "service_failed")?;
    state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner).child = Some(child);
    Ok(())
}

async fn install_runtime(state: &AppState, pinned: &PinnedRuntime) -> Result<u16, &'static str> {
    let runtime_dir = state.paths.runtime_dir();
    let downloads = runtime_dir.join("downloads");
    let archive = download_archive(pinned, &downloads).await?;
    let extract_dir = runtime_dir.join(format!(".extract-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<PathBuf, &'static str> {
        extract_archive(pinned, &archive, &extract_dir)?;
        if !extract_dir.join(&pinned.executable).is_file() {
            return Err("extract_failed");
        }
        let target = runtime_dir.join(&pinned.version);
        stop_service(state);
        if target.exists() {
            std::fs::remove_dir_all(&target).map_err(|_| "extract_failed")?;
        }
        std::fs::rename(&extract_dir, &target).map_err(|_| "extract_failed")?;
        Ok(target)
    })();
    let _ = std::fs::remove_file(&archive);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&extract_dir);
    }
    let target = result?;
    let previous = RuntimeState::load(&state.paths.runtime_state_file()).ok().flatten();
    let port = previous.as_ref().filter(|s| s.version == pinned.version).map(|s| s.port).unwrap_or_else(|| pick_port(DEFAULT_PORT));
    let saved = RuntimeState::from_pinned(pinned, port);
    saved.save(&state.paths.runtime_state_file()).map_err(|_| "internal")?;
    start_service(state, &target, port)?;
    state.ai.set_local_url(&format!("http://127.0.0.1:{port}")).map_err(|_| "internal")?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    models::refresh_local(state).await;
    info!("managed local runtime {} installed on 127.0.0.1:{port}", pinned.version);
    Ok(port)
}

async fn set_busy(state: &AppState, busy: bool) {
    state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner).busy = busy;
}

#[tauri::command]
pub async fn runtime_setup(state: State<'_, Arc<AppState>>) -> Result<RuntimeView, CmdError> {
    let Some(pinned) = current_platform().and_then(pinned_for) else { return Err(CmdError::new("unsupported_platform")) };
    let accepted = load_accepted(&state.paths.runtime_accepted_file());
    if accepted.runtime_version.as_deref() != Some(pinned.version.as_str()) {
        return Err(CmdError::new("license_required"));
    }
    if state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner).busy {
        return Err(CmdError::new("runtime_busy"));
    }
    set_busy(&state, true).await;
    state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner).error = None;
    let result = install_runtime(&state, &pinned).await;
    {
        let mut inner = state.runtime.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.busy = false;
        if let Err(code) = result {
            warning!("managed runtime setup failed ({code})");
            inner.error = Some(code.into());
        }
    }
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_start(state: State<'_, Arc<AppState>>) -> Result<RuntimeView, CmdError> {
    let Some(pinned) = current_platform().and_then(pinned_for) else { return Err(CmdError::new("unsupported_platform")) };
    let saved = RuntimeState::load(&state.paths.runtime_state_file()).ok().flatten().ok_or_else(|| CmdError::new("runtime_not_installed"))?;
    let install_dir = state.paths.runtime_dir().join(&saved.version);
    start_service(&state, &install_dir, saved.port).map_err(CmdError::new)?;
    state.ai.set_local_url(&format!("http://127.0.0.1:{}", saved.port)).map_err(|_| CmdError::new("internal"))?;
    let _ = pinned;
    tokio::time::sleep(Duration::from_millis(300)).await;
    models::refresh_local(&state).await;
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_stop(state: State<'_, Arc<AppState>>) -> Result<RuntimeView, CmdError> {
    stop_service(&state);
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_remove(state: State<'_, Arc<AppState>>) -> Result<RuntimeView, CmdError> {
    stop_service(&state);
    let runtime_dir = state.paths.runtime_dir();
    let _ = std::fs::remove_dir_all(&runtime_dir);
    let fallback = std::env::var("BUDDY_LOCAL_RUNTIME_URL").unwrap_or_else(|_| buddy_ai::local::DEFAULT_URL.to_owned());
    let _ = state.ai.set_local_url(&fallback);
    models::refresh_local(&state).await;
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_pull_model(state: State<'_, Arc<AppState>>, name: String) -> Result<RuntimeView, CmdError> {
    if !CATALOGUE.iter().any(|offer| offer.name == name) {
        return Err(CmdError::new("unknown_model"));
    }
    let accepted = load_accepted(&state.paths.runtime_accepted_file());
    if !accepted.models.contains(&name) {
        return Err(CmdError::new("license_required"));
    }
    let local = state.ai.local();
    local.pull_model(&name).await.map_err(|error| match error {
        LocalError::NotRunning(_) => CmdError::new("local_runtime_not_running"),
        _ => CmdError::new("pull_failed"),
    })?;
    models::refresh_local(&state).await;
    Ok(runtime_view(&state).await)
}

#[tauri::command]
pub async fn runtime_prune_model(state: State<'_, Arc<AppState>>, name: String, confirm: bool) -> Result<RuntimeView, CmdError> {
    if !confirm {
        return Err(CmdError::new("confirmation_required"));
    }
    if !CATALOGUE.iter().any(|offer| offer.name == name) {
        return Err(CmdError::new("unknown_model"));
    }
    let local = state.ai.local();
    local.delete_model(&name).await.map_err(|error| match error {
        LocalError::NotRunning(_) => CmdError::new("local_runtime_not_running"),
        LocalError::ModelMissing(_) => CmdError::new("model_missing"),
        _ => CmdError::new("prune_failed"),
    })?;
    models::refresh_local(&state).await;
    Ok(runtime_view(&state).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_fits_models_to_memory_and_keeps_acceptance_separate() {
        let mut accepted = Accepted::default();
        accepted.models.insert("gemma4:e4b".into());
        let offers = build_offers(&["gemma4:e4b".into()], &accepted, 8);
        let small = offers.iter().find(|offer| offer.name == "gemma4:e4b").unwrap();
        assert!(small.fits && small.accepted && small.installed);
        let big = offers.iter().find(|offer| offer.name == "qwen3-vl:8b").unwrap();
        assert!(!big.fits && !big.accepted && !big.installed, "12 GB needs more than 8 GB");
        let unknown = build_offers(&[], &accepted, 0);
        assert!(unknown.iter().all(|offer| offer.fits), "an unreadable RAM reading offers the list instead of hiding it");
    }

    #[test]
    fn an_archive_name_depends_only_on_the_pinned_kind() {
        let linux = pinned_for("linux-x86_64").unwrap();
        let windows = pinned_for("windows-x86_64").unwrap();
        assert_eq!(archive_file_name(&linux), "runtime.tar.zst");
        assert_eq!(archive_file_name(&windows), "runtime.zip");
        assert_eq!(linux.archive, ArchiveKind::TarZst);
        assert_eq!(windows.archive, ArchiveKind::Zip);
    }
}
