//! The marketplace shelf of the Skills page, as commands.
//!
//! The shared server is the authority: this host reads the public catalog and, with the
//! account session's bearer token, the signed-in listing detail, entitlements and the free
//! grant. It never stores a token, never logs a raw server message and never exposes a
//! plaintext skill body: the wire types from `gateway-marketplace` are mapped to small view
//! models that carry only public metadata.
//!
//! A missing shared-server section reads **not set up**; a malformed one reads **invalid**;
//! a configured server that cannot be reached reads **unreachable**; no account session reads
//! **signed out**, while the public catalog can still be browsed. Publication requests and
//! creator earnings pass the server's answers through untouched.
//!
//! T8.2b adds the device key lifecycle and the encrypted artifact cache. The X25519 private
//! key lives in the OS credential store beside the identity refresh token (injected as an
//! in-memory store in tests); its public key registers once per account. An explicit Prepare
//! action checks the server's granted entitlement, refuses yanked versions and verifies the
//! artifact hash and Ed25519 signature before decrypting in memory only. Only encrypted bytes,
//! the wrapped key and public version metadata are cached, under owner-only atomic files.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::paths::{ensure_private_dir, write_private_atomically};
use crate::senses::accessibility::{self, ControlTarget, MAX_TEXT_CHARS};
use crate::senses::plan::{self, Sensitivity};
use crate::settings::{Connections, Setup as GatewaySetup};
use crate::skills::Policy;
use gateway_marketplace::{
    ApplicationStatus, ArtifactAction, ArtifactError, ArtifactStep, BUDDY_SLUG, CatalogFilter, CatalogRow, CryptoError, DeclarativeArtifact,
    DeviceKeyPair, DeviceStatus, Earnings, Entitlement, EntitlementKind, EntitlementState, ErrorKind, ExecutableAction, ExecutableContainer,
    ExecutableError, ExecutableInputKind, ExecutableManifest, KycStatus, ListingDetail, LocalizedText, MarketplaceClient, MarketplaceConfig,
    MarketplaceError, Payout, PayoutStatus, Pricing, PublisherApplication, PublisherApply, PublisherKind, PublisherVersion, PublisherVersionRequest,
    Setup, SharedSection, VersionPublic, WrappedKey, decrypt_version, parse_artifact, parse_executable_container, parse_executable_manifest_value,
    verify_version,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skill_runtime::{
    CapabilityPolicy, Config as SkillRuntimeConfig, ControlTarget as SkillControlTarget, HostError, PermissionDecision, ReadFileResult, RunRequest,
    SkillHost, SkillRuntime, StopToken, sanitize_text,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, State};

/// The shared connection's setup state, with the app's `not_set_up` spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    NotSetUp,
    Invalid,
    Configured,
}

/// What the page reads at a glance. `Unreachable` is an observation, never a setup state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    NotSetUp,
    Invalid,
    Configured,
    Unreachable,
    SignedOut,
}

#[derive(Clone, Debug, Serialize)]
pub struct MarketplaceStateView {
    /// `not_set_up`, `invalid` or `configured`.
    pub setup: SetupState,
    /// The stable invalid reason code only (for example `placeholder_host`), never a raw message.
    pub reason: Option<String>,
    pub signed_in: bool,
    /// `not_set_up`, `invalid`, `configured`, `unreachable` or `signed_out`.
    pub state: LifecycleState,
    /// `None` until a catalog read is attempted; then whether the last catalog read worked.
    pub catalog_available: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublisherView {
    pub id: String,
    pub display_name: String,
    /// `official`, `unofficial` or `other`.
    pub kind: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRowView {
    pub id: String,
    pub skill_id: String,
    pub title: String,
    pub description: String,
    pub publisher: PublisherView,
    /// `free`, `paid` or `other`.
    pub pricing: &'static str,
    pub price_micro: i64,
    pub currency: String,
    pub version: u32,
    pub permissions: Vec<String>,
    pub min_buddy_version: String,
    pub changelog: String,
    pub official: bool,
    /// Known from a listing detail's version; `None` when the catalog row did not carry it.
    pub review_status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceVersionView {
    pub id: String,
    pub version: u32,
    pub permissions: Vec<String>,
    pub review_status: Option<String>,
    pub changelog: String,
    pub min_buddy_version: String,
    pub published_at: Option<String>,
    pub artifact_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceListingView {
    pub listing: MarketplaceRowView,
    pub versions: Vec<MarketplaceVersionView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceEntitlementView {
    pub id: String,
    pub listing_id: String,
    pub skill_id: Option<String>,
    pub title: Option<String>,
    pub version: Option<u32>,
    /// `free`, `paid` or `other`.
    pub kind: &'static str,
    /// `granted`, `revoked`, `expired` or `other`.
    pub state: &'static str,
    pub granted_at: Option<String>,
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceApplicationView {
    pub id: String,
    pub skill_id: String,
    pub title: String,
    pub display_name: String,
    /// `pending`, `approved`, `rejected` or `other`.
    pub status: &'static str,
    /// `none`, `pending`, `approved`, `rejected` or `other`.
    pub kyc_status: &'static str,
    /// `free`, `paid` or `other`.
    pub pricing: &'static str,
    pub currency: String,
    pub proposed_price_min_micro: i64,
    pub proposed_price_max_micro: i64,
    pub approved_price_min_micro: Option<i64>,
    pub approved_price_max_micro: Option<i64>,
    /// The owned listing once the application has one; `None` before publication.
    pub listing_id: Option<String>,
    pub created_at: String,
    pub reviewed_at: Option<String>,
    /// The server's review note; `None` when blank, never invented locally.
    pub decision_reason: Option<String>,
}

/// A version request or published version of a publisher's own listing. It carries only public
/// metadata and never artifact bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplacePublisherVersionView {
    pub id: String,
    pub listing_id: String,
    pub skill_id: String,
    pub version: u32,
    pub review_status: String,
    pub artifact_size: u64,
    pub changelog: String,
    pub min_buddy_version: String,
    /// The server's review note; `None` when blank, never invented locally.
    pub decision_reason: Option<String>,
    pub created_at: String,
    pub reviewed_at: Option<String>,
    pub published_at: Option<String>,
    pub yanked_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceEarningsPublisherView {
    pub id: String,
    pub display_name: String,
    /// `official`, `unofficial` or `other`.
    pub kind: &'static str,
    /// `none`, `pending`, `approved`, `rejected` or `other`.
    pub kyc_status: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplacePayoutView {
    pub id: String,
    pub sale_ref: String,
    /// The listing and skill identity from the server; `None` when an old row omitted them.
    pub listing_id: Option<String>,
    pub skill_id: Option<String>,
    pub gross_micro: i64,
    pub vat_micro: i64,
    pub net_micro: i64,
    pub cost_micro: i64,
    pub profit_micro: i64,
    /// The server's configured creator share, in basis points, never recalculated here.
    pub share_bp: u32,
    pub share_micro: i64,
    /// The server's configured platform share, in basis points, never recalculated here.
    pub platform_bp: u32,
    pub platform_micro: i64,
    pub withheld_micro: i64,
    pub paid_micro: i64,
    pub offset_micro: i64,
    pub unpaid_micro: i64,
    pub withholding_tax_record_id: Option<String>,
    pub currency: String,
    /// `accrued`, `approved`, `paid`, `held`, `reversed` or `other`.
    pub status: &'static str,
    /// The server's timestamps; `None` reads unknown, never invented.
    pub created_at: Option<String>,
    pub paid_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceEarningsView {
    pub publisher: Option<MarketplaceEarningsPublisherView>,
    pub accrued_micro: i64,
    pub withheld_micro: i64,
    pub paid_micro: i64,
    pub payouts: Vec<MarketplacePayoutView>,
}

/// The result of an explicit Prepare action: verified encrypted metadata only. There is no
/// plaintext, body, wrapped key or device key material in this view model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplacePreparedView {
    pub listing_id: String,
    pub skill_id: String,
    pub version: u32,
    /// Always `encrypted_cached`: the copy on disk is verified and encrypted.
    pub state: &'static str,
    pub verified: bool,
    pub encrypted_only: bool,
    pub artifact_size: u64,
    pub artifact_hash: String,
    pub key_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceLocalizedView {
    pub en: String,
    pub fa: String,
}

impl From<LocalizedText> for MarketplaceLocalizedView {
    fn from(text: LocalizedText) -> Self {
        MarketplaceLocalizedView { en: text.en, fa: text.fa }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceTypeTextFieldView {
    /// Zero-based step index; the Run form sends its value under this key.
    pub step: usize,
    pub app: String,
    pub frame: String,
    pub role: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunInputView {
    pub id: String,
    pub label: MarketplaceLocalizedView,
    /// `text` or `choice`.
    pub kind: &'static str,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceExecutableLimitsView {
    pub timeout_ms: u64,
    pub memory_mib: u32,
    pub output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunActionView {
    pub id: String,
    pub label: MarketplaceLocalizedView,
    pub permissions: Vec<String>,
    /// Only the locators of fields that take a person-supplied value; never a value.
    pub type_text: Vec<MarketplaceTypeTextFieldView>,
    /// Typed Run-form inputs of an executable action, keyed by input id; never a value.
    #[serde(default)]
    pub inputs: Vec<MarketplaceRunInputView>,
}

/// Actions and permissions of a validated artifact, with no artifact body or values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunPlanView {
    pub listing_id: String,
    pub version: u32,
    pub skill_id: String,
    pub entry: String,
    pub permissions: Vec<String>,
    pub actions: Vec<MarketplaceRunActionView>,
    /// True for a validated version-2 executable artifact.
    #[serde(default)]
    pub executable: bool,
    /// Signed manifest limits of an executable artifact; never a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<MarketplaceExecutableLimitsView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunStepView {
    pub index: usize,
    pub kind: &'static str,
    pub ok: bool,
    pub code: Option<String>,
}

/// The result of one explicit Run action. No artifact body, target values or commands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunResultView {
    pub listing_id: String,
    pub version: u32,
    pub action_id: String,
    pub ok: bool,
    pub code: String,
    pub steps: Vec<MarketplaceRunStepView>,
    pub notices: Vec<MarketplaceLocalizedView>,
    pub done: Option<MarketplaceLocalizedView>,
    /// Plain text returned by an executable skill, already stripped of control sequences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MarketplaceRunApprovalView {
    pub listing_id: String,
    pub version: u32,
    pub action_id: String,
    pub label: MarketplaceLocalizedView,
    pub permissions: Vec<String>,
    /// Stable reason codes (`policy_ask`, `sensitive_target`, ...), never artifact text.
    pub reasons: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MarketplaceRunOutcome {
    Done { result: MarketplaceRunResultView },
    NeedsApproval { skill: String, arguments: Value, code: String, details: MarketplaceRunApprovalView, can_remember: bool },
}

/// The Publish form's fields, matching the server's apply request.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct PublishApplyInput {
    pub display_name: String,
    pub title: String,
    pub description: String,
    pub skill_id: String,
    #[serde(default)]
    pub pricing: String,
    pub price_min_micro: i64,
    pub price_max_micro: i64,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub terms: String,
    #[serde(default)]
    pub manifest: serde_json::Value,
}

/// The edited private skill submitted as a new version of an already-published listing. The
/// private copy stays on this computer; the server stores and protects the uploaded copy.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct PublishVersionInput {
    pub listing_id: String,
    pub skill_id: String,
    /// The private skill's edited body, sent as the protected marketplace copy.
    pub artifact: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub min_buddy_version: String,
}

#[derive(Clone, Debug)]
struct Observation {
    source: String,
    reachable: bool,
    catalog_ok: Option<bool>,
}

/// The last server entitlement read, kept only for display and age. It never grants access:
/// every Prepare and cache use still checks the server.
#[derive(Default)]
struct EntitlementMemory {
    source: Option<String>,
    account_id: Option<String>,
    known: bool,
    items: Vec<MarketplaceEntitlementView>,
    last_success: Option<f64>,
}

/// Where the marketplace device private key lives between launches. The app ships
/// [`KeyringDeviceStore`], matching the identity refresh token's OS credential store pattern;
/// tests substitute an in-memory store so no real keyring is touched.
pub trait DeviceKeyStore: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, value: &str) -> Result<(), String>;
    fn delete(&self);
}

/// The device key record in the OS credential store: the Windows Credential Manager, the macOS
/// Keychain, or the Secret Service on Linux. It uses the same service as the refresh token
/// under its own entry name, so the two credentials never overwrite each other.
#[derive(Debug, Default)]
pub struct KeyringDeviceStore;

const CREDENTIAL_SERVICE: &str = "io.github.vhidvz.golden-retriever";
const DEVICE_KEY_USERNAME: &str = "marketplace-device-key";

impl KeyringDeviceStore {
    fn entry(&self) -> Result<keyring::v1::Entry, String> {
        keyring::v1::Entry::new(CREDENTIAL_SERVICE, DEVICE_KEY_USERNAME).map_err(|error| format!("the credential store is not available: {error}"))
    }
}

impl DeviceKeyStore for KeyringDeviceStore {
    fn load(&self) -> Option<String> {
        let entry = self.entry().ok()?;
        entry.get_password().ok()
    }

    fn save(&self, value: &str) -> Result<(), String> {
        if value.trim().is_empty() {
            return Err("an empty device key record is never stored".into());
        }
        self.entry()?.set_password(value).map_err(|error| format!("the credential store refused the device key: {error}"))
    }

    fn delete(&self) {
        if let Ok(entry) = self.entry() {
            let _ = entry.delete_credential();
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredDevice {
    private_key: String,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
}

#[derive(Clone)]
struct DeviceSlot {
    keypair: DeviceKeyPair,
    device_id: Option<String>,
    account_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct CacheMetadata {
    format: u32,
    listing_id: String,
    skill_id: String,
    entitlement_id: String,
    device_id: String,
    cached_at: i64,
    version_metadata: VersionPublic,
}

struct CachedFiles {
    metadata: CacheMetadata,
    wrapped: WrappedKey,
    artifact: Vec<u8>,
}

/// The last observed reachability of the configured marketplace. It holds no credential and
/// lives in memory only; a changed shared address ignores an older observation.
pub struct MarketplaceHost {
    observation: Mutex<Option<Observation>>,
    entitlements: Mutex<EntitlementMemory>,
    device_store: Arc<dyn DeviceKeyStore>,
    device: Mutex<Option<DeviceSlot>>,
    /// Serializes device registration so two Prepare actions cannot register twice.
    device_lock: tokio::sync::Mutex<()>,
    /// The one executable run's Stop token while it is active; cleared when it ends.
    active_stop: Mutex<Option<StopToken>>,
    /// One shared Wasmtime engine, created lazily on the first executable run.
    runtime: Mutex<Option<Arc<SkillRuntime>>>,
}

impl MarketplaceHost {
    pub fn new(device_store: Arc<dyn DeviceKeyStore>) -> MarketplaceHost {
        MarketplaceHost {
            observation: Mutex::new(None),
            entitlements: Mutex::new(EntitlementMemory::default()),
            device_store,
            device: Mutex::new(None),
            device_lock: tokio::sync::Mutex::new(()),
            active_stop: Mutex::new(None),
            runtime: Mutex::new(None),
        }
    }

    fn executable_runtime(&self) -> Result<Arc<SkillRuntime>, CmdError> {
        let mut guard = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(runtime) = guard.as_ref() {
            return Ok(Arc::clone(runtime));
        }
        let runtime = SkillRuntime::new(SkillRuntimeConfig::default()).map_err(|_| CmdError::new("runtime_unavailable"))?;
        let runtime = Arc::new(runtime);
        *guard = Some(Arc::clone(&runtime));
        Ok(runtime)
    }

    fn begin_executable_run(&self) -> Result<StopToken, CmdError> {
        let mut active = self.active_stop.lock().unwrap_or_else(|p| p.into_inner());
        if active.is_some() {
            return Err(CmdError::new("busy"));
        }
        let token = StopToken::new();
        *active = Some(token.clone());
        Ok(token)
    }

    fn clear_executable_run(&self) {
        *self.active_stop.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Stops the running executable skill, if one is active.
    pub(crate) fn stop_executable_run(&self) -> bool {
        let active = self.active_stop.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(token) = active.as_ref() {
            token.stop();
            true
        } else {
            false
        }
    }

    /// Records a successful server entitlement reading under its source and account. A
    /// different source or account starts a fresh age instead of reusing the old one.
    fn entitlements_succeeded(&self, source: &str, account_id: Option<&str>, items: Vec<MarketplaceEntitlementView>, mono: f64) {
        let mut guard = self.entitlements.lock().unwrap_or_else(|p| p.into_inner());
        if guard.source.as_deref() != Some(source) || guard.account_id.as_deref() != account_id {
            *guard = EntitlementMemory::default();
            guard.source = Some(source.to_owned());
            guard.account_id = account_id.map(str::to_owned);
        }
        guard.known = true;
        guard.items = items;
        guard.last_success = Some(mono);
    }

    /// A failed read is unknown, never empty and never free; the last successful read's age is
    /// kept for display if there was one.
    fn entitlements_failed(&self, source: &str, account_id: Option<&str>, error: &MarketplaceError) {
        let mut guard = self.entitlements.lock().unwrap_or_else(|p| p.into_inner());
        if guard.source.as_deref() != Some(source) || guard.account_id.as_deref() != account_id {
            *guard = EntitlementMemory::default();
            guard.source = Some(source.to_owned());
            guard.account_id = account_id.map(str::to_owned);
        }
        guard.known = false;
        guard.items.clear();
        if error.is_signed_out() {
            guard.last_success = None;
        }
    }

    /// The remembered entitlement state for tests: known, items, and the last read's age.
    #[cfg(test)]
    pub(crate) fn remembered_entitlements_at(
        &self,
        source: &str,
        account_id: Option<&str>,
        mono: f64,
    ) -> (bool, Vec<MarketplaceEntitlementView>, Option<f64>) {
        let guard = self.entitlements.lock().unwrap_or_else(|p| p.into_inner());
        if guard.source.as_deref() != Some(source) || guard.account_id.as_deref() != account_id {
            return (false, Vec::new(), None);
        }
        (guard.known, guard.items.clone(), guard.last_success.map(|at| (mono - at).max(0.0)))
    }

    fn record(&self, source: &str, catalog: bool, outcome: Result<(), &MarketplaceError>) {
        if let Err(error) = &outcome
            && error.kind == ErrorKind::NotSignedIn
        {
            // Nothing was sent, so this observation says nothing about reachability.
            return;
        }
        let mut guard = self.observation.lock().unwrap_or_else(|p| p.into_inner());
        if !matches!(guard.as_ref(), Some(existing) if existing.source == source) {
            *guard = Some(Observation { source: source.to_owned(), reachable: true, catalog_ok: None });
        }
        let observed = guard.as_mut().expect("an observation was just set");
        match &outcome {
            Ok(()) => observed.reachable = true,
            Err(error) => {
                observed.reachable = !matches!(error.kind, ErrorKind::Unreachable | ErrorKind::Unavailable);
            }
        }
        if catalog {
            observed.catalog_ok = Some(outcome.is_ok());
        }
    }

    fn observed(&self, source: &str) -> Option<(bool, Option<bool>)> {
        let guard = self.observation.lock().unwrap_or_else(|p| p.into_inner());
        guard.as_ref().filter(|entry| entry.source == source).map(|entry| (entry.reachable, entry.catalog_ok))
    }

    fn load_stored_device(&self, account_id: Option<&str>) -> Option<DeviceSlot> {
        let text = self.device_store.load()?;
        let record: StoredDevice = match serde_json::from_str(&text) {
            Ok(record) => record,
            Err(_) => {
                warning!("stored marketplace device record unreadable; generating a new key");
                return None;
            }
        };
        let keypair = match DeviceKeyPair::from_private_base64(&record.private_key) {
            Ok(keypair) => keypair,
            Err(_) => {
                warning!("stored marketplace device key is invalid; generating a new key");
                return None;
            }
        };
        // A device id belongs to the account that registered it. A different account keeps the
        // key material but registers this public key under its own account.
        let device_id = if record.account_id.as_deref() == account_id { record.device_id } else { None };
        Some(DeviceSlot { keypair, device_id, account_id: account_id.map(str::to_owned) })
    }

    fn slot_for_account(&self, account_id: Option<&str>) -> Option<DeviceSlot> {
        let mut guard = self.device.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slot) = guard.as_mut() {
            if slot.account_id.as_deref() != account_id {
                slot.account_id = account_id.map(str::to_owned);
                slot.device_id = None;
            }
            return Some(slot.clone());
        }
        let loaded = self.load_stored_device(account_id)?;
        *guard = Some(loaded.clone());
        Some(loaded)
    }

    fn save_device(&self, slot: &DeviceSlot) {
        let record =
            StoredDevice { private_key: slot.keypair.private_key_base64(), device_id: slot.device_id.clone(), account_id: slot.account_id.clone() };
        match serde_json::to_string(&record) {
            Ok(text) => {
                if let Err(error) = self.device_store.save(&text) {
                    // The store error text never carries the key.
                    warning!("marketplace device key could not be stored: {error}");
                }
            }
            Err(_) => warning!("marketplace device key could not be encoded"),
        }
    }

    fn remember_device(&self, slot: &DeviceSlot) {
        *self.device.lock().unwrap_or_else(|p| p.into_inner()) = Some(slot.clone());
        self.save_device(slot);
    }

    fn current_keypair(&self, account_id: Option<&str>) -> Option<DeviceKeyPair> {
        self.slot_for_account(account_id).map(|slot| slot.keypair)
    }

    /// Returns the local key pair and its registered device id, generating and registering once
    /// when the credential store has none. Network and store errors carry stable codes only.
    async fn ensure_device(&self, state: &AppState, client: &MarketplaceClient, source: &str) -> Result<(DeviceKeyPair, String), CmdError> {
        let _serial = self.device_lock.lock().await;
        let account_id = state.session().map(|session| session.account_id);
        let mut slot = match self.slot_for_account(account_id.as_deref()) {
            Some(slot) => slot,
            None => {
                let keypair = DeviceKeyPair::generate().map_err(|error| {
                    warning!("marketplace device key generation failed: {error}");
                    CmdError::new("internal")
                })?;
                let slot = DeviceSlot { keypair, device_id: None, account_id: account_id.clone() };
                self.remember_device(&slot);
                slot
            }
        };
        if let Some(device_id) = slot.device_id.clone() {
            if uuid::Uuid::parse_str(device_id.trim()).is_ok() {
                return Ok((slot.keypair, device_id));
            }
            slot.device_id = None;
            self.remember_device(&slot);
        } else {
            // Keep the private key before the network call so a retry or restart reuses it.
            self.remember_device(&slot);
        }
        let public_key = slot.keypair.public_key_base64();
        let device = match client.register_device(&public_key).await {
            Ok(device) => {
                state.marketplace.record(source, false, Ok(()));
                device
            }
            Err(error) => {
                state.marketplace.record(source, false, Err(&error));
                log_failure("device registration", &error);
                return Err(prepare_error(&error));
            }
        };
        if device.status != DeviceStatus::Active {
            warning!("marketplace device registration returned status {:?}", device.status);
            return Err(CmdError::new("device_unavailable"));
        }
        if uuid::Uuid::parse_str(device.id.trim()).is_err() {
            return Err(CmdError::new("invalid"));
        }
        slot.device_id = Some(device.id.clone());
        self.remember_device(&slot);
        Ok((slot.keypair, device.id))
    }
}

fn setup_state(connections: &Connections) -> (SetupState, Option<String>) {
    match &connections.marketplace {
        Setup::NotConfigured => (SetupState::NotSetUp, None),
        Setup::Invalid { reason } => (SetupState::Invalid, Some(reason.clone())),
        Setup::Configured => match connections.models {
            GatewaySetup::Configured if connections.model_gateway.is_some() => (SetupState::Configured, None),
            _ => (SetupState::Invalid, Some("invalid_section".into())),
        },
    }
}

/// The marketplace state the page opens with. It never makes a request.
pub fn state_view(state: &AppState) -> MarketplaceStateView {
    let connections = state.connections();
    let (setup, reason) = setup_state(&connections);
    let signed_in = state.signed_in();
    let source = connections.model_gateway.as_ref().map(|gateway| gateway.config().base_url.to_string());
    let observed = source.as_deref().and_then(|source| state.marketplace.observed(source));
    let catalog_available = if setup == SetupState::Configured { observed.and_then(|(_, ok)| ok) } else { None };
    let lifecycle = match setup {
        SetupState::NotSetUp => LifecycleState::NotSetUp,
        SetupState::Invalid => LifecycleState::Invalid,
        SetupState::Configured => match observed {
            Some((false, _)) => LifecycleState::Unreachable,
            _ if !signed_in => LifecycleState::SignedOut,
            _ => LifecycleState::Configured,
        },
    };
    MarketplaceStateView { setup, reason, signed_in, state: lifecycle, catalog_available }
}

/// Builds a client against the shared model-gateway base URL, with the session token taken
/// from `AppState` at call time. A personal call without a session gets no token, so the
/// client crate fails locally with `not_signed_in` before sending anything.
fn client_for(state: &AppState) -> Result<(MarketplaceClient, String), CmdError> {
    let connections = state.connections();
    let gateway = match &connections.marketplace {
        Setup::NotConfigured => return Err(CmdError::new("marketplace_not_set_up")),
        Setup::Invalid { .. } => return Err(CmdError::new("marketplace_invalid")),
        Setup::Configured => connections.model_gateway.as_ref().ok_or_else(|| CmdError::new("marketplace_invalid"))?,
    };
    let shared = SharedSection { base_url: gateway.config().base_url.to_string(), contract: Some(gateway.config().contract.clone()), app_url: None };
    let token = state.session().map(|session| session.token.expose().to_owned());
    let config = MarketplaceConfig::from_section(&shared, token).map_err(|_| CmdError::new("marketplace_invalid"))?;
    let source = config.base_url.to_string();
    let client = MarketplaceClient::new(config).map_err(|error| {
        log_failure("client", &error);
        cmd_error(&error)
    })?;
    Ok((client, source))
}

fn cmd_error(error: &MarketplaceError) -> CmdError {
    if error.is_already_owned() {
        return CmdError::new("already_owned");
    }
    use ErrorKind as K;
    let code = match error.kind {
        K::NotSignedIn => "not_signed_in",
        K::Unreachable => "unreachable",
        K::Unauthorized => "unauthorized",
        K::Forbidden => "forbidden",
        K::Unavailable => "unavailable",
        K::NotFound => "not_found",
        K::InvalidRequest => "invalid_request",
        K::IdempotencyConflict => "idempotency_conflict",
        K::Invalid => "invalid",
    };
    CmdError::new(code)
}

/// Prepares stable codes for the artifact/key path: the server's `entitlement_required` and
/// `artifact_verification_failed` reasons keep their own names so the page can word them.
fn prepare_error(error: &MarketplaceError) -> CmdError {
    if error.is_entitlement_required() {
        return CmdError::new("entitlement_required");
    }
    if error.is_artifact_verification_failed() {
        return CmdError::new("artifact_verification_failed");
    }
    cmd_error(error)
}

/// A local verification/decryption failure is the same stable code as the server's tamper
/// refusal. CryptoError messages are generic and never carry bytes or keys.
fn crypto_error(error: CryptoError) -> CmdError {
    info!("marketplace artifact verification failed: {error}");
    CmdError::new("artifact_verification_failed")
}

/// Logs only stable codes and status; never the server's raw message, a token or a body.
fn log_failure(scope: &str, error: &MarketplaceError) {
    match error.kind {
        ErrorKind::Unreachable | ErrorKind::Unavailable => {
            warning!("marketplace {scope} failed: {} (status {:?})", error.code(), error.status);
        }
        _ => info!("marketplace {scope} failed: {} (status {:?})", error.code(), error.status),
    }
}

fn publisher_kind_name(kind: PublisherKind) -> &'static str {
    match kind {
        PublisherKind::Official => "official",
        PublisherKind::Unofficial => "unofficial",
        PublisherKind::Other => "other",
    }
}

fn pricing_name(pricing: Pricing) -> &'static str {
    match pricing {
        Pricing::Free => "free",
        Pricing::Paid => "paid",
        Pricing::Other => "other",
    }
}

fn entitlement_kind_name(kind: EntitlementKind) -> &'static str {
    match kind {
        EntitlementKind::Free => "free",
        EntitlementKind::Paid => "paid",
        EntitlementKind::Other => "other",
    }
}

fn entitlement_state_name(state: EntitlementState) -> &'static str {
    match state {
        EntitlementState::Granted => "granted",
        EntitlementState::Revoked => "revoked",
        EntitlementState::Expired => "expired",
        EntitlementState::Other => "other",
    }
}

fn application_status_name(status: ApplicationStatus) -> &'static str {
    match status {
        ApplicationStatus::Pending => "pending",
        ApplicationStatus::Approved => "approved",
        ApplicationStatus::Rejected => "rejected",
        ApplicationStatus::Other => "other",
    }
}

fn kyc_status_name(status: KycStatus) -> &'static str {
    match status {
        KycStatus::NotStarted => "none",
        KycStatus::Pending => "pending",
        KycStatus::Approved => "approved",
        KycStatus::Rejected => "rejected",
        KycStatus::Other => "other",
    }
}

fn payout_status_name(status: PayoutStatus) -> &'static str {
    match status {
        PayoutStatus::Accrued => "accrued",
        PayoutStatus::Approved => "approved",
        PayoutStatus::Paid => "paid",
        PayoutStatus::Held => "held",
        PayoutStatus::Reversed => "reversed",
        PayoutStatus::Other => "other",
    }
}

fn review_status(raw: &str) -> Option<String> {
    let raw = raw.trim();
    (!raw.is_empty()).then(|| raw.to_owned())
}

fn manifest_permissions(manifest: &serde_json::Value) -> Vec<String> {
    manifest
        .get("permissions")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn row_view(row: CatalogRow, review_status: Option<String>) -> MarketplaceRowView {
    let CatalogRow {
        id,
        skill_id,
        title,
        description,
        publisher,
        pricing,
        price_micro,
        currency,
        version,
        permissions,
        min_buddy_version,
        changelog,
        official,
    } = row;
    MarketplaceRowView {
        id,
        skill_id,
        title,
        description,
        publisher: PublisherView { id: publisher.id, display_name: publisher.display_name, kind: publisher_kind_name(publisher.kind) },
        pricing: pricing_name(pricing),
        price_micro,
        currency,
        version,
        permissions,
        min_buddy_version,
        changelog,
        official,
        review_status,
    }
}

fn version_view(version: VersionPublic) -> MarketplaceVersionView {
    MarketplaceVersionView {
        id: version.id,
        version: version.version,
        permissions: manifest_permissions(&version.manifest),
        review_status: review_status(&version.review_status),
        changelog: version.changelog,
        min_buddy_version: version.min_buddy_version,
        published_at: version.published_at,
        artifact_size: version.artifact_size,
    }
}

fn listing_view(detail: ListingDetail) -> MarketplaceListingView {
    let review = detail.versions.first().and_then(|version| review_status(&version.review_status));
    MarketplaceListingView { listing: row_view(detail.listing, review), versions: detail.versions.into_iter().map(version_view).collect() }
}

fn entitlement_view(entitlement: Entitlement) -> MarketplaceEntitlementView {
    MarketplaceEntitlementView {
        id: entitlement.id,
        listing_id: entitlement.listing_id,
        skill_id: entitlement.skill_id,
        title: entitlement.title,
        version: entitlement.version,
        kind: entitlement_kind_name(entitlement.kind),
        state: entitlement_state_name(entitlement.state),
        granted_at: entitlement.granted_at,
        expires_at: entitlement.expires_at,
    }
}

fn clean_filter(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn listing_uuid(text: &str) -> Result<uuid::Uuid, CmdError> {
    uuid::Uuid::parse_str(text.trim()).map_err(|_| CmdError::new("invalid_request"))
}

fn application_view(application: PublisherApplication) -> MarketplaceApplicationView {
    MarketplaceApplicationView {
        id: application.id,
        skill_id: application.skill_id,
        title: application.title,
        display_name: application.display_name,
        status: application_status_name(application.status),
        kyc_status: kyc_status_name(application.kyc_status),
        pricing: pricing_name(application.pricing),
        currency: application.currency,
        proposed_price_min_micro: application.proposed_price_min_micro,
        proposed_price_max_micro: application.proposed_price_max_micro,
        approved_price_min_micro: application.approved_price_min_micro,
        approved_price_max_micro: application.approved_price_max_micro,
        listing_id: application.listing_id,
        created_at: application.created_at,
        reviewed_at: application.reviewed_at,
        decision_reason: {
            let reason = application.decision_reason.trim();
            (!reason.is_empty()).then(|| reason.to_owned())
        },
    }
}

fn publisher_version_view(version: PublisherVersion) -> MarketplacePublisherVersionView {
    MarketplacePublisherVersionView {
        id: version.id,
        listing_id: version.listing_id,
        skill_id: version.skill_id,
        version: version.version,
        review_status: version.review_status,
        artifact_size: version.artifact_size,
        changelog: version.changelog,
        min_buddy_version: version.min_buddy_version,
        decision_reason: {
            let reason = version.decision_reason.trim();
            (!reason.is_empty()).then(|| reason.to_owned())
        },
        created_at: version.created_at,
        reviewed_at: version.reviewed_at,
        published_at: version.published_at,
        yanked_at: version.yanked_at,
    }
}

fn payout_view(payout: Payout) -> MarketplacePayoutView {
    MarketplacePayoutView {
        id: payout.id,
        sale_ref: payout.sale_ref,
        listing_id: payout.listing_id,
        skill_id: payout.skill_id,
        gross_micro: payout.gross_micro,
        vat_micro: payout.vat_micro,
        net_micro: payout.net_micro,
        cost_micro: payout.cost_micro,
        profit_micro: payout.profit_micro,
        share_bp: payout.share_bp,
        share_micro: payout.share_micro,
        platform_bp: payout.platform_bp,
        platform_micro: payout.platform_micro,
        withheld_micro: payout.withheld_micro,
        paid_micro: payout.paid_micro,
        offset_micro: payout.offset_micro,
        unpaid_micro: payout.unpaid_micro,
        withholding_tax_record_id: payout.withholding_tax_record_id,
        currency: payout.currency,
        status: payout_status_name(payout.status),
        created_at: payout.created_at,
        paid_at: payout.paid_at,
    }
}

fn earnings_view(earnings: Earnings) -> MarketplaceEarningsView {
    let Earnings { publisher, accrued_micro, withheld_micro, paid_micro, payouts } = earnings;
    MarketplaceEarningsView {
        publisher: publisher.map(|publisher| MarketplaceEarningsPublisherView {
            id: publisher.id,
            display_name: publisher.display_name,
            kind: publisher_kind_name(publisher.kind),
            kyc_status: kyc_status_name(publisher.kyc_status),
        }),
        accrued_micro,
        withheld_micro,
        paid_micro,
        payouts: payouts.into_iter().map(payout_view).collect(),
    }
}

fn clean_text(value: &str, max_chars: usize, single_line: bool) -> Result<String, CmdError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed.chars().any(|ch| ch == '\0' || (single_line && (ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))))
    {
        return Err(CmdError::new("invalid_request"));
    }
    Ok(trimmed.to_owned())
}

fn secret_key(key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase();
    matches!(
        key.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "api_key"
            | "apikey"
            | "key"
            | "secret"
            | "client_secret"
            | "password"
            | "credential"
            | "credentials"
            | "authorization"
            | "auth"
            | "bearer"
    ) || key.ends_with("_token")
        || key.ends_with("_secret")
        || key.ends_with("_key")
        || key.ends_with("_password")
}

fn manifest_has_secret(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, item)| secret_key(key) || manifest_has_secret(item)),
        serde_json::Value::Array(items) => items.iter().any(manifest_has_secret),
        _ => false,
    }
}

/// Validates the Publish form before anything is sent: non-empty bounded fields, a positive
/// integer micro-price range, a manifest object and no credential-looking key in it.
fn publisher_apply_request(input: PublishApplyInput) -> Result<PublisherApply, CmdError> {
    let display_name = clean_text(&input.display_name, 160, true)?;
    let title = clean_text(&input.title, 200, true)?;
    let description = clean_text(&input.description, 5000, false)?;
    let skill_id = clean_text(&input.skill_id, 128, true)?;
    let terms = clean_text(&input.terms, 1000, false)?;
    let pricing_text = input.pricing.trim().to_ascii_lowercase();
    let pricing = match pricing_text.as_str() {
        "" | "paid" => Pricing::Paid,
        "free" => Pricing::Free,
        _ => return Err(CmdError::new("invalid_request")),
    };
    match pricing {
        Pricing::Free if input.price_min_micro == 0 && input.price_max_micro == 0 => {}
        Pricing::Free => return Err(CmdError::new("invalid_request")),
        _ if input.price_min_micro > 0 && input.price_max_micro > 0 && input.price_min_micro <= input.price_max_micro => {}
        _ => return Err(CmdError::new("invalid_request")),
    }
    if !input.manifest.is_object() {
        return Err(CmdError::new("invalid_request"));
    }
    if manifest_has_secret(&input.manifest) {
        return Err(CmdError::new("secret"));
    }
    let currency = input.currency.trim();
    let currency = if currency.is_empty() { "EUR".to_owned() } else { currency.to_ascii_uppercase() };
    if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return Err(CmdError::new("invalid_request"));
    }
    Ok(PublisherApply {
        display_name,
        title,
        description,
        skill_id,
        pricing,
        price_min_micro: input.price_min_micro,
        price_max_micro: input.price_max_micro,
        currency,
        terms,
        manifest: input.manifest,
    })
}

fn publisher_error(error: &MarketplaceError) -> CmdError {
    if error.is_user_publishers_disabled() {
        return CmdError::new("user_publishers_disabled");
    }
    cmd_error(error)
}

pub(crate) async fn catalog_in(
    state: &AppState,
    buddy: Option<&str>,
    pricing: Option<&str>,
    publisher_kind: Option<&str>,
    q: Option<&str>,
) -> Result<Vec<MarketplaceRowView>, CmdError> {
    let buddy = buddy.map(str::trim).filter(|value| !value.is_empty());
    if let Some(buddy) = buddy
        && buddy != BUDDY_SLUG
    {
        return Err(CmdError::new("invalid_request"));
    }
    let (client, source) = client_for(state)?;
    let filter = CatalogFilter { pricing: clean_filter(pricing), publisher_kind: clean_filter(publisher_kind), q: clean_filter(q) };
    match client.catalog(&filter).await {
        Ok(rows) => {
            state.marketplace.record(&source, true, Ok(()));
            Ok(rows.into_iter().map(|row| row_view(row, None)).collect())
        }
        Err(error) => {
            state.marketplace.record(&source, true, Err(&error));
            log_failure("catalog", &error);
            Err(cmd_error(&error))
        }
    }
}

pub(crate) async fn listing_in(state: &AppState, listing_id: &str) -> Result<MarketplaceListingView, CmdError> {
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    match client.listing_detail(id).await {
        Ok(detail) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(listing_view(detail))
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("listing", &error);
            Err(cmd_error(&error))
        }
    }
}

pub(crate) async fn entitlements_in(state: &AppState) -> Result<Vec<MarketplaceEntitlementView>, CmdError> {
    let (client, source) = client_for(state)?;
    let account_id = state.session().map(|session| session.account_id);
    match client.entitlements().await {
        Ok(items) => {
            state.marketplace.record(&source, false, Ok(()));
            let views: Vec<MarketplaceEntitlementView> = items.into_iter().map(entitlement_view).collect();
            state.marketplace.entitlements_succeeded(&source, account_id.as_deref(), views.clone(), state.mono());
            Ok(views)
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            state.marketplace.entitlements_failed(&source, account_id.as_deref(), &error);
            log_failure("entitlements", &error);
            Err(cmd_error(&error))
        }
    }
}

/// Refreshes the marketplace entitlements after a paid skill checkout confirms. The payment
/// gateway's "paid" is not access: only this server read decides what the person owns, and a
/// failed read leaves the remembered state unknown.
pub(crate) async fn refresh_entitlements_after_payment(state: &AppState) {
    let Ok((client, source)) = client_for(state) else {
        return;
    };
    let account_id = state.session().map(|session| session.account_id);
    match client.entitlements().await {
        Ok(items) => {
            state.marketplace.record(&source, false, Ok(()));
            let views: Vec<MarketplaceEntitlementView> = items.into_iter().map(entitlement_view).collect();
            state.marketplace.entitlements_succeeded(&source, account_id.as_deref(), views, state.mono());
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            state.marketplace.entitlements_failed(&source, account_id.as_deref(), &error);
            log_failure("entitlements after payment", &error);
        }
    }
}

pub(crate) async fn grant_free_in(state: &AppState, listing_id: &str) -> Result<MarketplaceEntitlementView, CmdError> {
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    match client.grant_free_entitlement(id).await {
        Ok(entitlement) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(entitlement_view(entitlement))
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("free grant", &error);
            Err(cmd_error(&error))
        }
    }
}

pub(crate) async fn publish_apply_in(state: &AppState, input: PublishApplyInput) -> Result<MarketplaceApplicationView, CmdError> {
    let apply = publisher_apply_request(input)?;
    let (client, source) = client_for(state)?;
    match client.apply_publisher(&apply).await {
        Ok(application) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(application_view(application))
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("publish apply", &error);
            Err(publisher_error(&error))
        }
    }
}

fn publisher_version_request(input: PublishVersionInput) -> Result<(uuid::Uuid, PublisherVersionRequest), CmdError> {
    let listing_id = listing_uuid(&input.listing_id)?;
    let skill_id = clean_text(&input.skill_id, 128, true)?;
    if input.artifact.trim().is_empty() || input.artifact.chars().count() > 200_000 || input.artifact.contains('\0') {
        return Err(CmdError::new("invalid_request"));
    }
    let changelog = input.changelog.trim();
    if changelog.chars().count() > 1000 || changelog.chars().any(char::is_control) {
        return Err(CmdError::new("invalid_request"));
    }
    let min_buddy_version = input.min_buddy_version.trim();
    if min_buddy_version.chars().count() > 64 || min_buddy_version.chars().any(char::is_control) {
        return Err(CmdError::new("invalid_request"));
    }
    use base64::Engine as _;
    let request = PublisherVersionRequest {
        manifest: json!({"permissions": [], "entry": "main.js"}),
        artifact_base64: base64::engine::general_purpose::STANDARD.encode(input.artifact.as_bytes()),
        changelog: changelog.to_owned(),
        min_buddy_version: min_buddy_version.to_owned(),
        skill_id: Some(skill_id),
    };
    Ok((listing_id, request))
}

pub(crate) async fn publish_version_in(state: &AppState, input: PublishVersionInput) -> Result<MarketplacePublisherVersionView, CmdError> {
    let (listing_id, request) = publisher_version_request(input)?;
    let (client, source) = client_for(state)?;
    match client.submit_publisher_version(listing_id, &request).await {
        Ok(version) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(publisher_version_view(version))
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("publish version", &error);
            Err(publisher_error(&error))
        }
    }
}

pub(crate) async fn publisher_versions_in(state: &AppState, listing_id: &str) -> Result<Vec<MarketplacePublisherVersionView>, CmdError> {
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    match client.publisher_versions(id).await {
        Ok(items) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(items.into_iter().map(publisher_version_view).collect())
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("publisher versions", &error);
            Err(publisher_error(&error))
        }
    }
}

pub(crate) async fn publisher_applications_in(state: &AppState) -> Result<Vec<MarketplaceApplicationView>, CmdError> {
    let (client, source) = client_for(state)?;
    match client.publisher_applications().await {
        Ok(items) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(items.into_iter().map(application_view).collect())
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("publisher applications", &error);
            Err(publisher_error(&error))
        }
    }
}

pub(crate) async fn publisher_earnings_in(state: &AppState) -> Result<MarketplaceEarningsView, CmdError> {
    let (client, source) = client_for(state)?;
    match client.publisher_earnings().await {
        Ok(earnings) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(earnings_view(earnings))
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("publisher earnings", &error);
            Err(publisher_error(&error))
        }
    }
}

fn cache_dir(state: &AppState, listing_id: uuid::Uuid, version: u32) -> PathBuf {
    state.paths.marketplace_cache_dir().join(listing_id.to_string()).join(version.to_string())
}

fn prepared_view(
    listing_id: String,
    skill_id: String,
    version: u32,
    artifact_size: u64,
    artifact_hash: String,
    key_id: String,
) -> MarketplacePreparedView {
    MarketplacePreparedView {
        listing_id,
        skill_id,
        version,
        state: "encrypted_cached",
        verified: true,
        encrypted_only: true,
        artifact_size,
        artifact_hash,
        key_id,
    }
}

fn write_cache(
    state: &AppState,
    listing_id: uuid::Uuid,
    version: u32,
    metadata: &CacheMetadata,
    wrapped: &WrappedKey,
    blob: &[u8],
) -> Result<(), CmdError> {
    let root = state.paths.marketplace_dir();
    let cache = state.paths.marketplace_cache_dir();
    let listing_dir = cache.join(listing_id.to_string());
    let version_dir = listing_dir.join(version.to_string());
    for dir in [&root, &cache, &listing_dir, &version_dir] {
        ensure_private_dir(dir).map_err(|error| {
            warning!("marketplace cache folder failed: {error:#}");
            CmdError::new("cache_unavailable")
        })?;
    }
    let artifact_path = version_dir.join("artifact.bin");
    let key_path = version_dir.join("wrapped-key.json");
    let meta_path = version_dir.join("metadata.json");
    let outcome = (|| -> Result<(), CmdError> {
        write_private_atomically(&artifact_path, blob).map_err(|error| {
            warning!("marketplace cache write failed: {error:#}");
            CmdError::new("cache_unavailable")
        })?;
        let key_json = serde_json::to_vec_pretty(wrapped).map_err(|_| CmdError::new("cache_unavailable"))?;
        write_private_atomically(&key_path, &key_json).map_err(|error| {
            warning!("marketplace cache write failed: {error:#}");
            CmdError::new("cache_unavailable")
        })?;
        let meta_json = serde_json::to_vec_pretty(metadata).map_err(|_| CmdError::new("cache_unavailable"))?;
        write_private_atomically(&meta_path, &meta_json).map_err(|error| {
            warning!("marketplace cache write failed: {error:#}");
            CmdError::new("cache_unavailable")
        })?;
        Ok(())
    })();
    if outcome.is_err() {
        // Never leave a partial cache behind: remove any files this attempt wrote.
        for path in [&artifact_path, &key_path, &meta_path] {
            let _ = std::fs::remove_file(path);
        }
        let _ = std::fs::remove_dir(&version_dir);
    }
    outcome
}

fn read_cache_files(state: &AppState, listing_id: uuid::Uuid, version: u32) -> Result<Option<CachedFiles>, CmdError> {
    let dir = cache_dir(state, listing_id, version);
    let meta_path = dir.join("metadata.json");
    let meta_bytes = match std::fs::read(&meta_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(CmdError::new("cache_unavailable")),
    };
    let metadata: CacheMetadata = serde_json::from_slice(&meta_bytes).map_err(|_| CmdError::new("artifact_verification_failed"))?;
    if metadata.listing_id != listing_id.to_string() || metadata.version_metadata.version != version {
        return Ok(None);
    }
    let key_bytes = std::fs::read(dir.join("wrapped-key.json")).map_err(|_| CmdError::new("artifact_verification_failed"))?;
    let wrapped: WrappedKey = serde_json::from_slice(&key_bytes).map_err(|_| CmdError::new("artifact_verification_failed"))?;
    let artifact = std::fs::read(dir.join("artifact.bin")).map_err(|_| CmdError::new("artifact_verification_failed"))?;
    Ok(Some(CachedFiles { metadata, wrapped, artifact }))
}

/// Reads the encrypted cache only after the caller has confirmed the server's granted
/// entitlement. Expected metadata is compared when the fresh listing version is known; a
/// mismatch reads as no cache rather than trusting stale metadata. The cached bytes are
/// verified and decrypted in memory again, never written out in plaintext.
fn read_cached_view(
    state: &AppState,
    listing_id: uuid::Uuid,
    version: u32,
    expected: Option<(&VersionPublic, &str)>,
) -> Result<Option<MarketplacePreparedView>, CmdError> {
    let Some(cached) = read_cache_files(state, listing_id, version)? else {
        return Ok(None);
    };
    if let Some((version_public, skill_id)) = expected
        && (cached.metadata.version_metadata != *version_public || cached.metadata.skill_id != skill_id)
    {
        return Ok(None);
    }
    let account_id = state.session().map(|session| session.account_id);
    let Some(keypair) = state.marketplace.current_keypair(account_id.as_deref()) else {
        return Ok(None);
    };
    let skill_id = cached.metadata.skill_id.clone();
    verify_version(&cached.metadata.version_metadata, &skill_id, &cached.artifact).map_err(crypto_error)?;
    let plaintext = decrypt_version(
        &cached.metadata.version_metadata,
        &skill_id,
        &cached.artifact,
        &cached.wrapped,
        keypair.private_bytes(),
        keypair.public_bytes(),
    )
    .map_err(crypto_error)?;
    // The decrypted bytes exist only in memory to prove the cache still decrypts; drop zeroizes.
    drop(plaintext);
    let version_public = cached.metadata.version_metadata;
    Ok(Some(prepared_view(
        cached.metadata.listing_id,
        skill_id,
        version,
        cached.artifact.len() as u64,
        version_public.artifact_hash,
        version_public.encryption.key_id,
    )))
}

/// The server grants access per listing; its entitlement row may still name the version the
/// person first bought, while a newer published version is an explicit update on the same
/// listing. The server itself decides which versions are offered and refuses yanked ones.
async fn granted_entitlement(
    state: &AppState,
    client: &MarketplaceClient,
    source: &str,
    listing_id: uuid::Uuid,
    scope: &str,
) -> Result<Entitlement, CmdError> {
    let items = match client.entitlements().await {
        Ok(items) => {
            state.marketplace.record(source, false, Ok(()));
            items
        }
        Err(error) => {
            state.marketplace.record(source, false, Err(&error));
            log_failure(&format!("{scope} entitlements"), &error);
            return Err(prepare_error(&error));
        }
    };
    let granted = items
        .into_iter()
        .find(|entitlement| entitlement.state.is_granted() && uuid::Uuid::parse_str(entitlement.listing_id.trim()).ok() == Some(listing_id));
    granted.ok_or_else(|| {
        info!("marketplace {scope}: no granted entitlement for this listing");
        CmdError::new("entitlement_required")
    })
}

pub(crate) async fn prepare_in(state: &AppState, listing_id: &str, version: u32) -> Result<MarketplacePreparedView, CmdError> {
    if version == 0 {
        return Err(CmdError::new("invalid_request"));
    }
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    let entitlement = granted_entitlement(state, &client, &source, id, "prepare").await?;
    let entitlement_id = uuid::Uuid::parse_str(entitlement.id.trim()).map_err(|_| CmdError::new("invalid"))?;
    let detail = match client.listing_detail(id).await {
        Ok(detail) => {
            state.marketplace.record(&source, false, Ok(()));
            detail
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("prepare listing", &error);
            return Err(prepare_error(&error));
        }
    };
    let skill_id = detail.listing.skill_id.clone();
    let Some(version_public) = detail.versions.into_iter().find(|item| item.version == version) else {
        // A yanked version is no longer in the listing detail's published versions.
        info!("marketplace prepare: requested version is not offered");
        return Err(CmdError::new("not_found"));
    };
    // The cache is usable only after the server's granted entitlement and current version were
    // confirmed; a stale metadata copy falls through to a fresh fetch.
    if let Some(view) = read_cached_view(state, id, version, Some((&version_public, &skill_id)))? {
        return Ok(view);
    }
    let (keypair, device_id_text) = state.marketplace.ensure_device(state, &client, &source).await?;
    let device_id = uuid::Uuid::parse_str(device_id_text.trim()).map_err(|_| CmdError::new("invalid"))?;
    let wrapped = match client.wrapped_key(entitlement_id, version, device_id).await {
        Ok(wrapped) => {
            state.marketplace.record(&source, false, Ok(()));
            wrapped
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("prepare key", &error);
            return Err(prepare_error(&error));
        }
    };
    let blob = match client.artifact(id, version).await {
        Ok(blob) => {
            state.marketplace.record(&source, false, Ok(()));
            blob
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("prepare artifact", &error);
            return Err(prepare_error(&error));
        }
    };
    // Verify hash and signature before unwrapping; decrypt only in memory to prove the pipeline.
    verify_version(&version_public, &skill_id, &blob).map_err(crypto_error)?;
    let plaintext =
        decrypt_version(&version_public, &skill_id, &blob, &wrapped, keypair.private_bytes(), keypair.public_bytes()).map_err(crypto_error)?;
    drop(plaintext);
    let metadata = CacheMetadata {
        format: 1,
        listing_id: id.to_string(),
        skill_id: skill_id.clone(),
        entitlement_id: entitlement.id.clone(),
        device_id: device_id_text.clone(),
        cached_at: state.now_unix(),
        version_metadata: version_public.clone(),
    };
    write_cache(state, id, version, &metadata, &wrapped, &blob)?;
    Ok(prepared_view(id.to_string(), skill_id, version, blob.len() as u64, version_public.artifact_hash, version_public.encryption.key_id))
}

/// Reads the encrypted cache for a test or a later execution slice only while the server still
/// reports the listing's entitlement as granted.
#[cfg(test)]
async fn cache_read_in(state: &AppState, listing_id: &str, version: u32) -> Result<MarketplacePreparedView, CmdError> {
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    let _ = granted_entitlement(state, &client, &source, id, "cache").await?;
    read_cached_view(state, id, version, None)?.ok_or_else(|| CmdError::new("not_found"))
}

// ---------- T8.4 declarative execution ----------

type RunActionPolicy = (Option<&'static str>, bool, Vec<&'static str>);

fn artifact_error(error: ArtifactError) -> CmdError {
    // A stable code only: the artifact's text never reaches a log or a view.
    info!("marketplace artifact refused: {}", error.code());
    CmdError::new(error.code())
}

fn localized_view(text: &LocalizedText) -> MarketplaceLocalizedView {
    MarketplaceLocalizedView { en: text.en.clone(), fa: text.fa.clone() }
}

fn action_permissions(action: &ArtifactAction) -> Vec<String> {
    let mut permissions: Vec<String> = Vec::new();
    for step in &action.steps {
        if matches!(step, ArtifactStep::Wait { .. } | ArtifactStep::Done { .. }) {
            continue;
        }
        let required = step.required_permission();
        if !permissions.iter().any(|known| known == required) {
            permissions.push(required.to_owned());
        }
    }
    permissions
}

fn action_view(action: &ArtifactAction) -> MarketplaceRunActionView {
    let mut type_text = Vec::new();
    for (step, item) in action.steps.iter().enumerate() {
        if let ArtifactStep::TypeText { app, frame, role, name } = item {
            type_text.push(MarketplaceTypeTextFieldView { step, app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() });
        }
    }
    MarketplaceRunActionView {
        id: action.id.clone(),
        label: localized_view(&action.label),
        permissions: action_permissions(action),
        type_text,
        inputs: Vec::new(),
    }
}

fn run_plan_view(listing_id: uuid::Uuid, version: u32, skill_id: String, artifact: &DeclarativeArtifact) -> MarketplaceRunPlanView {
    MarketplaceRunPlanView {
        listing_id: listing_id.to_string(),
        version,
        skill_id,
        entry: artifact.entry.clone(),
        permissions: artifact.permissions.clone(),
        actions: artifact.actions.iter().map(action_view).collect(),
        executable: false,
        limits: None,
    }
}

fn executable_error(error: ExecutableError) -> CmdError {
    // Stable code only: never a manifest, container, component or raw parser text.
    let code = match error {
        ExecutableError::UnsupportedVersion => "manifest_version_unsupported",
        ExecutableError::UnsupportedRuntime => "runtime_unavailable",
        _ => "skill_invalid",
    };
    info!("marketplace executable artifact refused: {}", error.code());
    CmdError::new(code)
}

fn is_executable_manifest(manifest: &Value) -> bool {
    manifest.get("runtime").is_some() || manifest.get("manifest_version").and_then(Value::as_u64).is_some_and(|version| version != 1)
}

fn executable_plan_view(listing_id: uuid::Uuid, version: u32, skill_id: String, manifest: &ExecutableManifest) -> MarketplaceRunPlanView {
    let action_view = |action: &ExecutableAction| MarketplaceRunActionView {
        id: action.id.clone(),
        label: localized_view(&action.label),
        permissions: manifest.permissions.clone(),
        type_text: Vec::new(),
        inputs: action
            .inputs
            .iter()
            .map(|input| {
                let (kind, max_chars, values) = match &input.kind {
                    ExecutableInputKind::Text { max_chars } => ("text", Some(*max_chars), Vec::new()),
                    ExecutableInputKind::Choice { values } => ("choice", None, values.clone()),
                };
                MarketplaceRunInputView {
                    id: input.id.clone(),
                    label: localized_view(&input.label),
                    kind,
                    required: input.required,
                    max_chars,
                    values,
                }
            })
            .collect(),
    };
    MarketplaceRunPlanView {
        listing_id: listing_id.to_string(),
        version,
        skill_id,
        entry: manifest.entry.clone(),
        permissions: manifest.permissions.clone(),
        actions: manifest.actions.iter().map(action_view).collect(),
        executable: true,
        limits: Some(MarketplaceExecutableLimitsView {
            timeout_ms: manifest.limits.timeout_ms,
            memory_mib: manifest.limits.memory_mib,
            output_bytes: manifest.limits.output_bytes,
        }),
    }
}

fn merge_sensitivity(current: Sensitivity, next: Sensitivity) -> Sensitivity {
    match (current, next) {
        (Sensitivity::Blocked, _) | (_, Sensitivity::Blocked) => Sensitivity::Blocked,
        (Sensitivity::Risky, _) | (_, Sensitivity::Risky) => Sensitivity::Risky,
        _ => Sensitivity::Normal,
    }
}

/// The existing desktop safety classifier plus destructive words that always need a fresh
/// answer even when the target's app name looks ordinary.
fn target_sensitivity(app: &str, title: &str) -> Sensitivity {
    let classified = plan::classify_target(app, title);
    if classified != Sensitivity::Normal {
        return classified;
    }
    let text = format!("{} {}", app.to_lowercase(), title.to_lowercase());
    const DESTRUCTIVE: [&str; 12] = [
        "delete",
        "erase",
        "wipe",
        "format disk",
        "factory reset",
        "uninstall",
        "shutdown",
        "power off",
        "remove account",
        "destroy",
        "clear all",
        "send money",
    ];
    if DESTRUCTIVE.iter().any(|word| text.contains(word)) { Sensitivity::Risky } else { Sensitivity::Normal }
}

fn workflow_sensitivity(workflow: &buddy_core::workflow::Workflow) -> Sensitivity {
    use buddy_core::workflow::WorkflowStep;
    let mut combined = Sensitivity::Normal;
    for step in &workflow.steps {
        let (app, title) = match step {
            WorkflowStep::OpenApp { app } | WorkflowStep::Manual { app, .. } => (app.as_str(), ""),
            WorkflowStep::Activate { app, frame, name, .. } | WorkflowStep::TypeText { app, frame, name, .. } => {
                (app.as_str(), if frame.is_empty() { name.as_str() } else { frame.as_str() })
            }
        };
        combined = merge_sensitivity(combined, target_sensitivity(app, title));
        // The name may carry the sensitive word while the frame is ordinary.
        if let WorkflowStep::Activate { app, name, .. } | WorkflowStep::TypeText { app, name, .. } = step {
            combined = merge_sensitivity(combined, target_sensitivity(app, name));
        }
    }
    combined
}

fn add_reason(reasons: &mut Vec<&'static str>, reason: &'static str) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn evaluate_action(
    state: &AppState,
    artifact: &DeclarativeArtifact,
    action: &ArtifactAction,
    permissions: &crate::skills::Permissions,
) -> RunActionPolicy {
    let mut denied: Option<&'static str> = None;
    let mut requires_approval = false;
    let mut reasons: Vec<&'static str> = Vec::new();

    // The file permissions have no executable step in version 1. If a manifest declares
    // them, the person is asked before any run; without an approved folder there is nowhere
    // inside the folder boundary to stay.
    for permission in &artifact.permissions {
        if permission == "files.read" || permission == "files.write" {
            requires_approval = true;
            add_reason(&mut reasons, if permissions.folders.is_empty() { "outside_folders" } else { "files_permission" });
        }
    }

    let deny = |code: &'static str, denied: &mut Option<&'static str>| {
        if denied.is_none() {
            *denied = Some(code);
        }
    };

    for step in &action.steps {
        match step {
            ArtifactStep::OpenApp { app } => {
                match target_sensitivity(app, "") {
                    Sensitivity::Blocked => deny("blocked_target", &mut denied),
                    Sensitivity::Risky => {
                        requires_approval = true;
                        add_reason(&mut reasons, "sensitive_target");
                    }
                    Sensitivity::Normal => {}
                }
                match permissions.policy("open_app") {
                    Policy::Deny => deny("denied", &mut denied),
                    Policy::Ask => {
                        requires_approval = true;
                        add_reason(&mut reasons, "policy_ask");
                    }
                    Policy::Allow => {}
                }
            }
            ArtifactStep::Notify { .. } | ArtifactStep::Wait { .. } | ArtifactStep::Done { .. } => {}
            ArtifactStep::ActivateControl { app, frame, role, name } | ArtifactStep::TypeText { app, frame, role, name } => {
                let target = ControlTarget { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() };
                if accessibility::is_password_role(role) {
                    deny("blocked_target", &mut denied);
                } else if accessibility::validate_target(&target, matches!(step, ArtifactStep::TypeText { .. })).is_err() {
                    deny("invalid_request", &mut denied);
                }
                let title = format!("{frame} {name}");
                match target_sensitivity(app, &title) {
                    Sensitivity::Blocked => deny("blocked_target", &mut denied),
                    Sensitivity::Risky => {
                        requires_approval = true;
                        add_reason(&mut reasons, "sensitive_target");
                    }
                    Sensitivity::Normal => {}
                }
                match permissions.policy("replay_workflow") {
                    Policy::Deny => deny("denied", &mut denied),
                    Policy::Ask => {
                        requires_approval = true;
                        add_reason(&mut reasons, "policy_ask");
                    }
                    Policy::Allow => {}
                }
            }
            ArtifactStep::RunWorkflow { name } => {
                let workflow = state.life.workflows().into_iter().find(|workflow| workflow.name.eq_ignore_ascii_case(name));
                let Some(workflow) = workflow else {
                    deny("unknown_workflow", &mut denied);
                    continue;
                };
                match workflow_sensitivity(&workflow) {
                    Sensitivity::Blocked => deny("blocked_target", &mut denied),
                    Sensitivity::Risky => {
                        requires_approval = true;
                        add_reason(&mut reasons, "sensitive_target");
                    }
                    Sensitivity::Normal => {}
                }
                match permissions.policy("replay_workflow") {
                    Policy::Deny => deny("denied", &mut denied),
                    Policy::Ask => {
                        requires_approval = true;
                        add_reason(&mut reasons, "policy_ask");
                    }
                    Policy::Allow => {}
                }
            }
        }
    }
    (denied, requires_approval, reasons)
}

fn clean_run_values(action: &ArtifactAction, values: &BTreeMap<String, String>) -> Result<BTreeMap<usize, String>, CmdError> {
    let mut parsed: BTreeMap<usize, String> = BTreeMap::new();
    for (key, value) in values {
        let index: usize = key.parse().map_err(|_| CmdError::new("invalid_request"))?;
        if key != &index.to_string() {
            return Err(CmdError::new("invalid_request"));
        }
        let Some(step) = action.steps.get(index) else {
            return Err(CmdError::new("invalid_request"));
        };
        if !matches!(step, ArtifactStep::TypeText { .. }) || parsed.contains_key(&index) {
            return Err(CmdError::new("invalid_request"));
        }
        if value.is_empty() || value.chars().count() > MAX_TEXT_CHARS || value.contains('\0') {
            return Err(CmdError::new("type_text_value_required"));
        }
        parsed.insert(index, value.clone());
    }
    for (index, step) in action.steps.iter().enumerate() {
        if matches!(step, ArtifactStep::TypeText { .. }) && !parsed.contains_key(&index) {
            return Err(CmdError::new("type_text_value_required"));
        }
    }
    Ok(parsed)
}

/// A non-reversible binding for an approval: the exact typed values must be resubmitted on
/// confirmation, while neither the pending approval nor any view stores them.
fn values_fingerprint(values: &BTreeMap<usize, String>) -> String {
    let mut hasher = Sha256::new();
    for (index, value) in values {
        hasher.update(index.to_string().as_bytes());
        hasher.update([0]);
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

enum LoadedArtifact {
    Declarative { listing_id: uuid::Uuid, version_public: VersionPublic, skill_id: String, artifact: DeclarativeArtifact },
    Executable { listing_id: uuid::Uuid, version_public: VersionPublic, skill_id: String, container: ExecutableContainer },
}

/// Fresh server entitlement and current published version first, then the verified encrypted
/// cache decrypted in memory and parsed. A revoked entitlement, yanked version or tampered
/// cache refuses before any plaintext is exposed.
async fn load_verified_artifact(state: &AppState, listing_id: &str, version: u32, scope: &str) -> Result<LoadedArtifact, CmdError> {
    if version == 0 {
        return Err(CmdError::new("invalid_request"));
    }
    let id = listing_uuid(listing_id)?;
    let (client, source) = client_for(state)?;
    let _entitlement = granted_entitlement(state, &client, &source, id, scope).await?;
    let detail = match client.listing_detail(id).await {
        Ok(detail) => {
            state.marketplace.record(&source, false, Ok(()));
            detail
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure(&format!("{scope} listing"), &error);
            return Err(prepare_error(&error));
        }
    };
    let skill_id = detail.listing.skill_id.clone();
    let Some(version_public) = detail.versions.into_iter().find(|item| item.version == version) else {
        info!("marketplace {scope}: requested version is not offered");
        return Err(CmdError::new("not_found"));
    };
    let Some(cached) = read_cache_files(state, id, version)? else {
        return Err(CmdError::new("not_prepared"));
    };
    if cached.metadata.listing_id != id.to_string() || cached.metadata.skill_id != skill_id || cached.metadata.version_metadata != version_public {
        return Err(CmdError::new("not_prepared"));
    }
    let account_id = state.session().map(|session| session.account_id);
    let Some(keypair) = state.marketplace.current_keypair(account_id.as_deref()) else {
        return Err(CmdError::new("device_unavailable"));
    };
    verify_version(&version_public, &skill_id, &cached.artifact).map_err(crypto_error)?;
    let plaintext = decrypt_version(&version_public, &skill_id, &cached.artifact, &cached.wrapped, keypair.private_bytes(), keypair.public_bytes())
        .map_err(crypto_error)?;
    if is_executable_manifest(&version_public.manifest) {
        // Validate the signed listing manifest, the container header equality and the exact
        // component hash/size before any execution. The component bytes are zeroized on drop.
        let listing = parse_executable_manifest_value(&version_public.manifest).map_err(executable_error)?;
        listing.validate_for_listing(&version_public.manifest, &skill_id).map_err(executable_error)?;
        let container = parse_executable_container(plaintext.as_bytes(), &version_public.manifest, &skill_id).map_err(executable_error)?;
        container.manifest.validate_for_listing(&version_public.manifest, &skill_id).map_err(executable_error)?;
        drop(plaintext);
        return Ok(LoadedArtifact::Executable { listing_id: id, version_public, skill_id, container });
    }
    let artifact = parse_artifact(plaintext.as_bytes()).map_err(artifact_error)?;
    // Drop zeroizes the plaintext bytes; parsed strings stay only for this call.
    drop(plaintext);
    artifact.validate_for_listing(&version_public.manifest, &skill_id).map_err(artifact_error)?;
    Ok(LoadedArtifact::Declarative { listing_id: id, version_public, skill_id, artifact })
}

async fn execute_action(
    state: &Arc<AppState>,
    listing_id: uuid::Uuid,
    version: u32,
    action: &ArtifactAction,
    values: &BTreeMap<usize, String>,
) -> MarketplaceRunResultView {
    let mut steps = Vec::new();
    let mut notices = Vec::new();
    let mut done = None;
    let mut overall_ok = true;
    let mut overall_code = "run_done".to_string();

    for (index, step) in action.steps.iter().enumerate() {
        let kind = step.kind();
        let outcome: Result<Option<LocalizedText>, String> = match step {
            ArtifactStep::OpenApp { app } => match state.workflows.launch(app) {
                Ok(()) => Ok(None),
                Err(code) if code == "not_an_application" => Err("not_an_application".into()),
                Err(_) => Err("open_failed".into()),
            },
            ArtifactStep::Notify { text } => {
                notices.push(localized_view(text));
                Ok(None)
            }
            ArtifactStep::ActivateControl { app, frame, role, name } => {
                let target = ControlTarget { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() };
                if let Err(code) = accessibility::validate_target(&target, false) {
                    Err(code.to_string())
                } else {
                    crate::workflows::run_accessible(state, &target, None).await.map(|_| None).map_err(str::to_string)
                }
            }
            ArtifactStep::TypeText { app, frame, role, name } => {
                let target = ControlTarget { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() };
                if let Err(code) = accessibility::validate_target(&target, true) {
                    Err(code.to_string())
                } else {
                    match values.get(&index) {
                        None => Err("type_text_value_required".into()),
                        Some(text) => crate::workflows::run_accessible(state, &target, Some(text)).await.map(|_| None).map_err(str::to_string),
                    }
                }
            }
            ArtifactStep::RunWorkflow { name } => {
                let workflow = state.life.workflows().into_iter().find(|workflow| workflow.name.eq_ignore_ascii_case(name));
                match workflow {
                    None => Err("unknown_workflow".into()),
                    Some(workflow) => crate::workflows::start_replay_for_skill(state, workflow.id).map(|_| None).map_err(str::to_string),
                }
            }
            ArtifactStep::Wait { ms } => {
                if *ms > 0 {
                    tokio::time::sleep(Duration::from_millis(*ms)).await;
                }
                Ok(None)
            }
            ArtifactStep::Done { text } => Ok(text.clone()),
        };
        match outcome {
            Ok(done_text) => {
                steps.push(MarketplaceRunStepView { index, kind, ok: true, code: None });
                if let Some(text) = done_text {
                    done = Some(localized_view(&text));
                    break;
                }
            }
            Err(code) => {
                steps.push(MarketplaceRunStepView { index, kind, ok: false, code: Some(code.clone()) });
                overall_ok = false;
                overall_code = code;
                break;
            }
        }
    }
    MarketplaceRunResultView {
        listing_id: listing_id.to_string(),
        version,
        action_id: action.id.clone(),
        ok: overall_ok,
        code: overall_code,
        steps,
        notices,
        done,
        data: None,
    }
}

pub(crate) async fn run_plan_in(state: &AppState, listing_id: &str, version: u32) -> Result<MarketplaceRunPlanView, CmdError> {
    match load_verified_artifact(state, listing_id, version, "run plan").await? {
        LoadedArtifact::Declarative { listing_id, version_public, skill_id, artifact } => {
            Ok(run_plan_view(listing_id, version_public.version, skill_id, &artifact))
        }
        LoadedArtifact::Executable { listing_id, version_public, skill_id, container } => {
            Ok(executable_plan_view(listing_id, version_public.version, skill_id, &container.manifest))
        }
    }
}

async fn run_declarative_in(
    state: &Arc<AppState>,
    listing_id: uuid::Uuid,
    version_public: VersionPublic,
    artifact: DeclarativeArtifact,
    action_id: &str,
    values: BTreeMap<String, String>,
    confirmed: bool,
) -> Result<MarketplaceRunOutcome, CmdError> {
    let version = version_public.version;
    let action = artifact.action(action_id).cloned().ok_or_else(|| CmdError::new("unknown_action"))?;
    let values = clean_run_values(&action, &values)?;
    let permissions = state.life.permissions();
    let (denied, requires_approval, reasons) = evaluate_action(state, &artifact, &action, &permissions);
    let approval_arguments = json!({
        "listing_id": listing_id.to_string(),
        "version": version,
        "action_id": action.id,
        "artifact_hash": version_public.artifact_hash,
        "values_fingerprint": values_fingerprint(&values),
    });
    if let Some(code) = denied {
        if confirmed {
            let _ = state.skills.take_pending("marketplace_run", &approval_arguments);
        }
        return Err(CmdError::new(code));
    }
    if confirmed {
        if requires_approval && state.skills.take_pending("marketplace_run", &approval_arguments).is_err() {
            return Err(CmdError::new("no_pending_approval"));
        }
        if !requires_approval {
            // Consume an older approval for the same action if one is still live.
            let _ = state.skills.take_pending("marketplace_run", &approval_arguments);
        }
        let result = execute_action(state, listing_id, version, &action, &values).await;
        return Ok(MarketplaceRunOutcome::Done { result });
    }
    if requires_approval {
        let _ = state.skills.offer_pending("marketplace_run", &approval_arguments);
        let details = MarketplaceRunApprovalView {
            listing_id: listing_id.to_string(),
            version,
            action_id: action.id.clone(),
            label: localized_view(&action.label),
            permissions: action_permissions(&action),
            reasons,
        };
        return Ok(MarketplaceRunOutcome::NeedsApproval {
            skill: "marketplace_run".into(),
            arguments: approval_arguments,
            code: "would_marketplace_run".into(),
            details,
            can_remember: false,
        });
    }
    let result = execute_action(state, listing_id, version, &action, &values).await;
    Ok(MarketplaceRunOutcome::Done { result })
}

pub(crate) async fn run_in(
    state: &Arc<AppState>,
    listing_id: &str,
    version: u32,
    action_id: &str,
    values: BTreeMap<String, String>,
    confirmed: bool,
) -> Result<MarketplaceRunOutcome, CmdError> {
    let action_id = action_id.trim();
    if action_id.is_empty() {
        return Err(CmdError::new("invalid_request"));
    }
    match load_verified_artifact(state, listing_id, version, "run").await? {
        LoadedArtifact::Declarative { listing_id, version_public, artifact, .. } => {
            run_declarative_in(state, listing_id, version_public, artifact, action_id, values, confirmed).await
        }
        LoadedArtifact::Executable { listing_id, version_public, skill_id, container } => {
            run_executable_in(state, listing_id, version_public, skill_id, container, action_id, values, confirmed).await
        }
    }
}

// ---------- executable version-2 execution ----------

fn local_policy_for_permission(permission: &str, permissions: &crate::skills::Permissions) -> Policy {
    match permission {
        "apps.open" => permissions.policy("open_app"),
        "notify" | "files.write" => permissions.policy("make_note"),
        "accessibility.activate" | "accessibility.type" | "workflows.run" => permissions.policy("replay_workflow"),
        "files.read" => permissions.policy("read_file"),
        _ => Policy::Deny,
    }
}

fn build_executable_policy(manifest_permissions: &[String], permissions: &crate::skills::Permissions) -> Result<CapabilityPolicy, CmdError> {
    let mut policy = CapabilityPolicy::deny_all();
    for permission in manifest_permissions {
        let decision = match local_policy_for_permission(permission, permissions) {
            Policy::Deny => return Err(CmdError::new("denied")),
            Policy::Ask => PermissionDecision::Ask,
            Policy::Allow => PermissionDecision::Allow,
        };
        policy = policy.with(permission.clone(), decision);
    }
    Ok(policy)
}

fn executable_approval_reasons(manifest_permissions: &[String], permissions: &crate::skills::Permissions) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    add_reason(&mut reasons, "executable_run");
    for permission in manifest_permissions {
        if local_policy_for_permission(permission, permissions) == Policy::Ask {
            add_reason(&mut reasons, "policy_ask");
        }
        if permission.starts_with("files.") {
            add_reason(&mut reasons, "files_permission");
            if permissions.folders.is_empty() {
                add_reason(&mut reasons, "outside_folders");
            }
        }
    }
    reasons
}

fn clean_executable_values(action: &ExecutableAction, values: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, CmdError> {
    let mut parsed = BTreeMap::new();
    for (key, value) in values {
        let Some(input) = action.inputs.iter().find(|input| &input.id == key) else {
            return Err(CmdError::new("invalid_request"));
        };
        match &input.kind {
            ExecutableInputKind::Text { max_chars } => {
                if value.chars().count() > *max_chars as usize || value.contains('\0') {
                    return Err(CmdError::new("invalid_request"));
                }
            }
            ExecutableInputKind::Choice { values } => {
                if !value.is_empty() && !values.iter().any(|allowed| allowed == value) {
                    return Err(CmdError::new("invalid_request"));
                }
            }
        }
        if input.required && value.trim().is_empty() {
            return Err(CmdError::new("type_text_value_required"));
        }
        parsed.insert(key.clone(), value.clone());
    }
    for input in &action.inputs {
        if input.required && !parsed.contains_key(&input.id) {
            return Err(CmdError::new("type_text_value_required"));
        }
    }
    Ok(parsed)
}

/// A non-reversible binding for an executable approval: the exact Run-form values must be
/// resubmitted on confirmation, while neither the pending approval nor any view stores them.
fn executable_values_fingerprint(values: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (key, value) in values {
        hasher.update(key.as_bytes());
        hasher.update([0]);
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn executable_input_json(action_id: &str, values: &BTreeMap<String, String>) -> Result<String, CmdError> {
    let inputs: serde_json::Map<String, Value> = values.iter().map(|(key, value)| (key.clone(), Value::String(value.clone()))).collect();
    let text = serde_json::to_string(&json!({ "action": action_id, "inputs": inputs })).map_err(|_| CmdError::new("invalid_request"))?;
    if text.len() > skill_runtime::MAX_INPUT_JSON_BYTES {
        return Err(CmdError::new("input_too_large"));
    }
    Ok(text)
}

struct ExecutableHost {
    state: Arc<AppState>,
    handle: tokio::runtime::Handle,
    values: BTreeMap<String, String>,
    notices: Arc<Mutex<Vec<String>>>,
}

impl ExecutableHost {
    fn ensure_permission(&self, permission: &str) -> Result<(), HostError> {
        let permissions = self.state.life.permissions();
        if local_policy_for_permission(permission, &permissions) == Policy::Deny {
            return Err(HostError::fatal("permission_denied"));
        }
        Ok(())
    }

    fn accessibility_target(&self, target: &SkillControlTarget, text: Option<String>, typing: bool) -> Result<(), HostError> {
        let converted = ControlTarget { app: target.app.clone(), frame: target.frame.clone(), role: target.role.clone(), name: target.name.clone() };
        if accessibility::is_password_role(&converted.role) {
            return Err(HostError::fatal("blocked_target"));
        }
        if let Err(code) = accessibility::validate_target(&converted, typing) {
            return Err(HostError::fatal(code));
        }
        let title = format!("{} {}", converted.frame, converted.name);
        match target_sensitivity(&converted.app, &title) {
            Sensitivity::Blocked => return Err(HostError::fatal("blocked_target")),
            Sensitivity::Risky => return Err(HostError::fatal("sensitive_target")),
            Sensitivity::Normal => {}
        }
        match self.handle.block_on(crate::workflows::run_accessible(&self.state, &converted, text.as_deref())) {
            Ok(()) => Ok(()),
            Err(code) => Err(HostError::fatal(code)),
        }
    }
}

impl SkillHost for ExecutableHost {
    fn notify(&mut self, message: &str) -> Result<(), HostError> {
        self.ensure_permission("notify")?;
        let plain = sanitize_text(message);
        self.notices.lock().unwrap_or_else(|p| p.into_inner()).push(plain);
        Ok(())
    }

    fn open_app(&mut self, app: &str) -> Result<(), HostError> {
        self.ensure_permission("apps.open")?;
        match target_sensitivity(app, "") {
            Sensitivity::Blocked => return Err(HostError::fatal("blocked_target")),
            Sensitivity::Risky => return Err(HostError::fatal("sensitive_target")),
            Sensitivity::Normal => {}
        }
        match self.state.workflows.launch(app) {
            Ok(()) => Ok(()),
            Err(code) if code == "not_an_application" => Err(HostError::fatal("not_an_application")),
            Err(_) => Err(HostError::fatal("open_failed")),
        }
    }

    fn activate_control(&mut self, target: &SkillControlTarget) -> Result<(), HostError> {
        self.ensure_permission("accessibility.activate")?;
        self.accessibility_target(target, None, false)
    }

    fn type_text(&mut self, target: &SkillControlTarget, field_id: &str) -> Result<(), HostError> {
        self.ensure_permission("accessibility.type")?;
        let Some(value) = self.values.get(field_id) else {
            return Err(HostError::fatal("type_text_value_required"));
        };
        if value.trim().is_empty() {
            return Err(HostError::fatal("type_text_value_required"));
        }
        self.accessibility_target(target, Some(value.clone()), true)
    }

    fn run_workflow(&mut self, name: &str) -> Result<(), HostError> {
        self.ensure_permission("workflows.run")?;
        let workflow = self.state.life.workflows().into_iter().find(|workflow| workflow.name.eq_ignore_ascii_case(name));
        let Some(workflow) = workflow else {
            return Err(HostError::fatal("unknown_workflow"));
        };
        match workflow_sensitivity(&workflow) {
            Sensitivity::Blocked => return Err(HostError::fatal("blocked_target")),
            Sensitivity::Risky => return Err(HostError::fatal("sensitive_target")),
            Sensitivity::Normal => {}
        }
        crate::workflows::start_replay_for_skill(&self.state, workflow.id).map(|_| ()).map_err(HostError::fatal)
    }

    fn read_file(&mut self, path: &str) -> Result<ReadFileResult, HostError> {
        self.ensure_permission("files.read")?;
        let permissions = self.state.life.permissions();
        let real = permissions.within(Path::new(path)).map_err(|failure| match failure.code {
            "outside_folders" => HostError::fatal("outside_folders"),
            _ => HostError::fatal("not_found"),
        })?;
        let metadata = std::fs::metadata(&real).map_err(|_| HostError::fatal("not_found"))?;
        if !metadata.is_file() {
            return Err(HostError::fatal("not_found"));
        }
        if metadata.len() > skill_runtime::MAX_READ_FILE_BYTES as u64 {
            return Err(HostError::fatal("call_limit"));
        }
        let bytes = std::fs::read(&real).map_err(|_| HostError::fatal("not_found"))?;
        if bytes.len() > skill_runtime::MAX_READ_FILE_BYTES {
            return Err(HostError::fatal("call_limit"));
        }
        let contents = String::from_utf8(bytes).map_err(|_| HostError::fatal("not_a_text_file"))?;
        Ok(ReadFileResult { path: path.to_owned(), contents })
    }

    fn write_file(&mut self, _path: &str, _contents: &str) -> Result<(), HostError> {
        self.ensure_permission("files.write")?;
        // Phase 4 has no mid-run fresh approval channel, so a write always refuses closed.
        Err(HostError::fatal("approval_required"))
    }
}

fn stable_runtime_code(raw: &str) -> String {
    let code = raw.trim();
    if !code.is_empty()
        && code.len() <= 64
        && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-')
    {
        code.to_owned()
    } else {
        "skill_crashed".to_owned()
    }
}

#[allow(clippy::too_many_arguments)]
fn journal_executable_run(
    state: &AppState,
    skill_id: &str,
    version: u32,
    action_id: &str,
    ok: bool,
    code: &str,
    duration_ms: u64,
    audit: Option<&skill_runtime::RunAudit>,
) {
    let data = json!({
        "skill_id": skill_id,
        "version": version,
        "action_id": action_id,
        "ok": ok,
        "code": code,
        "duration_ms": duration_ms,
        "host_calls": audit.map(|audit| audit.host_calls).unwrap_or(0),
        "notify_count": audit.map(|audit| audit.notify_count).unwrap_or(0),
        "read_bytes": audit.map(|audit| audit.read_bytes).unwrap_or(0),
        "write_bytes": audit.map(|audit| audit.write_bytes).unwrap_or(0),
        "output_bytes": audit.map(|audit| audit.output_bytes).unwrap_or(0),
    });
    state.life.journal("marketplace_skill_ran", &data);
}

struct ActiveExecutableRun {
    state: Arc<AppState>,
}

impl Drop for ActiveExecutableRun {
    fn drop(&mut self) {
        self.state.marketplace.clear_executable_run();
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_executable_in(
    state: &Arc<AppState>,
    listing_id: uuid::Uuid,
    version_public: VersionPublic,
    skill_id: String,
    container: ExecutableContainer,
    action_id: &str,
    values: BTreeMap<String, String>,
    confirmed: bool,
) -> Result<MarketplaceRunOutcome, CmdError> {
    let version = version_public.version;
    let action = container.manifest.actions.iter().find(|action| action.id == action_id).cloned().ok_or_else(|| CmdError::new("unknown_action"))?;
    let manifest_permissions = container.manifest.permissions.clone();
    let values = clean_executable_values(&action, &values)?;
    let permissions = state.life.permissions();
    let approval_arguments = json!({
        "listing_id": listing_id.to_string(),
        "version": version,
        "action_id": action.id,
        "artifact_hash": version_public.artifact_hash,
        "values_fingerprint": executable_values_fingerprint(&values),
        "runtime": "wasm-component",
    });
    let policy = match build_executable_policy(&manifest_permissions, &permissions) {
        Ok(policy) => policy,
        Err(error) => {
            if confirmed {
                let _ = state.skills.take_pending("marketplace_run", &approval_arguments);
            }
            return Err(error);
        }
    };
    let reasons = executable_approval_reasons(&manifest_permissions, &permissions);
    if !confirmed {
        let _ = state.skills.offer_pending("marketplace_run", &approval_arguments);
        let details = MarketplaceRunApprovalView {
            listing_id: listing_id.to_string(),
            version,
            action_id: action.id.clone(),
            label: localized_view(&action.label),
            permissions: manifest_permissions,
            reasons,
        };
        return Ok(MarketplaceRunOutcome::NeedsApproval {
            skill: "marketplace_run".into(),
            arguments: approval_arguments,
            code: "would_marketplace_run".into(),
            details,
            can_remember: false,
        });
    }
    if state.skills.take_pending("marketplace_run", &approval_arguments).is_err() {
        return Err(CmdError::new("no_pending_approval"));
    }
    let input_json = executable_input_json(&action.id, &values)?;
    let token = state.marketplace.begin_executable_run()?;
    let _active = ActiveExecutableRun { state: Arc::clone(state) };
    let runtime = state.marketplace.executable_runtime()?;
    let handle = tokio::runtime::Handle::current();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let notices_view = Arc::clone(&notices);
    let host = ExecutableHost { state: Arc::clone(state), handle, values, notices };
    let started = Instant::now();
    let run_result = tokio::task::spawn_blocking(move || {
        let request = RunRequest::new(&container.manifest, container.component_bytes(), &policy, &input_json, &token);
        runtime.run(&request, host)
    })
    .await;
    let notice_views: Vec<MarketplaceLocalizedView> = notices_view
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|text| MarketplaceLocalizedView { en: text.clone(), fa: text.clone() })
        .collect();
    let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let result = match run_result {
        Ok(Ok(outcome)) => {
            let ok = outcome.result.ok;
            let code = if ok {
                "run_done".to_owned()
            } else {
                outcome.result.code.as_deref().map(stable_runtime_code).unwrap_or_else(|| "skill_failed".to_owned())
            };
            let done = outcome
                .result
                .message
                .as_ref()
                .map(|message| MarketplaceLocalizedView { en: sanitize_text(&message.en), fa: sanitize_text(&message.fa) });
            let data = outcome.result.data.as_deref().map(sanitize_text);
            journal_executable_run(state, &skill_id, version, &action.id, ok, &code, duration_ms, Some(&outcome.audit));
            MarketplaceRunResultView {
                listing_id: listing_id.to_string(),
                version,
                action_id: action.id.clone(),
                ok,
                code,
                steps: Vec::new(),
                notices: notice_views,
                done,
                data,
            }
        }
        Ok(Err(error)) => {
            let code = stable_runtime_code(error.code());
            journal_executable_run(state, &skill_id, version, &action.id, false, &code, duration_ms, None);
            MarketplaceRunResultView {
                listing_id: listing_id.to_string(),
                version,
                action_id: action.id.clone(),
                ok: false,
                code,
                steps: Vec::new(),
                notices: notice_views,
                done: None,
                data: None,
            }
        }
        Err(_) => {
            let code = "skill_crashed".to_owned();
            journal_executable_run(state, &skill_id, version, &action.id, false, &code, duration_ms, None);
            MarketplaceRunResultView {
                listing_id: listing_id.to_string(),
                version,
                action_id: action.id.clone(),
                ok: false,
                code,
                steps: Vec::new(),
                notices: notice_views,
                done: None,
                data: None,
            }
        }
    };
    Ok(MarketplaceRunOutcome::Done { result })
}

pub(crate) fn stop_executable_in(state: &AppState) -> bool {
    state.marketplace.stop_executable_run()
}

#[tauri::command]
pub fn marketplace_state(state: State<'_, Arc<AppState>>) -> MarketplaceStateView {
    state_view(&state)
}

#[tauri::command]
pub async fn marketplace_catalog(
    state: State<'_, Arc<AppState>>,
    buddy: Option<String>,
    pricing: Option<String>,
    publisher_kind: Option<String>,
    q: Option<String>,
) -> Result<Vec<MarketplaceRowView>, CmdError> {
    catalog_in(&state, buddy.as_deref(), pricing.as_deref(), publisher_kind.as_deref(), q.as_deref()).await
}

#[tauri::command]
pub async fn marketplace_listing(state: State<'_, Arc<AppState>>, listing_id: String) -> Result<MarketplaceListingView, CmdError> {
    listing_in(&state, &listing_id).await
}

#[tauri::command]
pub async fn marketplace_entitlements(state: State<'_, Arc<AppState>>) -> Result<Vec<MarketplaceEntitlementView>, CmdError> {
    entitlements_in(&state).await
}

#[tauri::command]
pub async fn marketplace_grant_free(state: State<'_, Arc<AppState>>, listing_id: String) -> Result<MarketplaceEntitlementView, CmdError> {
    grant_free_in(&state, &listing_id).await
}

/// Starts or resumes one paid skill checkout through the existing payment gateway config and
/// account identity. The server owns the price and fulfilment; nothing is granted locally.
pub(crate) async fn buy_in(
    state: &AppState,
    opener: &dyn crate::ports::Opener,
    listing_id: &str,
    version_id: Option<&str>,
) -> Result<crate::account::AttemptView, CmdError> {
    let listing = listing_uuid(listing_id)?;
    let version = match version_id.map(str::trim).filter(|value| !value.is_empty()) {
        Some(text) => {
            let version = uuid::Uuid::parse_str(text).map_err(|_| CmdError::new("invalid_request"))?;
            Some(version.to_string())
        }
        None => None,
    };
    let purchase = gateway_payments::Purchase::Skill { listing_id: listing.to_string(), version_id: version };
    crate::purchase::start_purchase(state, opener, purchase).await
}

/// Paid skill attempts for the signed-in account, newest first, so the Skills page can show
/// and resume a persisted attempt after a refresh. It never grants access.
pub(crate) async fn purchase_attempts_in(state: &AppState) -> Vec<crate::account::AttemptView> {
    let account_id = state.session().map(|session| session.account_id);
    let attempts = state.account.lock_attempts().await;
    let mut selected: Vec<&gateway_payments::PurchaseAttempt> = attempts
        .iter()
        .filter(|attempt| matches!(attempt.purchase, gateway_payments::Purchase::Skill { .. }) && Some(&attempt.account_id) == account_id.as_ref())
        .collect();
    selected.sort_by_key(|attempt| std::cmp::Reverse(attempt.created_at));
    selected.into_iter().map(crate::account::AttemptView::from).collect()
}

#[tauri::command]
pub async fn marketplace_buy(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    listing_id: String,
    version_id: Option<String>,
) -> Result<crate::account::AttemptView, CmdError> {
    let opener = crate::ports::AppOpener::new(app);
    buy_in(&state, &opener, &listing_id, version_id.as_deref()).await
}

#[tauri::command]
pub async fn marketplace_purchase_attempts(state: State<'_, Arc<AppState>>) -> Result<Vec<crate::account::AttemptView>, CmdError> {
    Ok(purchase_attempts_in(&state).await)
}

#[tauri::command]
pub async fn marketplace_publish_apply(state: State<'_, Arc<AppState>>, request: PublishApplyInput) -> Result<MarketplaceApplicationView, CmdError> {
    publish_apply_in(&state, request).await
}

#[tauri::command]
pub async fn marketplace_publish_version(
    state: State<'_, Arc<AppState>>,
    request: PublishVersionInput,
) -> Result<MarketplacePublisherVersionView, CmdError> {
    publish_version_in(&state, request).await
}

#[tauri::command]
pub async fn marketplace_publisher_versions(
    state: State<'_, Arc<AppState>>,
    listing_id: String,
) -> Result<Vec<MarketplacePublisherVersionView>, CmdError> {
    publisher_versions_in(&state, &listing_id).await
}

#[tauri::command]
pub async fn marketplace_publisher_applications(state: State<'_, Arc<AppState>>) -> Result<Vec<MarketplaceApplicationView>, CmdError> {
    publisher_applications_in(&state).await
}

#[tauri::command]
pub async fn marketplace_publisher_earnings(state: State<'_, Arc<AppState>>) -> Result<MarketplaceEarningsView, CmdError> {
    publisher_earnings_in(&state).await
}

#[tauri::command]
pub async fn marketplace_prepare(state: State<'_, Arc<AppState>>, listing_id: String, version: u32) -> Result<MarketplacePreparedView, CmdError> {
    prepare_in(&state, &listing_id, version).await
}

#[tauri::command]
pub async fn marketplace_run_plan(state: State<'_, Arc<AppState>>, listing_id: String, version: u32) -> Result<MarketplaceRunPlanView, CmdError> {
    run_plan_in(&state, &listing_id, version).await
}

#[tauri::command]
pub async fn marketplace_run(
    state: State<'_, Arc<AppState>>,
    listing_id: String,
    version: u32,
    action_id: String,
    values: Option<BTreeMap<String, String>>,
    confirmed: bool,
) -> Result<MarketplaceRunOutcome, CmdError> {
    let arc = Arc::clone(state.inner());
    run_in(&arc, &listing_id, version, &action_id, values.unwrap_or_default(), confirmed).await
}

#[tauri::command]
pub fn marketplace_run_stop(state: State<'_, Arc<AppState>>) -> bool {
    stop_executable_in(&state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::FakeClock;
    use crate::skills::{Policy, SKILLS};
    use buddy_account::{AccountSession, SecretToken};
    use http_stub::{Reply, Stub};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const LISTING_ID: &str = "11111111-1111-4111-8111-111111111111";
    const ENTITLEMENT_ID: &str = "44444444-4444-4444-8444-444444444444";
    const DEVICE_ID: &str = "55555555-5555-4555-8555-555555555555";
    const KEY_ID: &str = "33333333-3333-4333-8333-333333333333";

    #[derive(Default)]
    struct MemoryDeviceStore {
        value: Mutex<Option<String>>,
    }

    impl DeviceKeyStore for MemoryDeviceStore {
        fn load(&self) -> Option<String> {
            self.value.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
        }

        fn save(&self, value: &str) -> Result<(), String> {
            *self.value.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(value.to_owned());
            Ok(())
        }

        fn delete(&self) {
            *self.value.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
        }
    }

    struct NoRefresh;

    impl buddy_identity::RefreshStore for NoRefresh {
        fn load(&self) -> Option<String> {
            None
        }

        fn save(&self, _token: &str) -> Result<(), String> {
            Ok(())
        }

        fn delete(&self) {}
    }

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../crates/gateway-marketplace/tests/fixtures/crypto_vectors.json")).unwrap()
    }

    fn hex_bytes(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap()).collect()
    }

    fn fixture_keypair() -> DeviceKeyPair {
        let private: [u8; 32] = hex_bytes(fixture()["device_private"].as_str().unwrap()).try_into().unwrap();
        DeviceKeyPair::from_private_bytes(private)
    }

    fn fixture_blob() -> Vec<u8> {
        hex_bytes(fixture()["artifact_blob"].as_str().unwrap())
    }

    fn fixture_version() -> serde_json::Value {
        let vectors = fixture();
        serde_json::json!({
            "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "version": vectors["version"],
            "manifest": vectors["manifest"],
            "artifact_hash": vectors["artifact_hash"],
            "artifact_size": fixture_blob().len(),
            "encryption": {"algorithm": "hmac-ctr-v1", "key_id": KEY_ID, "key_algorithm": "x25519-hmac-ctr-v1"},
            "signature": vectors["signature"],
            "signing_key": vectors["signing_key"],
            "review_status": "approved",
            "changelog": "first",
            "min_buddy_version": "",
            "published_at": "2026-12-25T10:00:00+00:00"
        })
    }

    fn fixture_detail(versions: Vec<serde_json::Value>) -> String {
        let vectors = fixture();
        let detail = serde_json::json!({
            "id": LISTING_ID,
            "skill_id": vectors["skill_id"],
            "title": "Fixture skill",
            "description": "A described skill",
            "publisher": {"id": "22222222-2222-4222-8222-222222222222", "display_name": "Official", "kind": "official"},
            "pricing": "free",
            "price_micro": 0,
            "currency": "EUR",
            "version": vectors["version"],
            "permissions": vectors["manifest"]["permissions"],
            "min_buddy_version": "",
            "changelog": "first",
            "official": true,
            "versions": versions
        });
        data(&detail.to_string())
    }

    fn entitlement_row(state: &str, version: u32) -> serde_json::Value {
        serde_json::json!({
            "id": ENTITLEMENT_ID,
            "listing_id": LISTING_ID,
            "skill_id": fixture()["skill_id"],
            "title": "Fixture skill",
            "version": version,
            "kind": "free",
            "state": state,
            "granted_at": "2026-12-25T10:00:00+00:00"
        })
    }

    fn entitlements_reply(state: &str, version: u32) -> String {
        data(&format!("[{}]", entitlement_row(state, version)))
    }

    fn wrapped_reply() -> String {
        let vectors = fixture();
        data(
            &serde_json::json!({
                "algorithm": "x25519-hmac-ctr-v1",
                "key_id": KEY_ID,
                "version": 1,
                "wrapped_key": vectors["wrapped_key_b64"]
            })
            .to_string(),
        )
    }

    fn device_reply() -> String {
        let public_key = fixture_keypair().public_key_base64();
        data(&serde_json::json!({"id": DEVICE_ID, "public_key": public_key, "status": "active"}).to_string())
    }

    fn artifact_reply(bytes: &[u8]) -> Reply {
        Reply {
            status: 200,
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            chunks: vec![bytes.to_vec()],
            pause: Duration::ZERO,
            truncate: false,
        }
    }

    fn seeded_store(device_id: Option<&str>) -> Arc<MemoryDeviceStore> {
        let store = Arc::new(MemoryDeviceStore::default());
        let key = fixture_keypair();
        let record = serde_json::json!({
            "private_key": key.private_key_base64(),
            "device_id": device_id,
            "account_id": "account-1"
        });
        store.save(&record.to_string()).unwrap();
        store
    }

    fn state_with_devices(paths: Paths, session: Option<AccountSession>, devices: Arc<MemoryDeviceStore>) -> AppState {
        AppState::with_stores(
            paths,
            session,
            Ai::with_local_url("http://127.0.0.1:9"),
            Arc::new(FakeClock::new(1_700_000_000, 0.0)),
            Arc::new(NoRefresh),
            devices,
        )
        .unwrap()
    }

    fn files_containing(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
        fn walk(dir: &Path, needle: &[u8], found: &mut Vec<PathBuf>) {
            let Ok(entries) = fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, needle, found);
                } else if let Ok(bytes) = fs::read(&path)
                    && bytes.windows(needle.len()).any(|window| window == needle)
                {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(root, needle, &mut found);
        found
    }

    const ROW: &str = r#"{
        "id": "11111111-1111-4111-8111-111111111111",
        "skill_id": "catalog-skill",
        "title": "Skill catalog-skill",
        "description": "A described skill",
        "publisher": {"id": "22222222-2222-4222-8222-222222222222", "display_name": "Official", "kind": "official"},
        "pricing": "free",
        "price_micro": 0,
        "currency": "EUR",
        "version": 1,
        "permissions": ["storage.read", "net.local"],
        "min_buddy_version": "",
        "changelog": "first",
        "official": true
    }"#;

    const VERSION: &str = r#"{
        "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
        "version": 1,
        "manifest": {"permissions": ["storage.read", "net.local"], "entry": "main.js"},
        "artifact_hash": "48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2",
        "artifact_size": 142,
        "encryption": {
            "algorithm": "hmac-ctr-v1",
            "key_id": "33333333-3333-4333-8333-333333333333",
            "key_algorithm": "x25519-hmac-ctr-v1"
        },
        "signature": "9e5f8e6510b086ea9c3fb16e2f9d6fb59e1b86c3c59550a75c9f08eb8c3828d2ba02a4705a9c9854627dff4b2e36e796cc7281aaca38d8814dd1b10bef25f30b",
        "signing_key": "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        "review_status": "approved",
        "changelog": "first",
        "min_buddy_version": "",
        "published_at": "2026-12-25T10:00:00+00:00"
    }"#;

    fn data(value: &str) -> String {
        format!(r#"{{"data":{value}}}"#)
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let path = std::env::temp_dir().join(format!("gr-marketplace-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Temp(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            fs::create_dir_all(&data_dir).unwrap();
            fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }

        fn write(&self, paths: &Paths, text: &str) {
            fs::write(paths.settings_file(), text).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn session(token: &str) -> AccountSession {
        AccountSession { account_id: "account-1".into(), token: SecretToken::new(token).unwrap() }
    }

    fn configured(temp: &Temp, base: &str) -> Paths {
        let paths = temp.paths();
        temp.write(&paths, &format!(r#"{{"model_gateway":{{"base_url":"{base}/v1","contract":"v1"}}}}"#));
        paths
    }

    #[tokio::test]
    async fn missing_and_invalid_settings_are_distinct_and_never_connected() {
        let temp = Temp::new();
        let state = AppState::new(temp.paths(), None).unwrap();
        let view = state_view(&state);
        assert_eq!(view.setup, SetupState::NotSetUp);
        assert_eq!(view.state, LifecycleState::NotSetUp);
        assert_eq!(view.reason, None);
        assert!(!view.signed_in);
        assert_eq!(view.catalog_available, None);
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({"setup":"not_set_up","reason":null,"signed_in":false,"state":"not_set_up","catalog_available":null})
        );
        assert_eq!(catalog_in(&state, None, None, None, None).await.unwrap_err().code, "marketplace_not_set_up");
        assert_eq!(entitlements_in(&state).await.unwrap_err().code, "marketplace_not_set_up");

        let invalid_temp = Temp::new();
        let invalid_paths = invalid_temp.paths();
        invalid_temp.write(&invalid_paths, r#"{"model_gateway":{"base_url":"https://example.com/v1","contract":"v1"}}"#);
        let invalid = AppState::new(invalid_paths, None).unwrap();
        let view = state_view(&invalid);
        assert_eq!(view.setup, SetupState::Invalid);
        assert_eq!(view.state, LifecycleState::Invalid);
        assert_eq!(view.reason.as_deref(), Some("placeholder_host"));
        assert_eq!(catalog_in(&invalid, None, None, None, None).await.unwrap_err().code, "marketplace_invalid");
        assert_eq!(entitlements_in(&invalid).await.unwrap_err().code, "marketplace_invalid");
    }

    #[tokio::test]
    async fn public_catalog_works_signed_out_and_personal_endpoints_send_nothing() {
        let reply_body = data(&format!("[{ROW}]"));
        let stub = Stub::start(vec![Reply::json(200, &reply_body)]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, None).unwrap();

        let view = state_view(&state);
        assert_eq!(view.setup, SetupState::Configured);
        assert_eq!(view.state, LifecycleState::SignedOut);
        assert!(!view.signed_in);
        assert_eq!(view.catalog_available, None);

        let rows = catalog_in(&state, Some("golden-retriever"), Some("free"), Some("official"), Some("dog")).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Skill catalog-skill");
        assert_eq!(rows[0].description, "A described skill");
        assert_eq!(rows[0].publisher.display_name, "Official");
        assert_eq!(rows[0].publisher.kind, "official");
        assert_eq!(rows[0].pricing, "free");
        assert_eq!(rows[0].permissions, ["storage.read", "net.local"]);
        assert_eq!(rows[0].review_status, None, "catalog rows do not carry review status today");
        let row_json = serde_json::to_value(&rows[0]).unwrap();
        assert!(row_json.get("body").is_none(), "no plaintext body field exists in the view model");
        assert!(row_json.get("manifest").is_none());
        assert_eq!(row_json["official"], true);

        let view = state_view(&state);
        assert_eq!(view.state, LifecycleState::SignedOut, "the public catalog does not make a person signed in");
        assert_eq!(view.catalog_available, Some(true));

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/v1/marketplace/catalog?buddy=golden-retriever&pricing=free&publisher_kind=official&q=dog");
        assert_eq!(requests[0].header("authorization"), None);

        assert_eq!(listing_in(&state, LISTING_ID).await.unwrap_err().code, "not_signed_in");
        assert_eq!(entitlements_in(&state).await.unwrap_err().code, "not_signed_in");
        assert_eq!(grant_free_in(&state, LISTING_ID).await.unwrap_err().code, "not_signed_in");
        assert_eq!(stub.requests().len(), 1, "signed-out personal reads send nothing");
        assert_eq!(catalog_in(&state, Some("another-buddy"), None, None, None).await.unwrap_err().code, "invalid_request");
        assert_eq!(stub.requests().len(), 1, "a foreign buddy is refused locally");
    }

    #[tokio::test]
    async fn signed_in_listing_detail_entitlements_and_free_grant_use_the_contract() {
        let detail = format!(
            r#"{{"id":"{LISTING_ID}","skill_id":"catalog-skill","title":"Skill catalog-skill","description":"A described skill","publisher":{{"id":"22222222-2222-4222-8222-222222222222","display_name":"Official","kind":"official"}},"pricing":"paid","price_micro":2000000,"currency":"EUR","version":1,"permissions":["storage.read","net.local"],"min_buddy_version":"","changelog":"first","official":true,"versions":[{VERSION}]}}"#
        );
        let listed = format!(
            r#"[{{"id":"{ENTITLEMENT_ID}","listing_id":"{LISTING_ID}","skill_id":"catalog-skill","title":"Skill catalog-skill","version":1,"kind":"free","state":"granted","granted_at":"2026-12-25T10:00:00+00:00","expires_at":null}}]"#
        );
        let grant = format!(r#"{{"id":"{ENTITLEMENT_ID}","listing_id":"{LISTING_ID}","kind":"free","state":"granted"}}"#);
        let stub = Stub::start(vec![Reply::json(200, &data(&detail)), Reply::json(200, &data(&listed)), Reply::json(200, &data(&grant))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();
        let view = state_view(&state);
        assert_eq!(view.setup, SetupState::Configured);
        assert_eq!(view.state, LifecycleState::Configured);
        assert!(view.signed_in);

        let listing = listing_in(&state, LISTING_ID).await.unwrap();
        assert_eq!(listing.listing.title, "Skill catalog-skill");
        assert_eq!(listing.listing.description, "A described skill");
        assert_eq!(listing.listing.pricing, "paid");
        assert_eq!(listing.listing.price_micro, 2_000_000);
        assert_eq!(listing.listing.review_status.as_deref(), Some("approved"));
        assert_eq!(listing.versions.len(), 1);
        assert_eq!(listing.versions[0].review_status.as_deref(), Some("approved"));
        assert_eq!(listing.versions[0].permissions, ["storage.read", "net.local"]);
        assert_eq!(listing.versions[0].artifact_size, 142);
        let detail_json = serde_json::to_string(&listing).unwrap();
        for forbidden in ["artifact_hash", "signature", "signing_key", "manifest", "encryption", "body", "wrapped_key"] {
            assert!(!detail_json.contains(forbidden), "the view model must not carry {forbidden}");
        }

        let entitlements = entitlements_in(&state).await.unwrap();
        assert_eq!(entitlements.len(), 1);
        assert_eq!(entitlements[0].listing_id, LISTING_ID);
        assert_eq!(entitlements[0].kind, "free");
        assert_eq!(entitlements[0].state, "granted");
        assert_eq!(entitlements[0].expires_at, None);

        let granted = grant_free_in(&state, LISTING_ID).await.unwrap();
        assert_eq!(granted.listing_id, LISTING_ID);
        assert_eq!(granted.kind, "free");
        assert_eq!(granted.state, "granted");

        let requests = stub.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, format!("/v1/marketplace/listings/{LISTING_ID}"));
        assert_eq!(requests[0].header("authorization"), Some("Bearer session-token"));
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].path, "/v1/marketplace/entitlements");
        assert_eq!(requests[1].header("authorization"), Some("Bearer session-token"));
        assert_eq!(requests[2].method, "POST");
        assert_eq!(requests[2].path, format!("/v1/marketplace/listings/{LISTING_ID}/entitlement"));
        assert!(requests[2].body.is_empty(), "the free grant has no body");
        assert_eq!(requests[2].header("authorization"), Some("Bearer session-token"));
    }

    #[tokio::test]
    async fn server_errors_map_to_stable_codes_without_raw_messages() {
        let replies = vec![
            Reply::json(401, r#"{"error":{"code":"unauthorized","message":"raw sign-in text"}}"#),
            Reply::json(403, r#"{"error":{"code":"forbidden","message":"raw entitlement text","metadata":{"reason":"entitlement_required"}}}"#),
            Reply::json(404, r#"{"error":{"code":"not_found","message":"raw missing text"}}"#),
            Reply::json(400, r#"{"error":{"code":"invalid_request","message":"raw bad body"}}"#),
            Reply::json(409, r#"{"error":{"code":"idempotency_conflict","message":"raw conflict"}}"#),
            Reply::json(503, r#"{"error":{"code":"unavailable","message":"raw server text"}}"#),
            Reply::json(500, "<html>raw server page</html>"),
            Reply::json(200, "raw malformed secret text"),
        ];
        let stub = Stub::start(replies).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();
        let codes: Vec<&str> = {
            let mut codes = Vec::new();
            for _ in 0..8 {
                codes.push(catalog_in(&state, None, None, None, None).await.unwrap_err().code);
            }
            codes
        };
        assert_eq!(
            codes,
            ["unauthorized", "forbidden", "not_found", "invalid_request", "idempotency_conflict", "unavailable", "unavailable", "invalid"]
        );
        assert_eq!(listing_in(&state, "not-a-uuid").await.unwrap_err().code, "invalid_request");
    }

    #[tokio::test]
    async fn unreachable_transport_is_observed_and_keeps_local_skills_working() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let temp = Temp::new();
        let paths = configured(&temp, &format!("http://127.0.0.1:{port}"));
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        assert_eq!(catalog_in(&state, None, None, None, None).await.unwrap_err().code, "unreachable");
        let view = state_view(&state);
        assert_eq!(view.setup, SetupState::Configured);
        assert_eq!(view.state, LifecycleState::Unreachable);
        assert_eq!(view.catalog_available, Some(false));

        // The local Skills page keeps its built-ins, permissions and private skills while the
        // marketplace is down; nothing here touches the marketplace.
        assert_eq!(SKILLS.len(), 9);
        assert_eq!(state.life.permissions().policy("find_files"), Policy::Allow);
        state.life.save_private_skill(None, "Offline note", "kept locally", "Check the calendar").unwrap();
        let private = state.life.private_skills().unwrap();
        assert_eq!(private.len(), 1);
        assert_eq!(private[0].title, "Offline note");
    }

    const PENDING_APPLICATION: &str = r#"{
        "id": "66666666-6666-4666-8666-666666666666",
        "skill_id": "private-skill-1",
        "title": "Author Skill",
        "display_name": "Independent Author",
        "status": "pending",
        "kyc_status": "pending",
        "pricing": "paid",
        "currency": "EUR",
        "proposed_price_min_micro": 1000000,
        "proposed_price_max_micro": 5000000,
        "approved_price_min_micro": null,
        "approved_price_max_micro": null,
        "decision_reason": "",
        "created_at": "2026-12-25T10:00:00+00:00",
        "reviewed_at": null
    }"#;

    fn apply_input() -> PublishApplyInput {
        PublishApplyInput {
            display_name: " Independent Author ".into(),
            title: " Author Skill ".into(),
            description: " Public description only ".into(),
            skill_id: "private-skill-1".into(),
            pricing: "paid".into(),
            price_min_micro: 1_000_000,
            price_max_micro: 5_000_000,
            currency: String::new(),
            terms: "accepted".into(),
            manifest: serde_json::json!({"permissions": [], "entry": "main.js"}),
        }
    }

    #[tokio::test]
    async fn publish_apply_sends_the_exact_contract_body_with_the_session() {
        let stub = Stub::start(vec![Reply::json(200, &data(PENDING_APPLICATION))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        let view = publish_apply_in(&state, apply_input()).await.unwrap();
        assert_eq!(view.id, "66666666-6666-4666-8666-666666666666");
        assert_eq!(view.skill_id, "private-skill-1");
        assert_eq!(view.status, "pending");
        assert_eq!(view.kyc_status, "pending");
        assert_eq!(view.proposed_price_min_micro, 1_000_000);
        assert_eq!(view.proposed_price_max_micro, 5_000_000);
        assert_eq!(view.approved_price_min_micro, None);
        assert_eq!(view.approved_price_max_micro, None);
        assert_eq!(view.pricing, "paid");
        assert_eq!(view.decision_reason, None);
        assert_eq!(serde_json::to_value(&view).unwrap()["decision_reason"], serde_json::Value::Null);

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/v1/marketplace/publisher/apply");
        assert_eq!(requests[0].header("authorization"), Some("Bearer session-token"));
        assert!(requests[0].header("content-type").unwrap().starts_with("application/json"));
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "display_name": "Independent Author",
                "title": "Author Skill",
                "description": "Public description only",
                "skill_id": "private-skill-1",
                "pricing": "paid",
                "price_min_micro": 1_000_000,
                "price_max_micro": 5_000_000,
                "currency": "EUR",
                "terms": "accepted",
                "manifest": {"permissions": [], "entry": "main.js"}
            })
        );
    }

    #[tokio::test]
    async fn publish_apply_free_sends_pricing_free_and_zero_prices() {
        let mut reply: serde_json::Value = serde_json::from_str(PENDING_APPLICATION).unwrap();
        reply["pricing"] = serde_json::json!("free");
        reply["proposed_price_min_micro"] = serde_json::json!(0);
        reply["proposed_price_max_micro"] = serde_json::json!(0);
        let stub = Stub::start(vec![Reply::json(200, &data(&reply.to_string()))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();
        let mut input = apply_input();
        input.pricing = "free".into();
        input.price_min_micro = 0;
        input.price_max_micro = 0;
        let view = publish_apply_in(&state, input).await.unwrap();
        assert_eq!(view.pricing, "free");
        assert_eq!(view.proposed_price_min_micro, 0);
        assert_eq!(view.proposed_price_max_micro, 0);
        let body: serde_json::Value = serde_json::from_slice(&stub.requests()[0].body).unwrap();
        assert_eq!(body["pricing"], "free");
        assert_eq!(body["price_min_micro"], 0);
        assert_eq!(body["price_max_micro"], 0);
    }

    #[tokio::test]
    async fn publish_version_sends_the_edited_private_copy_as_a_new_version_request() {
        let version = format!(
            r#"{{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1","listing_id":"{LISTING_ID}","skill_id":"private-skill-1","version":2,"review_status":"submitted","manifest":{{"permissions":[],"entry":"main.js"}},"artifact_hash":"48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2","artifact_size":142,"changelog":"Edited the checklist","min_buddy_version":"","decision_reason":"","created_at":"2026-12-25T10:00:00+00:00","reviewed_at":null,"published_at":null,"yanked_at":null}}"#
        );
        let stub = Stub::start(vec![Reply::json(200, &data(&version))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        let view = publish_version_in(
            &state,
            PublishVersionInput {
                listing_id: LISTING_ID.into(),
                skill_id: "private-skill-1".into(),
                artifact: "Check the calendar\nOpen mail".into(),
                changelog: " Edited the checklist ".into(),
                min_buddy_version: String::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(view.version, 2);
        assert_eq!(view.review_status, "submitted");
        assert_eq!(view.listing_id, LISTING_ID);
        assert_eq!(view.changelog, "Edited the checklist");
        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, format!("/v1/marketplace/publisher/listings/{LISTING_ID}/versions"));
        assert_eq!(requests[0].header("authorization"), Some("Bearer session-token"));
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["manifest"], serde_json::json!({"permissions": [], "entry": "main.js"}));
        assert_eq!(body["artifact_base64"], "Q2hlY2sgdGhlIGNhbGVuZGFyCk9wZW4gbWFpbA==");
        assert_eq!(body["changelog"], "Edited the checklist");
        assert_eq!(body["skill_id"], "private-skill-1");
        assert!(body.get("min_buddy_version").is_none(), "an empty optional field is not sent");

        let bad = publish_version_in(
            &state,
            PublishVersionInput {
                listing_id: "not-a-listing".into(),
                skill_id: "private-skill-1".into(),
                artifact: "body".into(),
                changelog: String::new(),
                min_buddy_version: String::new(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(bad.code, "invalid_request");
        let empty = publish_version_in(
            &state,
            PublishVersionInput {
                listing_id: LISTING_ID.into(),
                skill_id: "private-skill-1".into(),
                artifact: "   ".into(),
                changelog: String::new(),
                min_buddy_version: String::new(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(empty.code, "invalid_request");
        assert_eq!(stub.requests().len(), 1, "local validation sends nothing");
    }

    #[tokio::test]
    async fn entitlement_list_keeps_revoked_and_expired_rows_and_expires_at() {
        let rows = serde_json::json!([
            {"id":"44444444-4444-4444-8444-444444444441","listing_id":LISTING_ID,"skill_id":"catalog-skill","title":"Skill","version":1,"kind":"paid","state":"revoked","granted_at":"2026-12-25T10:00:00+00:00","expires_at":null},
            {"id":"44444444-4444-4444-8444-444444444442","listing_id":LISTING_ID,"skill_id":"catalog-skill","title":"Skill","version":1,"kind":"paid","state":"expired","granted_at":"2026-12-25T10:00:00+00:00","expires_at":"2026-12-26T10:00:00+00:00"}
        ]);
        let stub = Stub::start(vec![Reply::json(200, &data(&rows.to_string()))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();
        let views = entitlements_in(&state).await.unwrap();
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].state, "revoked");
        assert_eq!(views[0].expires_at, None);
        assert_eq!(views[1].state, "expired");
        assert_eq!(views[1].expires_at.as_deref(), Some("2026-12-26T10:00:00+00:00"));
        assert!(views.iter().all(|view| view.state != "granted"));
    }

    #[tokio::test]
    async fn publish_apply_maps_disabled_publishers_to_its_own_code() {
        let stub = Stub::start(vec![
            Reply::json(
                403,
                r#"{"error":{"code":"forbidden","message":"User publishers are not enabled.","metadata":{"reason":"user_publishers_disabled"}}}"#,
            ),
            Reply::json(403, r#"{"error":{"code":"forbidden","message":"raw refusal","metadata":{"reason":"other"}}}"#),
        ])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        let disabled = publish_apply_in(&state, apply_input()).await.unwrap_err();
        assert_eq!(disabled.code, "user_publishers_disabled");
        assert!(!disabled.code.contains("raw"));
        let forbidden = publish_apply_in(&state, apply_input()).await.unwrap_err();
        assert_eq!(forbidden.code, "forbidden");
        assert_eq!(stub.requests().len(), 2);
        assert_eq!(stub.requests()[0].header("authorization"), Some("Bearer session-token"));
    }

    #[tokio::test]
    async fn publisher_applications_return_every_status_without_inventing_a_reason() {
        let approved = r#"{
            "id": "66666666-6666-4666-8666-666666666667",
            "skill_id": "approved-skill",
            "title": "Approved Skill",
            "display_name": "Independent Author",
            "status": "approved",
            "kyc_status": "approved",
            "pricing": "free",
            "currency": "EUR",
            "proposed_price_min_micro": 1000000,
            "proposed_price_max_micro": 5000000,
            "approved_price_min_micro": 1500000,
            "approved_price_max_micro": 4000000,
            "decision_reason": "approved as requested",
            "created_at": "2026-12-25T10:00:00+00:00",
            "reviewed_at": "2026-12-25T11:00:00+00:00"
        }"#;
        let rejected = r#"{
            "id": "66666666-6666-4666-8666-666666666668",
            "skill_id": "rejected-skill",
            "title": "Rejected Skill",
            "display_name": "Independent Author",
            "status": "rejected",
            "kyc_status": "none",
            "pricing": "paid",
            "currency": "EUR",
            "proposed_price_min_micro": 1000000,
            "proposed_price_max_micro": 5000000,
            "approved_price_min_micro": null,
            "approved_price_max_micro": null,
            "decision_reason": "not the right fit",
            "created_at": "2026-12-25T10:00:00+00:00",
            "reviewed_at": "2026-12-25T12:00:00+00:00"
        }"#;
        let unknown = r#"{
            "id": "66666666-6666-4666-8666-666666666669",
            "skill_id": "future-skill",
            "title": "Future Skill",
            "display_name": "Independent Author",
            "status": "withdrawn",
            "kyc_status": "manual_review",
            "currency": "EUR",
            "proposed_price_min_micro": 1,
            "proposed_price_max_micro": 2,
            "created_at": "2026-12-25T10:00:00+00:00"
        }"#;
        let list = data(&format!("[{PENDING_APPLICATION},{approved},{rejected},{unknown}]"));
        let stub = Stub::start(vec![Reply::json(200, &list)]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        let items = publisher_applications_in(&state).await.unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].status, "pending");
        assert_eq!(items[0].kyc_status, "pending");
        assert_eq!(items[0].reviewed_at, None);
        assert_eq!(items[1].status, "approved");
        assert_eq!(items[1].kyc_status, "approved");
        assert_eq!(items[0].pricing, "paid");
        assert_eq!(items[0].decision_reason, None);
        assert_eq!(items[1].approved_price_min_micro, Some(1_500_000));
        assert_eq!(items[1].approved_price_max_micro, Some(4_000_000));
        assert_eq!(items[1].pricing, "free");
        assert_eq!(items[1].decision_reason.as_deref(), Some("approved as requested"));
        assert_eq!(items[1].reviewed_at.as_deref(), Some("2026-12-25T11:00:00+00:00"));
        assert_eq!(items[2].status, "rejected");
        assert_eq!(items[2].kyc_status, "none");
        assert_eq!(items[2].decision_reason.as_deref(), Some("not the right fit"));
        assert_eq!(items[3].status, "other");
        assert_eq!(items[3].kyc_status, "other");
        assert_eq!(items[3].decision_reason, None, "no reason is invented when the server omits one");

        let requests = stub.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/v1/marketplace/publisher/applications");
        assert_eq!(requests[0].header("authorization"), Some("Bearer session-token"));
    }

    #[tokio::test]
    async fn publisher_earnings_pass_the_servers_figures_through_untouched() {
        let earnings = r#"{
            "publisher":{"id":"77777777-7777-4777-8777-777777777777","display_name":"Unofficial","kind":"unofficial","kyc_status":"approved"},
            "accrued_micro":0,
            "withheld_micro":142500,
            "paid_micro":1282500,
            "payouts":[
                {
                    "id":"88888888-8888-4888-8888-888888888888",
                    "sale_ref":"99999999-9999-4999-8999-999999999999",
                    "listing_id":"11111111-1111-4111-8111-111111111111",
                    "skill_id":"catalog-skill",
                    "gross_micro":2000000,"vat_micro":0,"net_micro":2000000,
                    "cost_micro":100000,"profit_micro":1900000,
                    "share_bp":7500,"share_micro":1425000,
                    "platform_bp":2500,"platform_micro":475000,
                    "withheld_micro":142500,"paid_micro":1282500,
                    "offset_micro":0,"unpaid_micro":0,
                    "withholding_tax_record_id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                    "currency":"EUR","status":"paid",
                    "created_at":"2026-12-25T10:00:00+00:00",
                    "paid_at":"2026-12-26T10:00:00+00:00"
                },
                {
                    "id":"88888888-8888-4888-8888-888888888889",
                    "sale_ref":"99999999-9999-4999-8999-999999999998",
                    "gross_micro":3000000,"vat_micro":250000,"net_micro":2750000,
                    "cost_micro":250000,"profit_micro":2500000,
                    "share_bp":8000,"share_micro":2000000,
                    "platform_bp":2000,"platform_micro":500000,
                    "withheld_micro":0,"paid_micro":0,
                    "offset_micro":0,"unpaid_micro":2000000,
                    "withholding_tax_record_id":null,
                    "currency":"EUR","status":"accrued"
                }
            ]
        }"#;
        let empty = r#"{"publisher":null,"accrued_micro":0,"withheld_micro":0,"paid_micro":0,"payouts":[]}"#;
        let stub = Stub::start(vec![Reply::json(200, &data(earnings)), Reply::json(200, &data(empty))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();

        let view = publisher_earnings_in(&state).await.unwrap();
        let publisher = view.publisher.as_ref().expect("publisher present");
        assert_eq!(publisher.display_name, "Unofficial");
        assert_eq!(publisher.kind, "unofficial");
        assert_eq!(publisher.kyc_status, "approved");
        assert_eq!(view.accrued_micro, 0);
        assert_eq!(view.withheld_micro, 142_500);
        assert_eq!(view.paid_micro, 1_282_500);
        assert_eq!(view.payouts.len(), 2);
        let first = &view.payouts[0];
        assert_eq!(first.gross_micro, 2_000_000);
        assert_eq!(first.vat_micro, 0);
        assert_eq!(first.net_micro, 2_000_000);
        assert_eq!(first.cost_micro, 100_000);
        assert_eq!(first.profit_micro, 1_900_000);
        assert_eq!(first.share_bp, 7500, "the server's configured split is shown untouched");
        assert_eq!(first.share_micro, 1_425_000);
        assert_eq!(first.platform_bp, 2500);
        assert_eq!(first.platform_micro, 475_000);
        assert_eq!(first.withheld_micro, 142_500);
        assert_eq!(first.paid_micro, 1_282_500);
        assert_eq!(first.offset_micro, 0);
        assert_eq!(first.unpaid_micro, 0);
        assert_eq!(first.withholding_tax_record_id.as_deref(), Some("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"));
        assert_eq!(first.currency, "EUR");
        assert_eq!(first.status, "paid");
        assert_eq!(first.listing_id.as_deref(), Some("11111111-1111-4111-8111-111111111111"));
        assert_eq!(first.skill_id.as_deref(), Some("catalog-skill"));
        assert_eq!(first.created_at.as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert_eq!(first.paid_at.as_deref(), Some("2026-12-26T10:00:00+00:00"));
        let second = &view.payouts[1];
        assert_eq!(second.listing_id, None, "an old row without fields reads unknown");
        assert_eq!(second.skill_id, None);
        assert_eq!(second.created_at, None);
        assert_eq!(second.paid_at, None);
        assert_eq!(second.share_bp, 8000, "a different server split is not rewritten to 75/25");
        assert_eq!(second.platform_bp, 2000);
        assert_eq!(second.status, "accrued");
        assert_eq!(second.withholding_tax_record_id, None);

        let empty_view = publisher_earnings_in(&state).await.unwrap();
        assert_eq!(empty_view.publisher, None);
        assert!(empty_view.payouts.is_empty());

        let requests = stub.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/v1/marketplace/publisher/earnings");
        assert_eq!(requests[0].header("authorization"), Some("Bearer session-token"));
    }

    #[tokio::test]
    async fn publisher_commands_need_a_session_and_publish_validation_sends_nothing() {
        let stub = Stub::start(vec![Reply::json(200, &data(PENDING_APPLICATION))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let signed_out = AppState::new(paths, None).unwrap();
        assert_eq!(publish_apply_in(&signed_out, apply_input()).await.unwrap_err().code, "not_signed_in");
        assert_eq!(
            publish_version_in(
                &signed_out,
                PublishVersionInput {
                    listing_id: LISTING_ID.into(),
                    skill_id: "private-skill-1".into(),
                    artifact: "body".into(),
                    changelog: String::new(),
                    min_buddy_version: String::new(),
                }
            )
            .await
            .unwrap_err()
            .code,
            "not_signed_in"
        );
        assert_eq!(publisher_versions_in(&signed_out, LISTING_ID).await.unwrap_err().code, "not_signed_in");
        assert_eq!(publisher_applications_in(&signed_out).await.unwrap_err().code, "not_signed_in");
        assert_eq!(publisher_earnings_in(&signed_out).await.unwrap_err().code, "not_signed_in");
        assert!(stub.requests().is_empty(), "signed-out publisher calls send nothing");

        let signed_in_paths = configured(&temp, &stub.base);
        let state = AppState::new(signed_in_paths, Some(session("session-token"))).unwrap();
        let mut invalid = apply_input();
        invalid.display_name = "  ".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.title = "  ".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.description = "  ".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.skill_id = "".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.terms = "  ".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.price_min_micro = 0;
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.price_max_micro = -1;
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.price_min_micro = 2_000_000;
        invalid.price_max_micro = 1_000_000;
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.pricing = "subscription".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.pricing = "free".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request", "free requires zero prices");
        let mut invalid = apply_input();
        invalid.pricing = "free".into();
        invalid.price_min_micro = 0;
        invalid.price_max_micro = 5;
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.currency = "EURO".into();
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.manifest = serde_json::json!([]);
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "invalid_request");
        let mut invalid = apply_input();
        invalid.manifest = serde_json::json!({"permissions": [], "api_key": "sk-live-123"});
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "secret");
        let mut invalid = apply_input();
        invalid.manifest = serde_json::json!({"nested": [{"client_secret": "nope"}]});
        assert_eq!(publish_apply_in(&state, invalid).await.unwrap_err().code, "secret");
        assert!(stub.requests().is_empty(), "locally refused publish requests send nothing");
    }

    // T8.3: an entitlement is per listing; a newer published version on the same listing is an
    // explicit update, while the server still decides whether that version is offered.
    #[tokio::test]
    async fn a_granted_listing_entitlement_covers_an_explicit_newer_version() {
        let stub = Stub::start(vec![Reply::json(200, &entitlements_reply("granted", 1))]).await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = state_with_devices(paths, Some(session("session-token")), Arc::new(MemoryDeviceStore::default()));
        let (client, source) = client_for(&state).unwrap();
        let id = uuid::Uuid::parse_str(LISTING_ID).unwrap();
        let entitlement = granted_entitlement(&state, &client, &source, id, "update-test").await.unwrap();
        assert_eq!(entitlement.listing_id, LISTING_ID);
        assert_eq!(entitlement.version, Some(1), "the server's owned version is carried through untouched");
        assert_eq!(stub.requests().len(), 1);
    }

    #[tokio::test]
    async fn prepare_refuses_signed_out_missing_and_invalid_config_without_generating_a_key() {
        let temp = Temp::new();
        let paths = temp.paths();
        let store = Arc::new(MemoryDeviceStore::default());
        let unset = state_with_devices(paths.clone(), None, Arc::clone(&store));
        assert_eq!(state_view(&unset).state, LifecycleState::NotSetUp);
        assert_eq!(prepare_in(&unset, LISTING_ID, 1).await.unwrap_err().code, "marketplace_not_set_up");
        assert!(store.load().is_none(), "no key is generated before a configured signed-in Prepare");
        assert!(!paths.marketplace_dir().exists());

        let invalid_temp = Temp::new();
        let invalid_paths = invalid_temp.paths();
        invalid_temp.write(&invalid_paths, r#"{"model_gateway":{"base_url":"https://example.com/v1","contract":"v1"}}"#);
        let invalid_store = Arc::new(MemoryDeviceStore::default());
        let invalid = state_with_devices(invalid_paths.clone(), Some(session("session-token")), Arc::clone(&invalid_store));
        assert_eq!(prepare_in(&invalid, LISTING_ID, 1).await.unwrap_err().code, "marketplace_invalid");
        assert!(invalid_store.load().is_none());
        assert!(!invalid_paths.marketplace_dir().exists());

        let stub = Stub::start(vec![]).await;
        let signed_out_temp = Temp::new();
        let signed_out_paths = configured(&signed_out_temp, &stub.base);
        let signed_out_store = Arc::new(MemoryDeviceStore::default());
        let signed_out = state_with_devices(signed_out_paths.clone(), None, Arc::clone(&signed_out_store));
        assert_eq!(prepare_in(&signed_out, LISTING_ID, 1).await.unwrap_err().code, "not_signed_in");
        assert!(stub.requests().is_empty(), "signed-out Prepare sends nothing");
        assert!(signed_out_store.load().is_none());
        assert!(!signed_out_paths.marketplace_dir().exists());
        assert_eq!(prepare_in(&signed_out, LISTING_ID, 0).await.unwrap_err().code, "invalid_request");
    }

    #[tokio::test]
    async fn prepare_registers_once_reuses_the_stored_device_and_caches_only_encrypted_files() {
        let blob = fixture_blob();
        let plaintext = fixture()["plaintext"].as_str().unwrap().to_owned();
        let private_key_b64 = fixture_keypair().private_key_base64();
        let public_key_b64 = fixture_keypair().public_key_base64();
        let stub = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(200, &device_reply()),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let store = seeded_store(None);
        let state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&store));

        let view = prepare_in(&state, LISTING_ID, 1).await.unwrap();
        assert_eq!(view.listing_id, LISTING_ID);
        assert_eq!(view.skill_id, "marketplace-fixture-skill");
        assert_eq!(view.version, 1);
        assert_eq!(view.state, "encrypted_cached");
        assert!(view.verified);
        assert!(view.encrypted_only);
        assert_eq!(view.artifact_size, blob.len() as u64);
        assert_eq!(view.artifact_hash, fixture()["artifact_hash"].as_str().unwrap());
        assert_eq!(view.key_id, KEY_ID);
        let view_json = serde_json::to_string(&view).unwrap();
        for forbidden in [plaintext.as_str(), private_key_b64.as_str(), public_key_b64.as_str(), "private_key", "wrapped_key", "body"] {
            assert!(!view_json.contains(forbidden), "the prepare view must not expose {forbidden}");
        }

        let requests = stub.requests();
        assert_eq!(requests.len(), 5);
        assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("GET", "/v1/marketplace/entitlements"));
        assert_eq!(requests[1].path, format!("/v1/marketplace/listings/{LISTING_ID}"));
        assert_eq!(requests[2].method, "POST");
        assert_eq!(requests[2].path, "/v1/marketplace/devices");
        let registered: serde_json::Value = serde_json::from_slice(&requests[2].body).unwrap();
        assert_eq!(registered["public_key"], public_key_b64);
        assert_eq!(requests[3].path, format!("/v1/marketplace/entitlements/{ENTITLEMENT_ID}/versions/1/key?device_id={DEVICE_ID}"));
        assert_eq!(requests[4].path, format!("/v1/marketplace/listings/{LISTING_ID}/versions/1/artifact"));
        assert_eq!(requests[4].header("accept"), Some("application/octet-stream"));

        let stored: serde_json::Value = serde_json::from_str(&store.load().unwrap()).unwrap();
        assert_eq!(stored["private_key"], private_key_b64);
        assert_eq!(stored["device_id"], DEVICE_ID);
        assert_eq!(stored["account_id"], "account-1");
        let stored_after_first = store.load().unwrap();
        assert!(!stored_after_first.contains(&plaintext), "the credential store never holds skill text");

        let version_dir = paths.marketplace_cache_dir().join(LISTING_ID).join("1");
        assert_eq!(fs::read(version_dir.join("artifact.bin")).unwrap(), blob, "only encrypted bytes are stored");
        let wrapped: WrappedKey = serde_json::from_slice(&fs::read(version_dir.join("wrapped-key.json")).unwrap()).unwrap();
        assert_eq!(wrapped.wrapped_key, fixture()["wrapped_key_b64"].as_str().unwrap());
        let metadata: CacheMetadata = serde_json::from_slice(&fs::read(version_dir.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(metadata.listing_id, LISTING_ID);
        assert_eq!(metadata.skill_id, "marketplace-fixture-skill");
        assert_eq!(metadata.entitlement_id, ENTITLEMENT_ID);
        assert_eq!(metadata.device_id, DEVICE_ID);
        assert_eq!(metadata.version_metadata, serde_json::from_value::<VersionPublic>(fixture_version()).unwrap());
        let meta_text = fs::read_to_string(version_dir.join("metadata.json")).unwrap();
        assert!(!meta_text.contains(&plaintext));
        assert!(!meta_text.contains(&private_key_b64));
        assert!(!meta_text.contains(&public_key_b64));
        assert!(files_containing(&temp.0, plaintext.as_bytes()).is_empty(), "no plaintext reaches any data, config or log file");
        assert!(files_containing(&temp.0, private_key_b64.as_bytes()).is_empty(), "no device private key reaches any file");
        assert!(files_containing(&temp.0, public_key_b64.as_bytes()).is_empty(), "no device public key reaches any file");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&version_dir, &version_dir.join("artifact.bin"), &version_dir.join("wrapped-key.json"), &version_dir.join("metadata.json")] {
                let mode = fs::metadata(path).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0, "{} must be owner-only, mode {:o}", path.display(), mode);
            }
        }
        let leftovers: Vec<String> =
            fs::read_dir(&version_dir).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        assert!(!leftovers.iter().any(|name| name.ends_with(".tmp")), "no temporary file remains: {leftovers:?}");

        // A second prepare while granted uses the verified cache without another registration or fetch.
        let cached_stub =
            Stub::start(vec![Reply::json(200, &entitlements_reply("granted", 1)), Reply::json(200, &fixture_detail(vec![fixture_version()]))]).await;
        let _ = configured(&temp, &cached_stub.base);
        let cached_state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&store));
        let cached = prepare_in(&cached_state, LISTING_ID, 1).await.unwrap();
        assert_eq!(cached.state, "encrypted_cached");
        assert_eq!(cached_stub.requests().len(), 2, "a granted cache hit reads only entitlements and the current version");
        assert!(cached_stub.requests().iter().all(|request| request.method == "GET"));
        drop(cached_state);

        // Restart with the cache gone fetches the key again, but reuses the stored key and device id.
        fs::remove_dir_all(paths.marketplace_cache_dir()).unwrap();
        let restart_stub = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let _ = configured(&temp, &restart_stub.base);
        let reopened = state_with_devices(paths, Some(session("session-token")), Arc::clone(&store));
        let after_restart = prepare_in(&reopened, LISTING_ID, 1).await.unwrap();
        assert!(after_restart.verified);
        let restart_requests = restart_stub.requests();
        assert_eq!(restart_requests.len(), 4, "no second device registration after restart");
        assert!(restart_requests.iter().all(|request| !(request.method == "POST" && request.path == "/v1/marketplace/devices")));
        assert_eq!(restart_requests[2].path, format!("/v1/marketplace/entitlements/{ENTITLEMENT_ID}/versions/1/key?device_id={DEVICE_ID}"));
        assert_eq!(store.load().as_deref(), Some(stored_after_first.as_str()), "the stored key and device id are unchanged");
    }

    #[tokio::test]
    async fn prepare_revoked_unknown_and_yanked_entitlements_refuse_fetch_and_cache_use() {
        let blob = fixture_blob();
        let seeded = seeded_store(Some(DEVICE_ID));
        let initial = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &initial.base);
        let state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&seeded));
        prepare_in(&state, LISTING_ID, 1).await.unwrap();
        assert!(paths.marketplace_cache_dir().join(LISTING_ID).join("1").join("metadata.json").exists());
        drop(state);

        let revoked =
            Stub::start(vec![Reply::json(200, &entitlements_reply("revoked", 1)), Reply::json(200, &entitlements_reply("revoked", 1))]).await;
        let _ = configured(&temp, &revoked.base);
        let revoked_state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&seeded));
        assert_eq!(prepare_in(&revoked_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        assert_eq!(cache_read_in(&revoked_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        let revoked_requests = revoked.requests();
        assert_eq!(revoked_requests.len(), 2, "only the entitlement check ran; key and artifact were refused");
        assert!(revoked_requests.iter().all(|request| request.path == "/v1/marketplace/entitlements"));
        assert!(
            paths.marketplace_cache_dir().join(LISTING_ID).join("1").join("artifact.bin").exists(),
            "the encrypted cache remains on disk while refused"
        );
        drop(revoked_state);

        let expired =
            Stub::start(vec![Reply::json(200, &entitlements_reply("expired", 1)), Reply::json(200, &entitlements_reply("expired", 1))]).await;
        let _ = configured(&temp, &expired.base);
        let expired_state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&seeded));
        assert_eq!(prepare_in(&expired_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        assert_eq!(cache_read_in(&expired_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        assert_eq!(expired.requests().len(), 2, "an expired entitlement refuses key and artifact");
        drop(expired_state);

        let unknown = Stub::start(vec![Reply::json(200, &data("[]")), Reply::json(200, &data("[]"))]).await;
        let _ = configured(&temp, &unknown.base);
        let unknown_state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&seeded));
        assert_eq!(prepare_in(&unknown_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        assert_eq!(cache_read_in(&unknown_state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        assert_eq!(unknown.requests().len(), 2);
        assert!(unknown.requests().iter().all(|request| request.path == "/v1/marketplace/entitlements"));
        drop(unknown_state);

        // A yanked version is absent from the listing detail's published versions.
        let yanked_temp = Temp::new();
        let yanked_stub = Stub::start(vec![Reply::json(200, &entitlements_reply("granted", 1)), Reply::json(200, &fixture_detail(vec![]))]).await;
        let yanked_paths = configured(&yanked_temp, &yanked_stub.base);
        let yanked = state_with_devices(yanked_paths.clone(), Some(session("session-token")), seeded_store(Some(DEVICE_ID)));
        assert_eq!(prepare_in(&yanked, LISTING_ID, 1).await.unwrap_err().code, "not_found");
        assert_eq!(yanked_stub.requests().len(), 2, "a yanked version sends no key or artifact request");
        assert!(!yanked_paths.marketplace_dir().exists(), "a refused yanked version leaves no cache");
    }

    #[tokio::test]
    async fn prepare_tampered_artifact_or_signature_fails_cleanly_and_leaves_no_cache_files() {
        let blob = fixture_blob();
        let mut tampered_blob = blob.clone();
        let last = tampered_blob.len() - 1;
        tampered_blob[last] ^= 1;
        let stub = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&tampered_blob),
        ])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = state_with_devices(paths.clone(), Some(session("session-token")), seeded_store(Some(DEVICE_ID)));
        assert_eq!(prepare_in(&state, LISTING_ID, 1).await.unwrap_err().code, "artifact_verification_failed");
        assert_eq!(stub.requests().len(), 4);
        assert!(!paths.marketplace_dir().exists(), "a tampered artifact leaves no cache directory or partial files");

        let mut bad_version = fixture_version();
        let signature = bad_version["signature"].as_str().unwrap().to_owned();
        let flipped = if signature.starts_with('0') { "1" } else { "0" };
        bad_version["signature"] = serde_json::json!(format!("{flipped}{}", &signature[1..]));
        let bad_signature_stub = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![bad_version])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let signature_temp = Temp::new();
        let signature_paths = configured(&signature_temp, &bad_signature_stub.base);
        let signature_state = state_with_devices(signature_paths.clone(), Some(session("session-token")), seeded_store(Some(DEVICE_ID)));
        assert_eq!(prepare_in(&signature_state, LISTING_ID, 1).await.unwrap_err().code, "artifact_verification_failed");
        assert_eq!(bad_signature_stub.requests().len(), 4);
        assert!(!signature_paths.marketplace_dir().exists(), "a bad signature leaves no cache files");

        let unavailable = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(503, r#"{"error":{"code":"unavailable","message":"raw check text","metadata":{"reason":"artifact_verification_failed"}}}"#),
        ])
        .await;
        let server_temp = Temp::new();
        let server_paths = configured(&server_temp, &unavailable.base);
        let server_state = state_with_devices(server_paths.clone(), Some(session("session-token")), seeded_store(Some(DEVICE_ID)));
        let error = prepare_in(&server_state, LISTING_ID, 1).await.unwrap_err();
        assert_eq!(error.code, "artifact_verification_failed");
        assert!(!error.code.contains("raw"));
        assert!(!server_paths.marketplace_dir().exists());
    }

    #[tokio::test]
    async fn a_generated_device_key_registers_once_and_is_reused_across_restart_without_key_material_leaking() {
        let fixture_private = fixture()["device_private"].as_str().unwrap().to_owned();
        let fixture_public = fixture_keypair().public_key_base64();
        let forbidden = Reply::json(403, r#"{"error":{"code":"forbidden","message":"raw","metadata":{"reason":"entitlement_required"}}}"#);
        let stub = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(200, &device_reply()),
            forbidden,
        ])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let store = Arc::new(MemoryDeviceStore::default());
        let state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&store));
        assert_eq!(prepare_in(&state, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        let requests = stub.requests();
        assert_eq!(requests[2].method, "POST");
        assert_eq!(requests[2].path, "/v1/marketplace/devices");
        let registered: serde_json::Value = serde_json::from_slice(&requests[2].body).unwrap();
        let sent_public = registered["public_key"].as_str().unwrap().to_owned();
        assert_ne!(sent_public, fixture_public, "a freshly generated key replaces the fixture key");
        let raw = store.load().expect("the generated key is stored");
        let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(record["device_id"], DEVICE_ID);
        let private_b64 = record["private_key"].as_str().unwrap();
        assert_ne!(private_b64, private_key_base64_of_fixture(&fixture_private), "fresh randomness, not the fixture key");
        let restored = DeviceKeyPair::from_private_base64(private_b64).unwrap();
        assert_eq!(restored.public_key_base64(), sent_public, "the stored private key derives the registered public key");
        assert!(!raw.contains("marketplace-fixture-skill"), "no skill metadata is stored beside the device key");
        assert!(!paths.marketplace_dir().exists());
        drop(state);

        let retry = Stub::start(vec![
            Reply::json(200, &entitlements_reply("granted", 1)),
            Reply::json(200, &fixture_detail(vec![fixture_version()])),
            Reply::json(403, r#"{"error":{"code":"forbidden","message":"raw","metadata":{"reason":"entitlement_required"}}}"#),
        ])
        .await;
        let _ = configured(&temp, &retry.base);
        let reopened = state_with_devices(paths, Some(session("session-token")), Arc::clone(&store));
        assert_eq!(prepare_in(&reopened, LISTING_ID, 1).await.unwrap_err().code, "entitlement_required");
        let retry_requests = retry.requests();
        assert_eq!(retry_requests.len(), 3, "the restart skips device registration");
        assert!(retry_requests.iter().all(|request| request.path != "/v1/marketplace/devices"));
        assert_eq!(retry_requests[2].path, format!("/v1/marketplace/entitlements/{ENTITLEMENT_ID}/versions/1/key?device_id={DEVICE_ID}"));
        assert_eq!(store.load(), Some(raw), "the stored key and device id are reused unchanged");
    }

    // ---------- T8.4 declarative execution tests ----------

    fn declarative_vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../crates/gateway-marketplace/tests/fixtures/declarative_vectors.json")).unwrap()
    }

    fn declarative_case(name: &str) -> serde_json::Value {
        declarative_vectors()["cases"][name].clone()
    }

    fn declarative_blob(case: &str) -> Vec<u8> {
        hex_bytes(declarative_case(case)["artifact_blob"].as_str().unwrap())
    }

    fn declarative_plaintext(case: &str) -> String {
        declarative_case(case)["plaintext"].as_str().unwrap().to_owned()
    }

    fn declarative_version(case: &str) -> serde_json::Value {
        let vectors = declarative_vectors();
        let item = declarative_case(case);
        serde_json::json!({
            "id": vectors["version_id"],
            "version": item["version"],
            "manifest": item["manifest"],
            "artifact_hash": item["artifact_hash"],
            "artifact_size": declarative_blob(case).len(),
            "encryption": {"algorithm": "hmac-ctr-v1", "key_id": KEY_ID, "key_algorithm": "x25519-hmac-ctr-v1"},
            "signature": item["signature"],
            "signing_key": item["signing_key"],
            "review_status": "approved",
            "changelog": "first",
            "min_buddy_version": "",
            "published_at": "2026-12-25T10:00:00+00:00"
        })
    }

    fn declarative_detail(case: &str, versions: Vec<serde_json::Value>) -> String {
        let vectors = declarative_vectors();
        let item = declarative_case(case);
        let detail = serde_json::json!({
            "id": LISTING_ID,
            "skill_id": vectors["skill_id"],
            "title": "Declarative fixture",
            "description": "A described skill",
            "publisher": {"id": "22222222-2222-4222-8222-222222222222", "display_name": "Official", "kind": "official"},
            "pricing": "free",
            "price_micro": 0,
            "currency": "EUR",
            "version": item["version"],
            "permissions": item["manifest"]["permissions"],
            "min_buddy_version": "",
            "changelog": "first",
            "official": true,
            "versions": versions
        });
        data(&detail.to_string())
    }

    fn declarative_detail_current(case: &str) -> String {
        declarative_detail(case, vec![declarative_version(case)])
    }

    fn entitlement_reply_for(kind: &str, state: &str, version: u32, expires_at: Option<&str>) -> String {
        let row = serde_json::json!({
            "id": ENTITLEMENT_ID,
            "listing_id": LISTING_ID,
            "skill_id": declarative_vectors()["skill_id"],
            "title": "Declarative fixture",
            "version": version,
            "kind": kind,
            "state": state,
            "granted_at": "2026-12-25T10:00:00+00:00",
            "expires_at": expires_at
        });
        data(&format!("[{row}]"))
    }

    fn run_replies(case: &str, entitlement: &str) -> Vec<Reply> {
        vec![Reply::json(200, &entitlement_reply_for("free", entitlement, 1, None)), Reply::json(200, &declarative_detail_current(case))]
    }

    async fn cached_declarative(temp: &Temp, case: &str) -> (Paths, Arc<MemoryDeviceStore>) {
        let blob = declarative_blob(case);
        let store = seeded_store(Some(DEVICE_ID));
        let stub = Stub::start(vec![
            Reply::json(200, &entitlement_reply_for("free", "granted", 1, None)),
            Reply::json(200, &declarative_detail_current(case)),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let paths = configured(temp, &stub.base);
        let state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&store));
        prepare_in(&state, LISTING_ID, 1).await.unwrap();
        (paths, store)
    }

    fn run_state(paths: Paths, store: Arc<MemoryDeviceStore>) -> Arc<AppState> {
        Arc::new(state_with_devices(paths, Some(session("session-token")), store))
    }

    fn set_policy(state: &AppState, name: &str, policy: Policy) {
        let mut permissions = state.life.permissions();
        permissions.set_policy(name, policy).unwrap();
        state.life.save_permissions(&permissions).unwrap();
    }

    #[derive(Clone)]
    struct DeclarativeTestPlatform {
        typed: Arc<Mutex<Vec<String>>>,
        activated: Arc<Mutex<Vec<String>>>,
    }

    impl DeclarativeTestPlatform {
        fn new() -> Self {
            Self { typed: Arc::new(Mutex::new(Vec::new())), activated: Arc::new(Mutex::new(Vec::new())) }
        }
    }

    impl crate::senses::Platform for DeclarativeTestPlatform {
        fn capture_screen(&self) -> Result<crate::senses::capture::ScreenFrame, String> {
            Err("unused".into())
        }
        fn capture_camera(&self) -> Result<crate::senses::capture::CameraFrame, String> {
            Err("unused".into())
        }
        fn foreground(&self) -> Option<crate::senses::capture::Foreground> {
            Some(crate::senses::capture::Foreground { app: "editor".into(), title: "Notes".into() })
        }
        fn focus_app(&self) -> Option<String> {
            Some("editor".into())
        }
        fn execute(&self, _action: &crate::senses::plan::DesktopAction, _cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
            Ok(())
        }
        fn release(&self) {}
        fn screen_available(&self) -> bool {
            false
        }
        fn camera_available(&self) -> bool {
            false
        }
        fn accessibility_available(&self) -> bool {
            true
        }
        fn find_control(
            &self,
            target: &crate::senses::accessibility::ControlTarget,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<Option<crate::senses::accessibility::AccessibleControl>, &'static str> {
            check()?;
            Ok(Some(crate::senses::accessibility::AccessibleControl {
                app: target.app.clone(),
                frame: target.frame.clone(),
                role: target.role.clone(),
                name: target.name.clone(),
                editable: true,
                secure: false,
                text: None,
            }))
        }
        fn activate_control(
            &self,
            target: &crate::senses::accessibility::ControlTarget,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<crate::senses::accessibility::ControlOutcome, &'static str> {
            check()?;
            self.activated.lock().unwrap().push(target.name.clone());
            Ok(crate::senses::accessibility::ControlOutcome { event: "activated" })
        }
        fn set_control_text(
            &self,
            target: &crate::senses::accessibility::ControlTarget,
            text: &str,
            check: crate::senses::accessibility::Check<'_>,
        ) -> Result<crate::senses::accessibility::ControlOutcome, &'static str> {
            check()?;
            self.typed.lock().unwrap().push(text.to_owned());
            let _ = target;
            Ok(crate::senses::accessibility::ControlOutcome { event: "text_set" })
        }
    }

    #[tokio::test]
    async fn declarative_plan_and_run_require_entitlement_and_execute_open_app_notify_done() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;
        let mut replies = run_replies("valid", "granted");
        replies.extend(run_replies("valid", "granted"));
        replies.extend(run_replies("valid", "granted"));
        let stub = Stub::start(replies).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths.clone(), Arc::clone(&store));

        let plan = run_plan_in(&state, LISTING_ID, 1).await.unwrap();
        let plan_json = serde_json::to_string(&plan).unwrap();
        assert_eq!(plan.skill_id, "marketplace-fixture-skill");
        assert_eq!(plan.entry, "open-notes");
        assert!(plan.actions.iter().any(|action| action.id == "open-notes"));
        assert!(plan.permissions.contains(&"apps.open".to_string()));
        let type_note = plan.actions.iter().find(|action| action.id == "type-note").unwrap();
        assert_eq!(type_note.type_text.len(), 1);
        assert_eq!(type_note.type_text[0].step, 1);
        assert_eq!(type_note.type_text[0].name, "Title");
        let plaintext = declarative_plaintext("valid");
        assert!(!plan_json.contains(&plaintext), "no artifact plaintext reaches the plan view");
        assert!(!plan_json.contains("stale-from-artifact"), "an embedded value is never exposed");

        // The default open_app policy is Ask: the first explicit Run asks with the existing approval shape.
        let offered = run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), false).await.unwrap();
        let MarketplaceRunOutcome::NeedsApproval { skill, arguments, details, .. } = offered else {
            panic!("open_app should ask under the default policy");
        };
        assert_eq!(skill, "marketplace_run");
        assert_eq!(details.action_id, "open-notes");
        assert!(details.reasons.contains(&"policy_ask"));
        assert_eq!(details.permissions, ["apps.open", "notify"]);
        assert!(!serde_json::to_string(&details).unwrap().contains(&plaintext));

        let launched = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = Arc::clone(&launched);
        state.workflows.set_launcher_for_test(move |app| {
            record.lock().unwrap().push(app.to_owned());
            Ok(())
        });
        let done = run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), true).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = done else { panic!("confirmed run should finish") };
        assert!(result.ok);
        assert_eq!(result.code, "run_done");
        assert_eq!(result.steps.iter().map(|step| step.kind).collect::<Vec<_>>(), ["open_app", "notify", "done"]);
        assert_eq!(result.notices[0].en, "Notes is open.");
        assert_eq!(result.done.as_ref().unwrap().en, "Notes opened.");
        assert_eq!(launched.lock().unwrap().as_slice(), ["org.gnome.TextEditor"]);
        assert!(files_containing(&temp.0, plaintext.as_bytes()).is_empty(), "plaintext never touches disk");
        let run_json = serde_json::to_string(&result).unwrap();
        assert!(!run_json.contains(&plaintext));
        assert!(!run_json.contains("stale-from-artifact"));
        let _ = (arguments, store);
    }

    #[tokio::test]
    async fn free_and_paid_runs_need_a_granted_entitlement_and_cached_checks_refuse_revoked_expired_yanked_tampered() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;

        // Paid and free both work only with an explicit granted row.
        let stub = Stub::start(vec![
            Reply::json(200, &entitlement_reply_for("paid", "granted", 1, None)),
            Reply::json(200, &declarative_detail_current("valid")),
            Reply::json(200, &entitlement_reply_for("free", "granted", 1, Some("2027-01-01T00:00:00+00:00"))),
            Reply::json(200, &declarative_detail_current("valid")),
        ])
        .await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths.clone(), Arc::clone(&store));
        assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap().skill_id, "marketplace-fixture-skill");
        assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap().skill_id, "marketplace-fixture-skill");
        drop(state);

        // Revoked and expired rows are refused even though the encrypted cache exists; only the
        // entitlement read runs and no key/artifact request is sent.
        for entitlement in ["revoked", "expired"] {
            let stub = Stub::start(vec![Reply::json(200, &entitlement_reply_for("paid", entitlement, 1, None))]).await;
            let _ = configured(&temp, &stub.base);
            let state = run_state(paths.clone(), Arc::clone(&store));
            assert_eq!(run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), false).await.unwrap_err().code, "entitlement_required");
            let requests = stub.requests();
            assert_eq!(requests.len(), 1, "{entitlement}: only the entitlement check");
            assert_eq!(requests[0].path, "/v1/marketplace/entitlements");
            assert!(paths.marketplace_cache_dir().join(LISTING_ID).join("1").join("artifact.bin").exists());
            drop(state);
        }

        // A yanked version is not in the listing detail; the cached artifact stays refused.
        let yanked_temp = Temp::new();
        let (yanked_paths, yanked_store) = cached_declarative(&yanked_temp, "valid").await;
        let stub = Stub::start(vec![
            Reply::json(200, &entitlement_reply_for("free", "granted", 1, None)),
            Reply::json(200, &declarative_detail("valid", vec![])),
        ])
        .await;
        let _ = configured(&yanked_temp, &stub.base);
        let state = run_state(yanked_paths, Arc::clone(&yanked_store));
        assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap_err().code, "not_found");
        drop(state);

        // Tampering with the cached encrypted bytes fails verification before any plaintext.
        let blob_path = paths.marketplace_cache_dir().join(LISTING_ID).join("1").join("artifact.bin");
        let mut blob = fs::read(&blob_path).unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        fs::write(&blob_path, &blob).unwrap();
        let stub = Stub::start(run_replies("valid", "granted")).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, Arc::clone(&store));
        assert_eq!(run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), false).await.unwrap_err().code, "artifact_verification_failed");
    }

    #[tokio::test]
    async fn invalid_manifests_unknown_permissions_and_unknown_steps_are_refused_before_running() {
        for (case, expected) in [
            ("unknown_permission", "permission_unknown"),
            ("unknown_step", "step_unknown"),
            ("bad_version", "manifest_version_unsupported"),
            ("permission_not_declared", "permission_not_declared"),
        ] {
            let temp = Temp::new();
            let (paths, store) = cached_declarative(&temp, case).await;
            let mut replies = run_replies(case, "granted");
            replies.extend(run_replies(case, "granted"));
            let stub = Stub::start(replies).await;
            let _ = configured(&temp, &stub.base);
            let state = run_state(paths, store);
            assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap_err().code, expected, "{case} plan");
            assert_eq!(run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), false).await.unwrap_err().code, expected, "{case} run");
        }
    }

    #[tokio::test]
    async fn sensitive_destructive_and_policy_denials_always_ask_or_refuse() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;
        let mut replies = Vec::new();
        for _ in 0..3 {
            replies.extend(run_replies("valid", "granted"));
        }
        let stub = Stub::start(replies).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);

        // Even with replay_workflow allowed, a money/risky target and a destructive target ask.
        set_policy(&state, "replay_workflow", Policy::Allow);
        for action in ["pay-bill", "delete-all"] {
            let outcome = run_in(&state, LISTING_ID, 1, action, BTreeMap::new(), false).await.unwrap();
            let MarketplaceRunOutcome::NeedsApproval { details, .. } = outcome else {
                panic!("{action} must ask even when the policy is Allow");
            };
            assert!(details.reasons.contains(&"sensitive_target"), "{action}: {:?}", details.reasons);
        }

        // A deny policy is final before any action is considered.
        set_policy(&state, "replay_workflow", Policy::Deny);
        assert_eq!(run_in(&state, LISTING_ID, 1, "pay-bill", BTreeMap::new(), false).await.unwrap_err().code, "denied");
    }

    #[tokio::test]
    async fn type_text_value_comes_only_from_the_run_form_and_is_never_persisted() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;
        let mut replies = Vec::new();
        for _ in 0..6 {
            replies.extend(run_replies("valid", "granted"));
        }
        let stub = Stub::start(replies).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        state
            .life
            .update_settings(|settings| {
                settings.privacy_mode = false;
                settings.senses.desktop = true;
                settings.senses.accessibility = true;
            })
            .unwrap();
        let platform = DeclarativeTestPlatform::new();
        state.senses.set_platform(Arc::new(platform.clone()));
        set_policy(&state, "replay_workflow", Policy::Allow);

        let mut values = BTreeMap::new();
        values.insert("1".into(), "typed only from the form".into());
        let outcome = run_in(&state, LISTING_ID, 1, "type-note", values.clone(), false).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = outcome else { panic!("allowed type action should finish") };
        assert!(result.ok, "{:?}", result.steps);
        assert_eq!(result.notices.len(), 1);
        assert_eq!(platform.typed.lock().unwrap().as_slice(), ["typed only from the form"], "the artifact's embedded value is ignored");
        let result_json = serde_json::to_string(&result).unwrap();
        assert!(!result_json.contains("typed only from the form"));
        assert!(!result_json.contains("stale-from-artifact"));
        assert!(files_containing(&temp.0, b"typed only from the form").is_empty());
        assert!(files_containing(&temp.0, b"stale-from-artifact").is_empty());

        // Under Ask, the pending approval binds a fingerprint, never the value; a different
        // value cannot confirm it, and the original value still can.
        set_policy(&state, "replay_workflow", Policy::Ask);
        let mut pending_values = BTreeMap::new();
        pending_values.insert("1".into(), "pending secret value".into());
        let offered = run_in(&state, LISTING_ID, 1, "type-note", pending_values.clone(), false).await.unwrap();
        let MarketplaceRunOutcome::NeedsApproval { arguments, .. } = offered else { panic!("ask policy should ask") };
        let offered_json = serde_json::to_string(&arguments).unwrap();
        assert!(!offered_json.contains("pending secret value"), "the value is not in the pending approval");
        assert!(!serde_json::to_string(&offered_json).unwrap().contains("pending secret value"));
        assert!(files_containing(&temp.0, b"pending secret value").is_empty());
        let mut other_values = BTreeMap::new();
        other_values.insert("1".into(), "different value".into());
        assert_eq!(run_in(&state, LISTING_ID, 1, "type-note", other_values, true).await.unwrap_err().code, "no_pending_approval");
        let confirmed = run_in(&state, LISTING_ID, 1, "type-note", pending_values, true).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = confirmed else { panic!("confirming the original value runs") };
        assert!(result.ok);
        assert_eq!(platform.typed.lock().unwrap().last().map(String::as_str), Some("pending secret value"));

        // Missing or extra value keys are refused before any request.
        let mut extra = BTreeMap::new();
        extra.insert("0".into(), "not a type_text step".into());
        assert_eq!(run_in(&state, LISTING_ID, 1, "type-note", extra, false).await.unwrap_err().code, "invalid_request");
        assert_eq!(run_in(&state, LISTING_ID, 1, "type-note", BTreeMap::new(), false).await.unwrap_err().code, "type_text_value_required");

        let plaintext = declarative_plaintext("valid");
        assert!(files_containing(&temp.0, plaintext.as_bytes()).is_empty(), "no artifact plaintext on disk");
        assert!(!serde_json::to_string(&state.life.notices().0).unwrap().contains(&plaintext));
    }

    #[tokio::test]
    async fn run_workflow_step_uses_only_a_saved_workflow_through_the_workflow_host() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;
        let mut replies = Vec::new();
        for _ in 0..2 {
            replies.extend(run_replies("valid", "granted"));
        }
        let stub = Stub::start(replies).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        state
            .life
            .update_settings(|settings| {
                settings.privacy_mode = false;
                settings.senses.desktop = true;
            })
            .unwrap();

        // Without a saved workflow the step is refused visibly.
        set_policy(&state, "replay_workflow", Policy::Allow);
        assert_eq!(run_in(&state, LISTING_ID, 1, "run-routine", BTreeMap::new(), false).await.unwrap_err().code, "unknown_workflow");

        state
            .life
            .record_workflow_steps(
                "Morning",
                vec![
                    buddy_core::workflow::WorkflowStep::Manual { app: "editor".into(), note: "Review the notes".into() },
                    buddy_core::workflow::WorkflowStep::Manual { app: "browser".into(), note: "Check the tasks".into() },
                ],
            )
            .unwrap();
        let outcome = run_in(&state, LISTING_ID, 1, "run-routine", BTreeMap::new(), false).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = outcome else { panic!("allowed workflow step should finish") };
        assert!(result.ok, "{:?}", result.steps);
        assert_eq!(result.steps[0].kind, "run_workflow");
        assert!(state.workflows.is_active(), "the existing workflow host started the saved routine");
        // Stop and wait for the background replay to observe the stop so no task outlives the test.
        assert!(state.workflows.stop());
        for _ in 0..100 {
            if !state.workflows.is_active() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!state.workflows.is_active());
    }

    #[tokio::test]
    async fn run_refuses_unknown_action_and_never_prepared_without_cache() {
        let temp = Temp::new();
        let paths = temp.paths();
        let store = seeded_store(Some(DEVICE_ID));
        let stub = Stub::start(run_replies("valid", "granted")).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        assert_eq!(run_in(&state, LISTING_ID, 1, "open-notes", BTreeMap::new(), false).await.unwrap_err().code, "not_prepared");
    }

    #[tokio::test]
    async fn run_refuses_unknown_action() {
        let temp = Temp::new();
        let (paths, store) = cached_declarative(&temp, "valid").await;
        let stub = Stub::start(run_replies("valid", "granted")).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        assert_eq!(run_in(&state, LISTING_ID, 1, "not-an-action", BTreeMap::new(), false).await.unwrap_err().code, "unknown_action");
    }

    #[tokio::test]
    async fn marketplace_error_already_owned_reason_maps_to_the_stable_code() {
        let stub = Stub::start(vec![Reply::json(
            400,
            r#"{"error":{"code":"invalid_request","message":"raw message","metadata":{"reason":"already_owned"}}}"#,
        )])
        .await;
        let temp = Temp::new();
        let paths = configured(&temp, &stub.base);
        let state = AppState::new(paths, Some(session("session-token"))).unwrap();
        assert_eq!(catalog_in(&state, None, None, None, None).await.unwrap_err().code, "already_owned");
    }

    fn private_key_base64_of_fixture(device_private_hex: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(hex_bytes(device_private_hex))
    }
    // ---------- executable version-2 execution tests ----------

    const V2_NORMAL: &[u8] = include_bytes!("../../../crates/skill-runtime/tests/fixtures/normal.wasm");
    const V2_FORBIDDEN_EXTRA: &[u8] = include_bytes!("../../../crates/skill-runtime/tests/fixtures/forbidden_extra.wasm");
    const V2_LOOP: &[u8] = include_bytes!("../../../crates/skill-runtime/tests/fixtures/loop_guest.wasm");

    fn hex_encode(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    fn test_sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        hex_encode(&Sha256::digest(bytes))
    }

    fn v2_manifest(component: &[u8], skill_id: &str, permissions: &[&str], actions: serde_json::Value) -> serde_json::Value {
        let entry = actions[0]["id"].as_str().expect("an executable action id");
        serde_json::json!({
            "manifest_version": 2,
            "runtime": "wasm-component",
            "skill_id": skill_id,
            "entry": entry,
            "permissions": permissions,
            "limits": { "timeout_ms": 5000, "memory_mib": 64, "output_bytes": 65536 },
            "actions": actions,
            "component": {
                "format": "gr-wasm-component-v1",
                "world": "buddy:skill/run@1.0.0",
                "sha256": test_sha256_hex(component),
                "size": component.len()
            }
        })
    }

    fn v2_actions(inputs: serde_json::Value) -> serde_json::Value {
        serde_json::json!([{ "id": "main", "label": { "en": "Run fixture", "fa": "اجرای نمونه" }, "inputs": inputs }])
    }

    fn v2_typed_inputs() -> serde_json::Value {
        serde_json::json!([
            { "id": "text", "label": { "en": "Text", "fa": "متن" }, "kind": "text", "required": true, "max_chars": 16 },
            { "id": "mode", "label": { "en": "Mode", "fa": "حالت" }, "kind": "choice", "required": false, "values": ["short", "long"] }
        ])
    }

    fn encrypt_v2_plaintext(plaintext: &[u8]) -> Vec<u8> {
        use hmac::{Hmac, KeyInit, Mac};
        type HmacSha256 = Hmac<sha2::Sha256>;
        let key = hex_bytes(fixture()["content_key"].as_str().unwrap());
        let nonce = [0x42u8; 16];
        let mut cipher = Vec::with_capacity(plaintext.len());
        let mut counter: u64 = 0;
        let mut pos = 0;
        while pos < plaintext.len() {
            let mut mac = HmacSha256::new_from_slice(&key).unwrap();
            mac.update(b"stream");
            mac.update(&nonce);
            mac.update(&counter.to_be_bytes());
            let block = mac.finalize().into_bytes();
            let take = (plaintext.len() - pos).min(block.len());
            for index in 0..take {
                cipher.push(plaintext[pos + index] ^ block[index]);
            }
            pos += take;
            counter += 1;
        }
        let mut mac = HmacSha256::new_from_slice(&key).unwrap();
        mac.update(b"tag");
        mac.update(&nonce);
        mac.update(&cipher);
        let tag = mac.finalize().into_bytes();
        let mut blob = Vec::with_capacity(16 + 32 + cipher.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&tag);
        blob.extend_from_slice(&cipher);
        blob
    }

    fn v2_version_value(manifest: &serde_json::Value, blob: &[u8], version: u32) -> serde_json::Value {
        let skill_id = manifest["skill_id"].as_str().unwrap();
        let hash = gateway_marketplace::artifact_hash(blob);
        let seed = hex_bytes(fixture()["signing_seed"].as_str().unwrap());
        let keypair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
        let canonical = gateway_marketplace::canonical_signing_bytes(skill_id, version, manifest, &hash).unwrap();
        let signature = hex_encode(keypair.sign(&canonical).as_ref());
        serde_json::json!({
            "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "version": version,
            "manifest": manifest,
            "artifact_hash": hash,
            "artifact_size": blob.len(),
            "encryption": { "algorithm": "hmac-ctr-v1", "key_id": KEY_ID, "key_algorithm": "x25519-hmac-ctr-v1" },
            "signature": signature,
            "signing_key": fixture()["signing_key"],
            "review_status": "approved",
            "changelog": "first",
            "min_buddy_version": "",
            "published_at": "2026-12-25T10:00:00+00:00"
        })
    }

    fn v2_detail(manifest: &serde_json::Value, version: u32, versions: Vec<serde_json::Value>) -> String {
        let detail = serde_json::json!({
            "id": LISTING_ID,
            "skill_id": manifest["skill_id"],
            "title": "Executable fixture",
            "description": "A described executable skill",
            "publisher": { "id": "22222222-2222-4222-8222-222222222222", "display_name": "Official", "kind": "official" },
            "pricing": "free",
            "price_micro": 0,
            "currency": "EUR",
            "version": version,
            "permissions": manifest.get("permissions").cloned().unwrap_or_else(|| serde_json::json!([])),
            "min_buddy_version": "",
            "changelog": "first",
            "official": true,
            "versions": versions
        });
        data(&detail.to_string())
    }

    fn v2_entitlement_reply(skill_id: &str, version: u32) -> String {
        let row = serde_json::json!({
            "id": ENTITLEMENT_ID,
            "listing_id": LISTING_ID,
            "skill_id": skill_id,
            "title": "Executable fixture",
            "version": version,
            "kind": "free",
            "state": "granted",
            "granted_at": "2026-12-25T10:00:00+00:00",
            "expires_at": null
        });
        data(&format!("[{row}]"))
    }

    fn v2_replies(manifest: &serde_json::Value, version: &serde_json::Value, count: usize) -> Vec<Reply> {
        let skill_id = manifest["skill_id"].as_str().unwrap();
        let detail = v2_detail(manifest, 1, vec![version.clone()]);
        let mut replies = Vec::with_capacity(count * 2);
        for _ in 0..count {
            replies.push(Reply::json(200, &v2_entitlement_reply(skill_id, 1)));
            replies.push(Reply::json(200, &detail));
        }
        replies
    }

    fn build_v2_fixture(
        component: &[u8],
        skill_id: &str,
        permissions: &[&str],
        actions: serde_json::Value,
        container_override: Option<Vec<u8>>,
    ) -> (serde_json::Value, Vec<u8>, serde_json::Value) {
        let manifest = v2_manifest(component, skill_id, permissions, actions);
        let parsed = gateway_marketplace::parse_executable_manifest_value(&manifest).unwrap();
        let container = container_override.unwrap_or_else(|| gateway_marketplace::build_executable_container(&parsed, component).unwrap());
        let blob = encrypt_v2_plaintext(&container);
        let version = v2_version_value(&manifest, &blob, 1);
        (manifest, blob, version)
    }

    async fn cache_v2(temp: &Temp, manifest: &serde_json::Value, blob: &[u8], version: &serde_json::Value) -> (Paths, Arc<MemoryDeviceStore>) {
        let skill_id = manifest["skill_id"].as_str().unwrap();
        let store = seeded_store(Some(DEVICE_ID));
        let stub = Stub::start(vec![
            Reply::json(200, &v2_entitlement_reply(skill_id, 1)),
            Reply::json(200, &v2_detail(manifest, 1, vec![version.clone()])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(blob),
        ])
        .await;
        let paths = configured(temp, &stub.base);
        let state = state_with_devices(paths.clone(), Some(session("session-token")), Arc::clone(&store));
        prepare_in(&state, LISTING_ID, 1).await.unwrap();
        (paths, store)
    }

    #[tokio::test]
    async fn executable_plan_and_run_require_confirmation_and_keep_views_clean() {
        let temp = Temp::new();
        let (manifest, blob, version) = build_v2_fixture(V2_NORMAL, "marketplace-fixture-skill", &["notify"], v2_actions(v2_typed_inputs()), None);
        let (paths, store) = cache_v2(&temp, &manifest, &blob, &version).await;
        let stub = Stub::start(v2_replies(&manifest, &version, 4)).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);

        let plan = run_plan_in(&state, LISTING_ID, 1).await.unwrap();
        assert!(plan.executable);
        let limits = plan.limits.as_ref().expect("executable limits");
        assert_eq!((limits.timeout_ms, limits.memory_mib, limits.output_bytes), (5000, 64, 65536));
        assert_eq!(plan.permissions, ["notify"]);
        let action = &plan.actions[0];
        assert_eq!(action.id, "main");
        assert_eq!(action.inputs.len(), 2);
        assert_eq!(action.inputs[0].id, "text");
        assert_eq!(action.inputs[0].kind, "text");
        assert_eq!(action.inputs[0].max_chars, Some(16));
        assert!(action.inputs[0].required);
        assert_eq!(action.inputs[1].id, "mode");
        assert_eq!(action.inputs[1].kind, "choice");
        assert_eq!(action.inputs[1].values, ["short", "long"]);
        let plan_json = serde_json::to_string(&plan).unwrap();
        assert!(!plan_json.contains(&test_sha256_hex(V2_NORMAL)), "no component hash in the plan");
        assert!(!plan_json.contains("hello from skill"));

        let secret = "form-secret-1";
        let mut values = BTreeMap::new();
        values.insert("text".into(), secret.into());
        values.insert("mode".into(), "short".into());
        let offered = run_in(&state, LISTING_ID, 1, "main", values.clone(), false).await.unwrap();
        let MarketplaceRunOutcome::NeedsApproval { skill, arguments, details, .. } = offered else {
            panic!("an unconfirmed executable run must ask");
        };
        assert_eq!(skill, "marketplace_run");
        assert_eq!(details.action_id, "main");
        assert_eq!(details.label.en, "Run fixture");
        assert_eq!(details.permissions, ["notify"]);
        assert!(details.reasons.contains(&"executable_run"));
        assert!(details.reasons.contains(&"policy_ask"));
        assert_eq!(arguments["values_fingerprint"].as_str().unwrap().len(), 64);
        assert!(!serde_json::to_string(&arguments).unwrap().contains(secret));
        assert!(!serde_json::to_string(&details).unwrap().contains(secret));
        assert!(state.marketplace.active_stop.lock().unwrap().is_none(), "no executable run started before confirmation");

        let mut changed = values.clone();
        changed.insert("text".into(), "other-value".into());
        assert_eq!(run_in(&state, LISTING_ID, 1, "main", changed, true).await.unwrap_err().code, "no_pending_approval");

        let done = run_in(&state, LISTING_ID, 1, "main", values, true).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = done else { panic!("confirmed executable run should finish") };
        assert!(result.ok);
        assert_eq!(result.code, "run_done");
        assert_eq!(result.data.as_deref(), Some("result"));
        assert_eq!(result.done.as_ref().unwrap().en, "Done");
        assert_eq!(result.done.as_ref().unwrap().fa, "انجام شد");
        assert_eq!(result.notices.len(), 1);
        assert_eq!(result.notices[0].en, "hello from skill");
        assert!(state.marketplace.active_stop.lock().unwrap().is_none(), "the stop slot clears when the run ends");
        let run_json = serde_json::to_string(&result).unwrap();
        assert!(!run_json.contains(secret), "no Run-form value reaches the result view");
        assert!(!run_json.contains("hello from skill\x1b"));

        let journal = state.life.recent_journal(20).unwrap();
        let entry = journal.iter().find(|row| row["kind"] == "marketplace_skill_ran").expect("executable run journal entry");
        assert_eq!(entry["data"]["code"], "run_done");
        assert_eq!(entry["data"]["host_calls"], 1);
        assert_eq!(entry["data"]["notify_count"], 1);
        assert!(!entry.to_string().contains(secret));
        assert!(files_containing(&temp.0, secret.as_bytes()).is_empty(), "no Run-form value touches disk");
        assert!(files_containing(&temp.0, b"hello from skill").is_empty(), "no component plaintext touches disk");
    }

    #[tokio::test]
    async fn executable_invalid_manifest_or_container_is_skill_invalid_before_execution() {
        // A container whose magic is tampered decrypts and verifies as a version, then refuses
        // with the stable skill_invalid code before compile or run.
        let temp = Temp::new();
        let manifest = v2_manifest(V2_NORMAL, "marketplace-fixture-skill", &["notify"], v2_actions(v2_actions_inputs_none()));
        let parsed = gateway_marketplace::parse_executable_manifest_value(&manifest).unwrap();
        let mut container = gateway_marketplace::build_executable_container(&parsed, V2_NORMAL).unwrap();
        container[0] = b'X';
        let (manifest, blob, version) =
            build_v2_fixture(V2_NORMAL, "marketplace-fixture-skill", &["notify"], v2_actions(v2_actions_inputs_none()), Some(container));
        let (paths, store) = cache_v2(&temp, &manifest, &blob, &version).await;
        let stub = Stub::start(v2_replies(&manifest, &version, 3)).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap_err().code, "skill_invalid");
        assert_eq!(run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), false).await.unwrap_err().code, "skill_invalid");
        assert!(state.marketplace.active_stop.lock().unwrap().is_none());
        assert!(state.life.recent_journal(20).unwrap().iter().all(|row| row["kind"] != "marketplace_skill_ran"));
        drop(state);

        // A version-2 manifest that is missing required fields refuses with skill_invalid too,
        // even when its signature, hash and cache are valid.
        let bad_temp = Temp::new();
        let bad_manifest = serde_json::json!({
            "manifest_version": 2,
            "runtime": "wasm-component",
            "skill_id": "marketplace-fixture-skill"
        });
        let blob = encrypt_v2_plaintext(b"not a container");
        let version = v2_version_value(&bad_manifest, &blob, 1);
        let store = seeded_store(Some(DEVICE_ID));
        let prepare_stub = Stub::start(vec![
            Reply::json(200, &v2_entitlement_reply("marketplace-fixture-skill", 1)),
            Reply::json(200, &v2_detail(&bad_manifest, 1, vec![version.clone()])),
            Reply::json(200, &wrapped_reply()),
            artifact_reply(&blob),
        ])
        .await;
        let bad_paths = configured(&bad_temp, &prepare_stub.base);
        let prepare_state = state_with_devices(bad_paths.clone(), Some(session("session-token")), Arc::clone(&store));
        prepare_in(&prepare_state, LISTING_ID, 1).await.unwrap();
        drop(prepare_state);
        let run_stub = Stub::start(v2_replies(&bad_manifest, &version, 2)).await;
        let _ = configured(&bad_temp, &run_stub.base);
        let state = Arc::new(state_with_devices(bad_paths, Some(session("session-token")), store));
        assert_eq!(run_plan_in(&state, LISTING_ID, 1).await.unwrap_err().code, "skill_invalid");
        assert_eq!(run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), false).await.unwrap_err().code, "skill_invalid");
    }

    fn v2_actions_inputs_none() -> serde_json::Value {
        serde_json::json!([])
    }

    #[tokio::test]
    async fn executable_policy_deny_refuses_before_approval_or_execution() {
        let temp = Temp::new();
        let (manifest, blob, version) =
            build_v2_fixture(V2_NORMAL, "marketplace-fixture-skill", &["notify", "apps.open"], v2_actions(v2_actions_inputs_none()), None);
        let (paths, store) = cache_v2(&temp, &manifest, &blob, &version).await;
        let stub = Stub::start(v2_replies(&manifest, &version, 2)).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);
        set_policy(&state, "open_app", Policy::Deny);
        assert_eq!(run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), false).await.unwrap_err().code, "denied");
        assert_eq!(run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), true).await.unwrap_err().code, "denied");
        assert!(state.marketplace.active_stop.lock().unwrap().is_none());
        assert!(state.life.recent_journal(20).unwrap().iter().all(|row| row["kind"] != "marketplace_skill_ran"));
    }

    #[tokio::test]
    async fn executable_unconfirmed_run_never_compiles_and_runtime_refusals_map_to_result_codes() {
        let temp = Temp::new();
        let (manifest, blob, version) =
            build_v2_fixture(V2_FORBIDDEN_EXTRA, "marketplace-fixture-skill", &["notify"], v2_actions(v2_actions_inputs_none()), None);
        let (paths, store) = cache_v2(&temp, &manifest, &blob, &version).await;
        let stub = Stub::start(v2_replies(&manifest, &version, 2)).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);

        let offered = run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), false).await.unwrap();
        assert!(matches!(offered, MarketplaceRunOutcome::NeedsApproval { .. }), "no component is compiled before confirmation");
        let done = run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), true).await.unwrap();
        let MarketplaceRunOutcome::Done { result } = done else { panic!("runtime refusal maps to a result view") };
        assert!(!result.ok);
        assert_eq!(result.code, "runtime_import_refused");
        assert!(result.data.is_none());
        assert!(state.marketplace.active_stop.lock().unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn executable_stop_command_reports_stopped_by_person() {
        let temp = Temp::new();
        let (manifest, blob, version) = build_v2_fixture(V2_LOOP, "marketplace-fixture-skill", &[], v2_actions(v2_actions_inputs_none()), None);
        let (paths, store) = cache_v2(&temp, &manifest, &blob, &version).await;
        let stub = Stub::start(v2_replies(&manifest, &version, 2)).await;
        let _ = configured(&temp, &stub.base);
        let state = run_state(paths, store);

        let offered = run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), false).await.unwrap();
        assert!(matches!(offered, MarketplaceRunOutcome::NeedsApproval { .. }));
        let stop_state = Arc::clone(&state);
        let stopper = tokio::spawn(async move {
            for _ in 0..800 {
                if stop_state.marketplace.stop_executable_run() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            false
        });
        let done = run_in(&state, LISTING_ID, 1, "main", BTreeMap::new(), true).await.unwrap();
        assert!(stopper.await.unwrap(), "the Stop command reached the active run");
        let MarketplaceRunOutcome::Done { result } = done else { panic!("stop maps to a result view") };
        assert!(!result.ok);
        assert_eq!(result.code, "stopped_by_person");
        assert!(state.marketplace.active_stop.lock().unwrap().is_none(), "the Stop slot is cleared after the run");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn executable_host_refuses_blocked_targets_writes_and_outside_folders() {
        let temp = Temp::new();
        let paths = temp.paths();
        let state = Arc::new(AppState::new(paths, None).unwrap());
        let values = BTreeMap::from([("title".to_string(), "person value".to_string())]);
        let mut host = ExecutableHost {
            state: Arc::clone(&state),
            handle: tokio::runtime::Handle::current(),
            values,
            notices: Arc::new(Mutex::new(Vec::new())),
        };

        let blocked = host.open_app("keepassxc").unwrap_err();
        assert!(blocked.fatal);
        assert_eq!(blocked.code, "blocked_target");
        let risky = host.open_app("bank").unwrap_err();
        assert!(risky.fatal);
        assert_eq!(risky.code, "sensitive_target");

        let password = SkillControlTarget { app: "editor".into(), frame: "Notes".into(), role: "password".into(), name: "Password".into() };
        assert_eq!(host.activate_control(&password).unwrap_err().code, "blocked_target");
        let risky_target = SkillControlTarget { app: "bank".into(), frame: "Payment".into(), role: "button".into(), name: "Pay".into() };
        assert_eq!(host.activate_control(&risky_target).unwrap_err().code, "sensitive_target");
        let normal_target = SkillControlTarget { app: "editor".into(), frame: "Notes".into(), role: "text".into(), name: "Title".into() };
        let missing = host.type_text(&normal_target, "missing").unwrap_err();
        assert!(missing.fatal);
        assert_eq!(missing.code, "type_text_value_required");

        state
            .life
            .record_workflow_steps("Risky routine", vec![buddy_core::workflow::WorkflowStep::Manual { app: "bank".into(), note: "Pay".into() }])
            .unwrap();
        assert_eq!(host.run_workflow("Risky routine").unwrap_err().code, "sensitive_target");
        state
            .life
            .record_workflow_steps(
                "Blocked routine",
                vec![buddy_core::workflow::WorkflowStep::Manual { app: "gnome-terminal".into(), note: "Shell".into() }],
            )
            .unwrap();
        assert_eq!(host.run_workflow("Blocked routine").unwrap_err().code, "blocked_target");
        assert_eq!(host.run_workflow("missing routine").unwrap_err().code, "unknown_workflow");

        let outside = temp.0.join("outside.txt");
        fs::write(&outside, "private").unwrap();
        let outside_error = host.read_file(&outside.display().to_string()).unwrap_err();
        assert!(outside_error.fatal);
        assert_eq!(outside_error.code, "outside_folders");

        let allowed = temp.0.join("allowed");
        fs::create_dir_all(&allowed).unwrap();
        fs::write(allowed.join("note.txt"), "allowed text").unwrap();
        fs::write(allowed.join("big.txt"), "x".repeat(20_001)).unwrap();
        let mut permissions = state.life.permissions();
        permissions.add_folder(&allowed).unwrap();
        state.life.save_permissions(&permissions).unwrap();
        let read = host.read_file(&allowed.join("note.txt").display().to_string()).unwrap();
        assert_eq!(read.contents, "allowed text");
        assert_eq!(host.read_file(&allowed.join("big.txt").display().to_string()).unwrap_err().code, "call_limit");

        let target = allowed.join("written.txt");
        let write_error = host.write_file(&target.display().to_string(), "never written").unwrap_err();
        assert!(write_error.fatal);
        assert_eq!(write_error.code, "approval_required");
        assert!(!target.exists(), "a write is refused closed without fresh approval");

        host.notify("hello\x1b[31m!\x07").unwrap();
        assert_eq!(host.notices.lock().unwrap().as_slice(), ["hello!"]);
    }

    #[test]
    fn executable_host_read_file_needs_no_async_runtime_for_checks_only() {
        // Focused synchronization check for the pure refusal path; the async tests above cover
        // runs, Stop and host refusals. This documents that the host bridge keeps stable codes.
        assert_eq!(stable_runtime_code("stopped_by_person"), "stopped_by_person");
        assert_eq!(stable_runtime_code("bad code with spaces"), "skill_crashed");
    }
}
