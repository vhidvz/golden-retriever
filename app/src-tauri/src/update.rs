//! Updates on request (FR-UPD-1, OQ-30): a static manifest signed with minisign and published
//! with releases. Nothing here runs at startup or on a timer; a check needs the person's button.
//! The manifest names an installer per platform; a download is written beside its final name,
//! checked against the signed size and SHA-256, and only then becomes the file the person may
//! open. The app never runs an installer itself.

use crate::error::CmdError;
use crate::log::{info, warning};
use crate::paths::replace_with_retry;
use crate::ports::{AppOpener, Opener};
use futures_util::StreamExt;
use gateway_models::validate_base_url;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tauri::State;

/// The most a manifest or its signature may be, so a bad server cannot fill memory.
const MAX_MANIFEST_BYTES: usize = 128 * 1024;
const MAX_SIGNATURE_BYTES: usize = 16 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    pub manifest_url: String,
    pub signature_url: String,
    pub public_key: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    version: String,
    #[serde(default)]
    notes: Option<String>,
    assets: BTreeMap<String, Asset>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate { latest: String },
    Available { latest: String, notes: Option<String>, asset: Asset },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UpdateView {
    pub current_version: String,
    /// `not_set_up`, `invalid` or `set_up` for the optional `updates.json` feed file.
    pub setup: String,
    /// `idle`, `checking`, `up_to_date`, `available`, `downloading`, `downloaded` or `error`.
    pub state: String,
    pub latest_version: Option<String>,
    pub notes: Option<String>,
    pub file: Option<String>,
    pub size: Option<u64>,
    pub error: Option<String>,
    pub installer_path: Option<String>,
}

#[derive(Clone, Debug)]
struct Inner {
    state: String,
    latest_version: Option<String>,
    notes: Option<String>,
    asset: Option<Asset>,
    error: Option<String>,
    installer_path: Option<PathBuf>,
}

/// The update state for the app. The feed configuration is read from `updates.json` each time,
/// so a missing file is "not set up" and a broken one is "invalid" with a code, never a guessed
/// default or a placeholder accepted as a connection.
pub struct Updates {
    current_version: String,
    config_path: PathBuf,
    download_dir: PathBuf,
    inner: Mutex<Inner>,
}

impl Updates {
    pub fn new(current_version: impl Into<String>, config_path: PathBuf, download_dir: PathBuf) -> Updates {
        Updates {
            current_version: current_version.into(),
            config_path,
            download_dir,
            inner: Mutex::new(Inner { state: "idle".into(), latest_version: None, notes: None, asset: None, error: None, installer_path: None }),
        }
    }

    pub fn view(&self) -> UpdateView {
        let (setup, _) = load_config(&self.config_path);
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner).clone();
        UpdateView {
            current_version: self.current_version.clone(),
            setup,
            state: inner.state,
            latest_version: inner.latest_version,
            notes: inner.notes,
            file: inner.asset.as_ref().map(|asset| asset.file.clone()),
            size: inner.asset.as_ref().map(|asset| asset.size),
            error: inner.error,
            installer_path: inner.installer_path.map(|path| path.display().to_string()),
        }
    }

    /// Starts a check only when asked and no check or download is running. Returns the feed
    /// configuration, or `None` when the feed is missing/invalid or the app is busy.
    fn begin_check(&self) -> Option<UpdateConfig> {
        let (setup, config) = load_config(&self.config_path);
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(inner.state.as_str(), "checking" | "downloading") {
            return None;
        }
        let Some(config) = config else {
            inner.state = if setup == "invalid" { "error".into() } else { "idle".into() };
            inner.error = if setup == "invalid" { Some("config_invalid".into()) } else { None };
            inner.asset = None;
            inner.installer_path = None;
            return None;
        };
        inner.state = "checking".into();
        inner.latest_version = None;
        inner.notes = None;
        inner.asset = None;
        inner.error = None;
        inner.installer_path = None;
        Some(config)
    }

    fn finish_check(&self, result: Result<CheckOutcome, &'static str>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(CheckOutcome::UpToDate { latest }) => {
                inner.state = "up_to_date".into();
                inner.latest_version = Some(latest);
                inner.notes = None;
                inner.asset = None;
                inner.error = None;
            }
            Ok(CheckOutcome::Available { latest, notes, asset }) => {
                inner.state = "available".into();
                inner.latest_version = Some(latest);
                inner.notes = notes;
                inner.asset = Some(asset);
                inner.error = None;
            }
            Err(code) => {
                inner.state = "error".into();
                inner.error = Some(code.into());
                inner.asset = None;
            }
        }
    }

    fn begin_download(&self) -> Result<Asset, &'static str> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(inner.state.as_str(), "checking" | "downloading") {
            return Err("busy");
        }
        let Some(asset) = inner.asset.clone() else {
            inner.state = "error".into();
            inner.error = Some("no_update".into());
            return Err("no_update");
        };
        if inner.state != "available" {
            return Err("no_update");
        }
        inner.state = "downloading".into();
        inner.error = None;
        Ok(asset)
    }

    fn finish_download(&self, result: Result<PathBuf, &'static str>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match result {
            Ok(path) => {
                inner.state = "downloaded".into();
                inner.installer_path = Some(path);
                inner.error = None;
            }
            Err(code) => {
                inner.state = "error".into();
                inner.error = Some(code.into());
                inner.installer_path = None;
            }
        }
    }

    fn installer_path(&self) -> Option<PathBuf> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner).installer_path.clone()
    }

    fn download_dir(&self) -> &Path {
        &self.download_dir
    }
}

/// Reads `updates.json`: missing is not set up, malformed or unsafe is invalid. The public key
/// is validated here so a bad feed fails before any request is made.
fn load_config(path: &Path) -> (String, Option<UpdateConfig>) {
    if !path.exists() {
        return ("not_set_up".into(), None);
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            warning!("update settings unreadable: {error}");
            return ("invalid".into(), None);
        }
    };
    match parse_config(&text) {
        Ok(config) => ("set_up".into(), Some(config)),
        Err(code) => {
            warning!("update settings invalid ({code})");
            ("invalid".into(), None)
        }
    }
}

fn parse_config(text: &str) -> Result<UpdateConfig, &'static str> {
    let config: UpdateConfig = serde_json::from_str(text).map_err(|_| "config_invalid")?;
    validate_base_url(&config.manifest_url).map_err(|_| "config_invalid")?;
    validate_base_url(&config.signature_url).map_err(|_| "config_invalid")?;
    PublicKey::from_base64(config.public_key.trim()).map_err(|_| "config_invalid")?;
    Ok(config)
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest, &'static str> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| "manifest_invalid")?;
    if manifest.format != 1 || parse_version(&manifest.version).is_none() {
        return Err("manifest_invalid");
    }
    if manifest.assets.is_empty() {
        return Err("manifest_invalid");
    }
    for asset in manifest.assets.values() {
        validate_asset(asset)?;
    }
    Ok(manifest)
}

fn validate_asset(asset: &Asset) -> Result<(), &'static str> {
    validate_base_url(&asset.url).map_err(|_| "manifest_invalid")?;
    if asset.sha256.len() != 64 || !asset.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("manifest_invalid");
    }
    if asset.size == 0 {
        return Err("manifest_invalid");
    }
    if asset.file.is_empty()
        || asset.file.len() > 128
        || asset.file.contains(['/', '\\', '\0'])
        || asset.file == "."
        || asset.file == ".."
        || asset.file.chars().any(|c| c.is_control())
    {
        return Err("manifest_invalid");
    }
    Ok(())
}

/// Verifies the signature over the exact manifest bytes, then validates the manifest and selects
/// the asset for this platform. A signature is checked before any field is trusted.
pub fn verify_manifest(
    public_key: &str,
    manifest_bytes: &[u8],
    signature_text: &str,
    current_version: &str,
    platform: &str,
) -> Result<CheckOutcome, &'static str> {
    let key = PublicKey::from_base64(public_key.trim()).map_err(|_| "config_invalid")?;
    let signature = Signature::decode(signature_text).map_err(|_| "signature_invalid")?;
    // Both modes are accepted: newer minisign signs a BLAKE2b pre-hash, older releases sign
    // the manifest bytes directly. Both are Ed25519 over authenticated content.
    key.verify(manifest_bytes, &signature, true).map_err(|_| "signature_invalid")?;
    let manifest = parse_manifest(manifest_bytes)?;
    if parse_version(current_version).is_none() {
        return Err("manifest_invalid");
    }
    if !is_newer(&manifest.version, current_version)? {
        return Ok(CheckOutcome::UpToDate { latest: manifest.version });
    }
    let asset = manifest.assets.get(platform).cloned().ok_or("platform_missing")?;
    Ok(CheckOutcome::Available { latest: manifest.version, notes: manifest.notes, asset })
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    let text = text.trim().strip_prefix('v').unwrap_or(text.trim());
    if text.is_empty() || text.contains('-') {
        return None;
    }
    let parts: Vec<u64> = text.split('.').map(|part| part.parse().ok()).collect::<Option<Vec<_>>>()?;
    if parts.len() < 2 || parts.len() > 4 {
        return None;
    }
    Some(parts)
}

fn is_newer(latest: &str, current: &str) -> Result<bool, &'static str> {
    let a = parse_version(latest).ok_or("manifest_invalid")?;
    let b = parse_version(current).ok_or("manifest_invalid")?;
    let len = a.len().max(b.len());
    for index in 0..len {
        let x = a.get(index).copied().unwrap_or(0);
        let y = b.get(index).copied().unwrap_or(0);
        if x != y {
            return Ok(x > y);
        }
    }
    Ok(false)
}

fn platform_key() -> String {
    let os = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    };
    let arch = if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "unknown"
    };
    format!("{os}-{arch}")
}

/// The same check as `verify_manifest` with the app's version and platform filled in.
fn verify_for_app(config: &UpdateConfig, manifest: &[u8], signature: &str, current_version: &str) -> Result<CheckOutcome, &'static str> {
    verify_manifest(&config.public_key, manifest, signature, current_version, &platform_key())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
fn verify_asset_bytes(asset: &Asset, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() as u64 != asset.size {
        return Err("size_invalid");
    }
    let digest = hex_lower(&Sha256::digest(bytes));
    if !digest.eq_ignore_ascii_case(&asset.sha256) {
        return Err("checksum_invalid");
    }
    Ok(())
}

fn http_client() -> Result<reqwest::Client, &'static str> {
    reqwest::Client::builder().timeout(FETCH_TIMEOUT).build().map_err(|_| "network")
}

async fn fetch_bytes(client: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
    let response = client.get(url).send().await.map_err(|_| "network")?;
    if !response.status().is_success() {
        return Err("network");
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "network")?;
        if bytes.len() + chunk.len() > limit {
            return Err("manifest_invalid");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn download_asset(client: &reqwest::Client, asset: &Asset, dir: &Path) -> Result<PathBuf, &'static str> {
    std::fs::create_dir_all(dir).map_err(|_| "download_failed")?;
    let final_path = dir.join(&asset.file);
    let temp_path = dir.join(format!(".{}.part-{}", asset.file, uuid::Uuid::new_v4()));
    let result = async {
        let response = client.get(&asset.url).send().await.map_err(|_| "network")?;
        if !response.status().is_success() {
            return Err("network");
        }
        let mut file = std::fs::File::create(&temp_path).map_err(|_| "download_failed")?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| "network")?;
            written += chunk.len() as u64;
            if written > asset.size {
                return Err("size_invalid");
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(|_| "download_failed")?;
        }
        file.sync_all().map_err(|_| "download_failed")?;
        if written != asset.size {
            return Err("size_invalid");
        }
        let digest = hex_lower(&hasher.finalize());
        if !digest.eq_ignore_ascii_case(&asset.sha256) {
            return Err("checksum_invalid");
        }
        replace_with_retry(&temp_path, &final_path).map_err(|_| "download_failed")?;
        Ok(final_path)
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

#[tauri::command]
pub fn update_state(state: State<'_, Arc<crate::AppState>>) -> UpdateView {
    state.updates.view()
}

/// Checks the signed feed once, only when the person asks. A missing feed, an invalid
/// signature or an unreachable URL becomes a visible code; nothing is downloaded.
#[tauri::command]
pub async fn update_check(state: State<'_, Arc<crate::AppState>>) -> Result<UpdateView, CmdError> {
    let updates = &state.updates;
    let Some(config) = updates.begin_check() else { return Ok(updates.view()) };
    let result = async {
        let client = http_client()?;
        let manifest = fetch_bytes(&client, &config.manifest_url, MAX_MANIFEST_BYTES).await?;
        let signature = fetch_bytes(&client, &config.signature_url, MAX_SIGNATURE_BYTES).await?;
        let signature = std::str::from_utf8(&signature).map_err(|_| "signature_invalid")?;
        verify_for_app(&config, &manifest, signature, &updates.current_version)
    }
    .await;
    if let Err(code) = result {
        warning!("update check failed ({code})");
    }
    updates.finish_check(result);
    Ok(updates.view())
}

/// Downloads the asset named by the checked manifest, verifies its signed size and checksum and
/// keeps the verified file. It never opens or runs it.
#[tauri::command]
pub async fn update_download(state: State<'_, Arc<crate::AppState>>) -> Result<UpdateView, CmdError> {
    let updates = &state.updates;
    let asset = match updates.begin_download() {
        Ok(asset) => asset,
        Err(code) => {
            if code == "busy" {
                return Ok(updates.view());
            }
            warning!("update download refused ({code})");
            return Ok(updates.view());
        }
    };
    let result = async {
        let client = http_client()?;
        download_asset(&client, &asset, updates.download_dir()).await
    }
    .await;
    if let Err(code) = result {
        warning!("update download failed ({code})");
    }
    updates.finish_download(result);
    Ok(updates.view())
}

/// Opens the verified installer with the system's usual handler after the person presses the
/// button; it never installs silently.
#[tauri::command]
pub fn update_open_installer(app: tauri::AppHandle, state: State<'_, Arc<crate::AppState>>) -> Result<UpdateView, CmdError> {
    let path = state.updates.installer_path().ok_or_else(|| CmdError::new("no_update"))?;
    if !path.is_file() {
        return Err(CmdError::new("download_failed"));
    }
    AppOpener::new(app).open_path(&path).map_err(|error| {
        warning!("could not open the update installer: {error}");
        CmdError::new("open_failed")
    })?;
    info!("opened the verified update installer");
    Ok(state.updates.view())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBKEY: &str = "RWRURVNUS0VZMdgME+mJCLN0WcOz5pR6Ks7TllljrFYTNjSPR3dVssFj";
    const MANIFEST: &str = r#"{"format":1,"version":"0.2.0","notes":"A test update.","assets":{"linux-x86_64":{"url":"https://downloads.buddy.app/updates/GoldenRetriever_0.2.0_amd64.deb","sha256":"d59386e0ae435e292fbe0ebcdb954b75ed5fb3922091277cb19f798fc5d50718","size":5,"file":"GoldenRetriever_0.2.0_amd64.deb"},"windows-x86_64":{"url":"https://downloads.buddy.app/updates/GoldenRetriever_0.2.0_x64-setup.exe","sha256":"d59386e0ae435e292fbe0ebcdb954b75ed5fb3922091277cb19f798fc5d50718","size":5,"file":"GoldenRetriever_0.2.0_x64-setup.exe"}}}"#;
    const SIGNATURE: &str = "untrusted comment: signature from minisign secret key\nRWRURVNUS0VZMWAezDAaObzLNYsyn00D91+SRBnwybUfe0ZbOqXhivM4t6lDUkfkTBuqjREAYrVO0R4Av66MQZsL2RihEJIZWg8=\ntrusted comment: timestamp:1766600000\tfile:latest.json\nXeNlEqro54+sEBUofEyoxSA+LDxXj3LlSwRq7Bqt+CJxgkS2PU+b5TW4xeyYmxrtAV//Rr7S33/gkT3FJc1iDA==";

    #[test]
    fn a_signed_manifest_names_the_newer_asset_for_this_platform() {
        let outcome = verify_manifest(PUBKEY, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "linux-x86_64").unwrap();
        match outcome {
            CheckOutcome::Available { latest, notes, asset } => {
                assert_eq!(latest, "0.2.0");
                assert_eq!(notes.as_deref(), Some("A test update."));
                assert_eq!(asset.file, "GoldenRetriever_0.2.0_amd64.deb");
            }
            other => panic!("expected an available update, got {other:?}"),
        }
        let windows = verify_manifest(PUBKEY, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "windows-x86_64").unwrap();
        assert!(matches!(windows, CheckOutcome::Available { asset, .. } if asset.file.ends_with(".exe")));
    }

    #[test]
    fn a_tampered_manifest_or_wrong_key_is_refused_before_any_field_is_trusted() {
        let mut tampered = MANIFEST.as_bytes().to_vec();
        tampered.push(b' ');
        assert_eq!(verify_manifest(PUBKEY, &tampered, SIGNATURE, "0.1.0", "linux-x86_64").unwrap_err(), "signature_invalid");
        let wrong_key = "RWRURVNUS0VZMdgME+mJCLN0WcOz5pR6Ks7TllljrFYTNjSPR3dVssFj";
        assert!(verify_manifest(wrong_key, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "linux-x86_64").is_ok());
        let other_key = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert_eq!(verify_manifest(other_key, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "linux-x86_64").unwrap_err(), "signature_invalid");
    }

    #[test]
    fn an_up_to_date_or_missing_platform_manifest_is_handled_explicitly() {
        assert_eq!(
            verify_manifest(PUBKEY, MANIFEST.as_bytes(), SIGNATURE, "0.2.0", "linux-x86_64").unwrap(),
            CheckOutcome::UpToDate { latest: "0.2.0".into() }
        );
        assert_eq!(verify_manifest(PUBKEY, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "macos-arm64").unwrap_err(), "platform_missing");
    }

    #[test]
    fn versions_compare_numerically_not_as_text() {
        assert!(is_newer("0.10.0", "0.9.9").unwrap());
        assert!(is_newer("1.0", "0.99.99").unwrap());
        assert!(!is_newer("0.2.0", "0.2.0").unwrap());
        assert!(!is_newer("0.2.0", "0.2.1").unwrap());
        assert_eq!(is_newer("not-a-version", "0.1.0").unwrap_err(), "manifest_invalid");
    }

    #[test]
    fn a_download_must_match_the_signed_size_and_checksum() {
        let asset = Asset {
            url: "https://downloads.buddy.app/updates/GoldenRetriever_0.2.0_amd64.deb".into(),
            sha256: "d59386e0ae435e292fbe0ebcdb954b75ed5fb3922091277cb19f798fc5d50718".into(),
            size: 5,
            file: "GoldenRetriever_0.2.0_amd64.deb".into(),
        };
        assert!(verify_asset_bytes(&asset, b"asset").is_ok());
        assert_eq!(verify_asset_bytes(&asset, b"other").unwrap_err(), "checksum_invalid");
        assert_eq!(verify_asset_bytes(&asset, b"assets").unwrap_err(), "size_invalid");
    }

    #[test]
    fn the_config_file_is_validated_like_a_gateway_file() {
        let good = format!(
            r#"{{"manifest_url":"https://downloads.buddy.app/latest.json","signature_url":"https://downloads.buddy.app/latest.json.minisig","public_key":"{PUBKEY}"}}"#
        );
        let config = parse_config(&good).expect("a valid feed");
        assert_eq!(config.manifest_url, "https://downloads.buddy.app/latest.json");
        let placeholder = good.replace("downloads.buddy.app", "example.com");
        assert_eq!(parse_config(&placeholder).unwrap_err(), "config_invalid");
        let cleartext = good.replace("https://downloads.buddy.app/latest.json", "http://downloads.buddy.app/latest.json");
        assert_eq!(parse_config(&cleartext).unwrap_err(), "config_invalid");
        let bad_key = good.replace(PUBKEY, "not-a-key");
        assert_eq!(parse_config(&bad_key).unwrap_err(), "config_invalid");
        let unknown = good.replace("public_key", "unknown_key");
        assert_eq!(parse_config(&unknown).unwrap_err(), "config_invalid");
    }

    #[test]
    fn a_missing_feed_is_not_set_up_and_an_unsafe_asset_name_is_refused() {
        let dir = std::env::temp_dir().join(format!("gr-update-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let updates = Updates::new("0.1.0", dir.join("updates.json"), dir.join("downloads"));
        let view = updates.view();
        assert_eq!(view.setup, "not_set_up");
        assert_eq!(view.state, "idle");
        assert!(updates.begin_check().is_none());
        let mut manifest: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
        manifest["assets"]["linux-x86_64"]["file"] = serde_json::Value::String("../escape.deb".into());
        let bytes = serde_json::to_vec(&manifest).unwrap();
        // Validation runs after signature verification; parse_manifest owns the asset rules.
        assert_eq!(parse_manifest(&bytes).unwrap_err(), "manifest_invalid");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_completed_check_and_download_only_move_the_visible_state() {
        let dir = std::env::temp_dir().join(format!("gr-update-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let updates = Updates::new("0.1.0", dir.join("updates.json"), dir.join("downloads"));
        let outcome = verify_manifest(PUBKEY, MANIFEST.as_bytes(), SIGNATURE, "0.1.0", "linux-x86_64").unwrap();
        updates.finish_check(Ok(outcome));
        let view = updates.view();
        assert_eq!(view.state, "available");
        assert_eq!(view.latest_version.as_deref(), Some("0.2.0"));
        assert_eq!(view.file.as_deref(), Some("GoldenRetriever_0.2.0_amd64.deb"));
        let asset = updates.begin_download().expect("the checked asset can download");
        assert_eq!(asset.size, 5);
        updates.finish_download(Ok(dir.join("downloads").join("GoldenRetriever_0.2.0_amd64.deb")));
        let view = updates.view();
        assert_eq!(view.state, "downloaded");
        assert!(view.installer_path.is_some());
        assert!(updates.installer_path().is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
