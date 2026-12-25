//! Connection settings for the marketplace.
//!
//! The marketplace has no separate address: it uses the shared model gateway's `base_url`.
//! The URL rules are the model gateway's own ([`gateway_models::validate_base_url`]): HTTPS,
//! or plain HTTP to this computer only, with documentation placeholder hosts refused. A
//! missing section is **not configured**, a malformed one is **invalid**, and a well-formed
//! one is **configured** — never "connected", which is a separate observation. Credentials
//! never live here; the account session supplies the bearer token in memory.

use gateway_models::{SUPPORTED_CONTRACTS, validate_base_url};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use thiserror::Error;
use url::{Host, Url};

/// How far the marketplace's shared connection is set up, as the interface sees it. The shape
/// matches the app's `Setup` for the two gateways.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Setup {
    NotConfigured,
    Invalid { reason: String },
    Configured,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("the shared model-gateway base URL is missing")]
    MissingBaseUrl,
    #[error("the shared model-gateway base URL is not a valid URL")]
    InvalidUrl,
    #[error("the shared model-gateway base URL must use https unless it points at this computer")]
    InsecureScheme,
    #[error("the shared model-gateway base URL is a documentation placeholder, not a real server")]
    PlaceholderHost,
    #[error("contract version {0:?} is not supported by this build")]
    UnsupportedContract(String),
    #[error("the shared model-gateway section is not a JSON object of the expected shape")]
    InvalidSection,
    #[error("the shared model-gateway section is not valid JSON")]
    InvalidJson,
    #[error("the shared model-gateway section carries unknown field {0:?}")]
    UnknownField(String),
}

impl ConfigError {
    /// Stable reason code for [`Setup::Invalid`]; never a raw serde or URL message.
    pub fn code(&self) -> &'static str {
        match self {
            ConfigError::MissingBaseUrl => "missing_base_url",
            ConfigError::InvalidUrl => "invalid_url",
            ConfigError::InsecureScheme => "insecure_scheme",
            ConfigError::PlaceholderHost => "placeholder_host",
            ConfigError::UnsupportedContract(_) => "unsupported_contract",
            ConfigError::InvalidSection => "invalid_section",
            ConfigError::InvalidJson => "invalid_json",
            ConfigError::UnknownField(_) => "unknown_field",
        }
    }
}

impl From<gateway_models::ConfigError> for ConfigError {
    fn from(error: gateway_models::ConfigError) -> Self {
        match error {
            gateway_models::ConfigError::InvalidUrl => ConfigError::InvalidUrl,
            gateway_models::ConfigError::InsecureScheme => ConfigError::InsecureScheme,
            gateway_models::ConfigError::PlaceholderHost => ConfigError::PlaceholderHost,
            gateway_models::ConfigError::UnsupportedContract(version) => ConfigError::UnsupportedContract(version),
        }
    }
}

/// The shared `model_gateway` section of `gateways.json`, as far as the marketplace reads it.
/// Unknown fields are refused, matching the app's strict settings file parse. The marketplace
/// only needs `base_url`; `contract` is checked when present so a broken section cannot pass
/// for a marketplace connection, and `app_url` is the model gateway's attribution field.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedSection {
    pub base_url: String,
    #[serde(default)]
    pub contract: Option<String>,
    #[serde(default)]
    pub app_url: Option<String>,
}

#[derive(Clone)]
pub struct MarketplaceConfig {
    /// API root shared with the model gateway, e.g. `https://server.buddy.app/v1`. The
    /// marketplace paths (`marketplace/catalog`, ...) are appended to it.
    pub base_url: Url,
    /// The account session's bearer credential, kept in memory only. `None` allows only the
    /// public catalog; personal reads fail locally with `not_signed_in`.
    pub token: Option<String>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl fmt::Debug for MarketplaceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarketplaceConfig")
            .field("base_url", &self.base_url.as_str())
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl MarketplaceConfig {
    pub fn new(base_url: &str, token: Option<String>) -> Result<Self, ConfigError> {
        let base_url = validate_base_url(base_url)?;
        Ok(MarketplaceConfig {
            base_url,
            token: token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
        })
    }

    /// Build from the shared section. A missing or unsupported `contract` is refused just as
    /// the model gateway would refuse it.
    pub fn from_section(section: &SharedSection, token: Option<String>) -> Result<Self, ConfigError> {
        if let Some(contract) = section.contract.as_deref()
            && !SUPPORTED_CONTRACTS.contains(&contract)
        {
            return Err(ConfigError::UnsupportedContract(contract.to_owned()));
        }
        Self::new(&section.base_url, token)
    }

    /// `{base}/{path}` without losing a path prefix on the base.
    pub(crate) fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        let joined = format!("{}/{}", url.path().trim_end_matches('/'), path.trim_start_matches('/'));
        url.set_path(&joined);
        url
    }

    /// Loopback addresses bypass any system proxy: a proxy cannot reach this computer's ports.
    pub(crate) fn is_loopback(&self) -> bool {
        is_loopback(&self.base_url)
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Validate the shared `model_gateway` section and report the setup state. `None` means no
/// section was present: **not configured**, never a guess at an address.
pub fn setup_from_section(section: Option<&SharedSection>, token: Option<String>) -> (Setup, Option<MarketplaceConfig>) {
    let Some(section) = section else {
        return (Setup::NotConfigured, None);
    };
    match MarketplaceConfig::from_section(section, token) {
        Ok(config) => (Setup::Configured, Some(config)),
        Err(error) => setup_invalid(error),
    }
}

/// Parse and validate the shared section's JSON object. Unknown fields are refused; `None`,
/// blank text or JSON `null` reads **not configured**. This never logs or returns a raw
/// serde message or a value from the file.
pub fn setup_from_json(text: Option<&str>, token: Option<String>) -> (Setup, Option<MarketplaceConfig>) {
    let text = text.map(str::trim).filter(|text| !text.is_empty());
    let Some(text) = text else {
        return (Setup::NotConfigured, None);
    };
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return setup_invalid(ConfigError::InvalidJson),
    };
    if value.is_null() {
        return (Setup::NotConfigured, None);
    }
    let Some(object) = value.as_object() else {
        return setup_invalid(ConfigError::InvalidSection);
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "base_url" | "contract" | "app_url") {
            return setup_invalid(ConfigError::UnknownField(key.clone()));
        }
    }
    let Some(raw_base) = object.get("base_url") else {
        return setup_invalid(ConfigError::MissingBaseUrl);
    };
    let Some(base_url) = raw_base.as_str() else {
        return setup_invalid(ConfigError::InvalidSection);
    };
    let contract = match object.get("contract") {
        None => None,
        Some(value) => match value.as_str() {
            Some(contract) => Some(contract.to_owned()),
            None => return setup_invalid(ConfigError::InvalidSection),
        },
    };
    let section = SharedSection { base_url: base_url.to_owned(), contract, app_url: None };
    setup_from_section(Some(&section), token)
}

fn setup_invalid(error: ConfigError) -> (Setup, Option<MarketplaceConfig>) {
    (Setup::Invalid { reason: error.code().to_owned() }, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_section_or_null_is_not_configured() {
        assert_eq!(setup_from_section(None, None).0, Setup::NotConfigured);
        assert_eq!(setup_from_json(None, None).0, Setup::NotConfigured);
        assert_eq!(setup_from_json(Some("  "), None).0, Setup::NotConfigured);
        assert_eq!(setup_from_json(Some("null"), None).0, Setup::NotConfigured);
    }

    #[test]
    fn valid_shared_section_uses_gateway_url_rules() {
        for url in ["https://server.buddy.app/v1", "http://127.0.0.1:8080/v1", "http://localhost:8080/v1", "http://[::1]:8080/v1"] {
            let text = format!(r#"{{"base_url":"{url}","contract":"v1"}}"#);
            let (state, cfg) = setup_from_json(Some(&text), Some("session-token".into()));
            assert_eq!(state, Setup::Configured, "{url}");
            let cfg = cfg.expect("configured config");
            assert_eq!(cfg.base_url.as_str(), url);
            assert_eq!(cfg.token.as_deref(), Some("session-token"));
            assert!(!format!("{cfg:?}").contains("session-token"));
        }
    }

    #[test]
    fn invalid_addresses_and_unknown_fields_are_refused_with_stable_codes() {
        let cases = [
            (r#"{"base_url":"http://server.buddy.app/v1"}"#, "insecure_scheme"),
            (r#"{"base_url":"https://example.com/v1"}"#, "placeholder_host"),
            (r#"{"base_url":"https://api.example.org"}"#, "placeholder_host"),
            (r#"{"base_url":"https://gw.invalid"}"#, "placeholder_host"),
            (r#"{"base_url":"https://gw.test"}"#, "placeholder_host"),
            (r#"{"base_url":"not a url"}"#, "invalid_url"),
            (r#"{"base_url":"ftp://server.buddy.app"}"#, "invalid_url"),
            (r#"{"contract":"v1"}"#, "missing_base_url"),
            (r#"{"base_url":"https://server.buddy.app","api_key":"x"}"#, "unknown_field"),
            (r#"{"base_url":"https://server.buddy.app","contract":"v2"}"#, "unsupported_contract"),
            (r#"{"base_url":"https://server.buddy.app","extra":1}"#, "unknown_field"),
            (r#"["not an object"]"#, "invalid_section"),
            (r#"{"base_url":"#, "invalid_json"),
        ];
        for (text, code) in cases {
            let (state, cfg) = setup_from_json(Some(text), None);
            assert_eq!(state, Setup::Invalid { reason: code.to_owned() }, "{text}");
            assert!(cfg.is_none());
        }
    }

    #[test]
    fn a_blank_token_is_no_token_and_endpoint_keeps_the_base_path() {
        let cfg = MarketplaceConfig::new("https://server.buddy.app/api/v1/", Some("  ".into())).unwrap();
        assert!(cfg.token.is_none());
        assert_eq!(cfg.endpoint("marketplace/catalog").as_str(), "https://server.buddy.app/api/v1/marketplace/catalog");
        assert_eq!(cfg.endpoint("/marketplace/listings").as_str(), "https://server.buddy.app/api/v1/marketplace/listings");
        assert_eq!(
            MarketplaceConfig::new("http://server.buddy.app/v1", None).unwrap_err(),
            ConfigError::InsecureScheme,
            "the model gateway's https rule is reused"
        );
        assert!(MarketplaceConfig::new("http://127.0.0.1:9/v1", None).unwrap().is_loopback());
    }

    #[test]
    fn unknown_fields_are_also_refused_by_direct_section_deserialization() {
        let err = serde_json::from_str::<SharedSection>(r#"{"base_url":"https://server.buddy.app","api_key":"nope"}"#).unwrap_err();
        assert!(err.to_string().contains("unknown field"));
        let section: SharedSection = serde_json::from_str(r#"{"base_url":"https://server.buddy.app"}"#).unwrap();
        let (state, _) = setup_from_section(Some(&section), None);
        assert_eq!(state, Setup::Configured);
    }

    #[test]
    fn setup_serializes_like_the_app_setup_enum() {
        assert_eq!(serde_json::to_value(&Setup::NotConfigured).unwrap(), serde_json::json!({"state": "not_configured"}));
        assert_eq!(
            serde_json::to_value(&Setup::Invalid { reason: "placeholder_host".into() }).unwrap(),
            serde_json::json!({"state": "invalid", "reason": "placeholder_host"})
        );
        assert_eq!(serde_json::to_value(&Setup::Configured).unwrap(), serde_json::json!({"state": "configured"}));
    }
}
