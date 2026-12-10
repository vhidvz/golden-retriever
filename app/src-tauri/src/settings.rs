//! Connection settings: where the two gateways are and which contract they speak.
//!
//! They live in one JSON file the person (or an installer) provides, never in the code. A
//! missing file or section means "not set up"; a present but wrong one means "invalid", with
//! the reason logged. There are no built-in defaults, so nothing can look connected that is
//! not. Credentials never go in this file: the account session supplies them.

use crate::log::{info, warning};
use buddy_account::{AccountSession, Cents, SecretToken, TopUpLimits};
use gateway_models::{ModelGateway, ModelGatewayConfig};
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
    pub payments: Setup,
    pub payment_gateway: Option<Arc<PaymentGateway>>,
    pub top_up: TopUpLimits,
}

/// A development session from the environment, until sign-in exists (requirements OQ-1).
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
            payments: Setup::NotConfigured,
            payment_gateway: None,
            top_up: TopUpLimits::default(),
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
                return out;
            }
        };
        if let Some(section) = parsed.model_gateway {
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
        assert!(c.model_gateway.is_none() && c.payment_gateway.is_none());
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
}
