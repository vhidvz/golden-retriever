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
//! **signed out**, while the public catalog can still be browsed. Artifact/key decryption,
//! local execution, paid checkout, publication and earnings belong to later slices.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::settings::{Connections, Setup as GatewaySetup};
use gateway_marketplace::{
    BUDDY_SLUG, CatalogFilter, CatalogRow, Entitlement, EntitlementKind, EntitlementState, ErrorKind, ListingDetail, MarketplaceClient,
    MarketplaceConfig, MarketplaceError, Pricing, PublisherKind, Setup, SharedSection, VersionPublic,
};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::State;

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
}

#[derive(Clone, Debug)]
struct Observation {
    source: String,
    reachable: bool,
    catalog_ok: Option<bool>,
}

/// The last observed reachability of the configured marketplace. It holds no credential and
/// lives in memory only; a changed shared address ignores an older observation.
#[derive(Default)]
pub struct MarketplaceHost {
    observation: Mutex<Option<Observation>>,
}

impl MarketplaceHost {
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
    }
}

fn clean_filter(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn listing_uuid(text: &str) -> Result<uuid::Uuid, CmdError> {
    uuid::Uuid::parse_str(text.trim()).map_err(|_| CmdError::new("invalid_request"))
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
    match client.entitlements().await {
        Ok(items) => {
            state.marketplace.record(&source, false, Ok(()));
            Ok(items.into_iter().map(entitlement_view).collect())
        }
        Err(error) => {
            state.marketplace.record(&source, false, Err(&error));
            log_failure("entitlements", &error);
            Err(cmd_error(&error))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use crate::skills::{Policy, SKILLS};
    use buddy_account::{AccountSession, SecretToken};
    use http_stub::{Reply, Stub};
    use std::fs;
    use std::path::PathBuf;

    const LISTING_ID: &str = "11111111-1111-4111-8111-111111111111";
    const ENTITLEMENT_ID: &str = "44444444-4444-4444-8444-444444444444";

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
            r#"[{{"id":"{ENTITLEMENT_ID}","listing_id":"{LISTING_ID}","skill_id":"catalog-skill","title":"Skill catalog-skill","version":1,"kind":"free","state":"granted","granted_at":"2026-12-25T10:00:00+00:00"}}]"#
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
}
