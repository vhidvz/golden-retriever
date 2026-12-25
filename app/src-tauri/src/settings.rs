//! Connection settings: where the two gateways are and which contract they speak.
//!
//! They live in one JSON file the person (or an installer) provides, never in the code. A
//! missing file or section means "not set up"; a present but wrong one means "invalid", with
//! the reason logged. There are no built-in defaults, so nothing can look connected that is
//! not. Credentials never go in this file: the account session supplies them.

use crate::log::{info, warning};
use buddy_account::{AccountSession, Cents, SecretToken, TopUpLimits};
use buddy_identity::IdentityConfig;
use buddy_mcp::McpFile;
use gateway_models::{ModelGateway, ModelGatewayConfig, validate_base_url};
use gateway_payments::{PaymentGateway, PaymentGatewayConfig, PaymentSettings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Why a file that still carries plan prices or the top-up product is refused (D-009). The
/// sentence is logged; the interface words the `prices_moved_to_gateway` reason code.
pub const PRICES_MOVED_TO_GATEWAY: &str =
    "Prices now come from the payment gateway. Remove `plan_prices` and `top_up_product` from the settings file.";

/// How far a gateway is set up, as the interface sees it. `Configured` says only that the
/// settings are well formed; whether the service answers is reported separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Setup {
    NotConfigured,
    Invalid { reason: String },
    Configured,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    model_gateway: Option<ModelSection>,
    #[serde(default)]
    payment_gateway: Option<PaymentSection>,
    /// Where the person signs in (T4.2). A public client: no secret is ever configured here.
    #[serde(default)]
    identity: Option<IdentitySection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelSection {
    base_url: String,
    contract: String,
    /// Sent as attribution so the gateway can tell this app's traffic apart.
    #[serde(default)]
    app_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentitySection {
    /// The issuer root, e.g. `https://accounts.buddy.app/id`. The client appends the
    /// discovery path; a path here is kept.
    issuer: String,
    /// The registered public client id. There is no client secret (D-015).
    client_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaymentSection {
    base_url: String,
    api_version: String,
    success_url: String,
    cancel_url: String,
    currency: String,
    #[serde(default)]
    top_up_min_cents: Option<i64>,
    #[serde(default)]
    top_up_max_cents: Option<i64>,
}

/// Everything read from the settings file and the session, with clients built for the parts
/// that are valid. Rebuilt whole on reload, so a half-applied change cannot exist.
pub struct Connections {
    pub file: PathBuf,
    pub file_exists: bool,
    pub models: Setup,
    pub model_gateway: Option<Arc<ModelGateway>>,
    /// The marketplace shares the model gateway's base URL (contracts/marketplace.md). Its own
    /// setup state keeps a missing section apart from an invalid one, with the client crate's
    /// stable reason codes.
    pub marketplace: gateway_marketplace::Setup,
    pub payments: Setup,
    pub payment_gateway: Option<Arc<PaymentGateway>>,
    pub top_up: TopUpLimits,
    pub identity: Setup,
    pub identity_config: Option<Arc<IdentityConfig>>,
}

/// The other applications' server file (D-028), as the interface sees it. A well-formed file is
/// **configured**; whether a server answers is the client's own state, observed separately.
#[derive(Clone, Debug, Serialize)]
pub struct McpSetup {
    pub file: PathBuf,
    pub file_exists: bool,
    pub state: Setup,
}

/// Reads `mcp.json` and validates it. A missing file is not set up; a broken one is invalid with
/// the registry's stable code, never with a raw message in the interface.
pub fn mcp_setup(path: &Path) -> McpSetup {
    let file_exists = path.exists();
    let state = match McpFile::load(path) {
        Ok(Some(_)) => Setup::Configured,
        Ok(None) => Setup::NotConfigured,
        Err(error) => {
            // The code only: a serde message can echo a value the person mistyped, and a
            // credential must never reach the log (contract §Credentials).
            warning!("the MCP settings are invalid (code {})", error.code);
            Setup::Invalid { reason: error.code.to_string() }
        }
    };
    McpSetup { file: path.to_owned(), file_exists, state }
}

/// A developer session from `BUDDY_ACCOUNT_*`: a labelled permanent override. While it is
/// set, sign-in and sign-out are disabled, nothing is stored, and refresh does not touch it.
/// The token stays in memory only.
pub fn session_from_env() -> Option<AccountSession> {
    let account_id = std::env::var("BUDDY_ACCOUNT_ID").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())?;
    let token = SecretToken::new(std::env::var("BUDDY_ACCOUNT_TOKEN").ok()?)?;
    Some(AccountSession { account_id, token })
}

impl Connections {
    pub fn load(file: &Path, session: Option<&AccountSession>) -> Connections {
        let token = session.map(|s| s.token.expose().to_owned());
        let mut out = Connections {
            file: file.to_owned(),
            file_exists: file.exists(),
            models: Setup::NotConfigured,
            model_gateway: None,
            marketplace: gateway_marketplace::Setup::NotConfigured,
            payments: Setup::NotConfigured,
            payment_gateway: None,
            top_up: TopUpLimits::default(),
            identity: Setup::NotConfigured,
            identity_config: None,
        };
        if !out.file_exists {
            info!("no connection settings at {}", file.display());
            return out;
        }
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(e) => {
                warning!("connection settings unreadable: {e}");
                let reason = Setup::Invalid { reason: "file".into() };
                out.models = reason.clone();
                out.payments = reason;
                out.marketplace = gateway_marketplace::Setup::Invalid { reason: "file".into() };
                return out;
            }
        };
        let (parsed, old_prices) = match parse(&text) {
            Ok(parsed) => parsed,
            Err(e) => {
                warning!("connection settings unreadable: {e}");
                let reason = Setup::Invalid { reason: "file".into() };
                out.models = reason.clone();
                out.payments = reason;
                out.marketplace = gateway_marketplace::Setup::Invalid { reason: "file".into() };
                return out;
            }
        };
        if let Some(section) = parsed.model_gateway {
            let shared = gateway_marketplace::SharedSection {
                base_url: section.base_url.clone(),
                contract: Some(section.contract.clone()),
                app_url: section.app_url.clone(),
            };
            out.marketplace = match gateway_marketplace::MarketplaceConfig::from_section(&shared, None) {
                Ok(_) => gateway_marketplace::Setup::Configured,
                Err(error) => gateway_marketplace::Setup::Invalid { reason: error.code().to_owned() },
            };
            match model_gateway(&section, token.clone()) {
                Ok(client) => {
                    out.models = Setup::Configured;
                    out.model_gateway = Some(Arc::new(client));
                }
                Err(reason) => {
                    warning!("model connection settings invalid: {reason}");
                    out.models = Setup::Invalid { reason };
                }
            }
        }
        if let Some(section) = parsed.identity {
            match identity_config(&section) {
                Ok(cfg) => {
                    out.identity = Setup::Configured;
                    out.identity_config = Some(Arc::new(cfg));
                }
                Err(reason) => {
                    warning!("identity connection settings invalid: {reason}");
                    out.identity = Setup::Invalid { reason: "identity".into() };
                }
            }
        }
        if let Some(section) = parsed.payment_gateway {
            if old_prices {
                // The rest of the section may be fine, but a file that still carries prices
                // is refused whole: silently ignoring them would sell at an unexpected price.
                warning!("payment connection settings invalid: {PRICES_MOVED_TO_GATEWAY}");
                out.payments = Setup::Invalid { reason: "prices_moved_to_gateway".into() };
            } else {
                match payment_gateway(&section, token) {
                    Ok((client, limits)) => {
                        out.payments = Setup::Configured;
                        out.payment_gateway = Some(Arc::new(client));
                        out.top_up = limits;
                    }
                    Err(reason) => {
                        warning!("payment connection settings invalid: {reason}");
                        out.payments = Setup::Invalid { reason };
                    }
                }
            }
        }
        out
    }
}

/// Reads the file, naming the two price keys that moved to the gateway before the strict
/// parse. Unknown keys are still refused by `File`'s `deny_unknown_fields`.
fn parse(text: &str) -> Result<(File, bool), String> {
    let mut value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut old_prices = false;
    if let Some(section) = value.get_mut("payment_gateway").and_then(|section| section.as_object_mut()) {
        old_prices = section.remove("plan_prices").is_some();
        old_prices |= section.remove("top_up_product").is_some();
    }
    let parsed = serde_json::from_value(value).map_err(|e| e.to_string())?;
    Ok((parsed, old_prices))
}

/// The sign-in connection: an issuer and a public client id, validated with the gateways'
/// own address rule (https, or plain http only to this computer; no documentation
/// placeholders). No secret is accepted here (D-015).
fn identity_config(s: &IdentitySection) -> Result<IdentityConfig, String> {
    let issuer = validate_base_url(&s.issuer).map_err(|e| e.to_string())?;
    let client_id = s.client_id.trim();
    if client_id.is_empty() {
        return Err("the client id is empty".into());
    }
    Ok(IdentityConfig { issuer, client_id: client_id.to_owned(), language: None })
}

fn model_gateway(s: &ModelSection, token: Option<String>) -> Result<ModelGateway, String> {
    let mut cfg = ModelGatewayConfig::new(&s.base_url, &s.contract, token).map_err(|e| e.to_string())?;
    cfg.app_title = Some("Golden Retriever".into());
    cfg.app_url = s.app_url.clone();
    ModelGateway::new(cfg).map_err(|e| e.detail)
}

fn payment_gateway(s: &PaymentSection, token: Option<String>) -> Result<(PaymentGateway, TopUpLimits), String> {
    let cfg = PaymentGatewayConfig::new(PaymentSettings {
        base_url: &s.base_url,
        api_version: &s.api_version,
        token,
        success_url: &s.success_url,
        cancel_url: &s.cancel_url,
        currency: &s.currency,
    })
    .map_err(|e| e.to_string())?;
    let defaults = TopUpLimits::default();
    let limits = TopUpLimits { min: s.top_up_min_cents.map_or(defaults.min, Cents), max: s.top_up_max_cents.map_or(defaults.max, Cents) };
    if limits.min.0 <= 0 || limits.max < limits.min {
        return Err("the top-up limits must be positive, with the minimum not above the maximum".into());
    }
    let client = PaymentGateway::new(cfg).map_err(|e| e.to_string())?;
    Ok((client, limits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(text: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("gr-settings-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("gateways.json");
        std::fs::write(&file, text).unwrap();
        (dir, file)
    }

    #[test]
    fn a_missing_file_means_nothing_is_set_up() {
        let c = Connections::load(Path::new("/nonexistent/gateways.json"), None);
        assert!(!c.file_exists);
        assert_eq!(c.models, Setup::NotConfigured);
        assert_eq!(c.payments, Setup::NotConfigured);
        assert_eq!(c.identity, Setup::NotConfigured);
        assert!(c.model_gateway.is_none() && c.payment_gateway.is_none() && c.identity_config.is_none());
    }

    // T4.2: the sign-in connection is its own section, validated like the others.
    #[test]
    fn a_well_formed_identity_section_is_configured() {
        let (dir, file) = write(r#"{ "identity": { "issuer": "http://127.0.0.1:9/id", "client_id": "golden-retriever-desktop" } }"#);
        let c = Connections::load(&file, None);
        assert_eq!(c.identity, Setup::Configured);
        let cfg = c.identity_config.as_ref().expect("a sign-in client");
        assert_eq!(cfg.issuer.as_str(), "http://127.0.0.1:9/id", "the issuer keeps its path");
        assert_eq!(cfg.client_id, "golden-retriever-desktop");
        assert_eq!(cfg.language, None, "the settings name no interface language");
        assert_eq!(c.models, Setup::NotConfigured, "one section does not configure another");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn placeholder_or_cleartext_issuers_are_invalid_not_configured() {
        for issuer in ["https://example.com/id", "http://id.buddy.app", "not a url", ""] {
            let (dir, file) = write(&format!(r#"{{ "identity": {{ "issuer": "{issuer}", "client_id": "golden-retriever-desktop" }} }}"#));
            let c = Connections::load(&file, None);
            assert!(matches!(c.identity, Setup::Invalid { .. }), "{issuer}: {:?}", c.identity);
            assert!(c.identity_config.is_none(), "{issuer}: nothing is built from an invalid issuer");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn an_empty_client_id_is_invalid_and_an_identity_secret_is_refused_whole() {
        let (dir, file) = write(r#"{ "identity": { "issuer": "http://127.0.0.1:9/id", "client_id": "   " } }"#);
        let c = Connections::load(&file, None);
        assert!(matches!(c.identity, Setup::Invalid { .. }), "{:?}", c.identity);
        assert!(c.identity_config.is_none());
        let _ = std::fs::remove_dir_all(dir);

        // A credential-looking key is not ignored: the whole file is refused, so no section
        // claims to be set up from a file this build does not fully understand.
        let (dir, file) = write(r#"{ "identity": { "issuer": "http://127.0.0.1:9/id", "client_id": "x", "client_secret": "y" } }"#);
        let c = Connections::load(&file, None);
        assert!(matches!(c.models, Setup::Invalid { .. }), "the file is unreadable: {:?}", c.models);
        assert_eq!(c.identity, Setup::NotConfigured);
        assert!(c.identity_config.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn placeholder_addresses_are_invalid_not_configured() {
        let (dir, file) = write(r#"{ "model_gateway": { "base_url": "https://gateway.example.com/api/v1", "contract": "v1" } }"#);
        let c = Connections::load(&file, None);
        assert!(matches!(c.models, Setup::Invalid { .. }), "{:?}", c.models);
        assert!(c.model_gateway.is_none());
        assert_eq!(c.payments, Setup::NotConfigured);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_well_formed_file_is_configured_but_not_claimed_reachable() {
        let (dir, file) = write(
            r#"{
              "model_gateway": { "base_url": "http://127.0.0.1:9/api/v1", "contract": "v1" },
              "payment_gateway": {
                "base_url": "http://127.0.0.1:9", "api_version": "2026-11-18.endive",
                "success_url": "http://127.0.0.1:9/done", "cancel_url": "http://127.0.0.1:9/cancel",
                "currency": "USD", "top_up_min_cents": 300
              }
            }"#,
        );
        let c = Connections::load(&file, None);
        assert_eq!(c.models, Setup::Configured);
        assert_eq!(c.payments, Setup::Configured);
        assert_eq!(c.top_up.min, Cents(300));
        let _ = std::fs::remove_dir_all(dir);
    }

    // Review Focus 4: an old file is refused with a reason the interface can word, and the
    // model section still loads.
    #[test]
    fn old_settings_with_plan_prices_are_invalid_with_a_reason() {
        for (key, value) in [("plan_prices", r#"{ "cloud_pass_1m": "price_1" }"#), ("top_up_product", r#""prod_1""#)] {
            let text = format!(
                r#"{{
                  "model_gateway": {{ "base_url": "http://127.0.0.1:9/api/v1", "contract": "v1" }},
                  "payment_gateway": {{
                    "base_url": "http://127.0.0.1:9", "api_version": "2026-11-18.endive",
                    "success_url": "http://127.0.0.1:9/done", "cancel_url": "http://127.0.0.1:9/cancel",
                    "currency": "USD", "{key}": {value}
                  }}
                }}"#
            );
            let (dir, file) = write(&text);
            let c = Connections::load(&file, None);
            assert_eq!(c.payments, Setup::Invalid { reason: "prices_moved_to_gateway".into() }, "{key}");
            assert!(c.payment_gateway.is_none(), "{key}: nothing is built from an old file");
            assert_eq!(c.models, Setup::Configured, "{key}: the model section is unaffected");
            let _ = std::fs::remove_dir_all(dir);
        }
        assert_eq!(
            PRICES_MOVED_TO_GATEWAY,
            "Prices now come from the payment gateway. Remove `plan_prices` and `top_up_product` from the settings file."
        );
    }

    #[test]
    fn unknown_keys_and_broken_json_are_invalid() {
        let (dir, file) = write(r#"{ "model_gateway": { "base_url": "http://127.0.0.1:9", "contract": "v1", "api_key": "x" } }"#);
        assert!(matches!(Connections::load(&file, None).models, Setup::Invalid { .. }), "a credential field is refused, not ignored");
        std::fs::write(&file, "{ not json").unwrap();
        let c = Connections::load(&file, None);
        assert!(matches!(c.models, Setup::Invalid { .. }) && matches!(c.payments, Setup::Invalid { .. }));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn mcp_file(name: &str, text: Option<&str>) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("gr-mcp-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mcp.json");
        if let Some(text) = text {
            std::fs::write(&file, text).unwrap();
        }
        (dir, file)
    }

    #[test]
    fn a_missing_mcp_file_reads_not_configured() {
        let (dir, file) = mcp_file("missing", None);
        let setup = mcp_setup(&file);
        assert!(!setup.file_exists);
        assert_eq!(setup.state, Setup::NotConfigured);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_well_formed_mcp_file_reads_configured() {
        let (dir, file) =
            mcp_file("good", Some(r#"{"servers":[{"name":"calendar","transport":{"kind":"stdio","command":"node","args":["server.mjs"]}}]}"#));
        let setup = mcp_setup(&file);
        assert!(setup.file_exists);
        assert_eq!(setup.state, Setup::Configured, "configured, not connected");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_invalid_mcp_file_reads_invalid_with_its_code() {
        let (dir, file) = mcp_file("invalid", Some(r#"{"servers":[{"name":"x","transport":{"kind":"websocket","url":"wss://mcp.acme.dev"}}]}"#));
        assert_eq!(mcp_setup(&file).state, Setup::Invalid { reason: "unknown_transport".into() });
        let _ = std::fs::remove_dir_all(dir);
    }
}
