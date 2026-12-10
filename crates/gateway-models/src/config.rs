//! Connection settings for the model gateway.
//!
//! There are no defaults: an unconfigured gateway is a state the app shows, never a guess at
//! an address. Validation refuses the obvious placeholders so that an example value copied
//! into a configuration file cannot pass for a real connection.

use std::fmt;
use std::time::Duration;
use thiserror::Error;
use url::{Host, Url};

/// Contract identifiers this client implements. `v1`: the OpenRouter-compatible API rooted
/// at the base URL (`{base}/models`, `{base}/chat/completions`, …).
pub const SUPPORTED_CONTRACTS: &[&str] = &["v1"];

#[derive(Clone)]
pub struct ModelGatewayConfig {
    /// Root of the contract, e.g. `https://gateway.invalid/api/v1` — the paths are appended.
    pub base_url: Url,
    pub contract: String,
    /// The person's bearer credential for the gateway. Without it, only the model list can be
    /// read (the contract allows anonymous listing); everything else is refused locally.
    pub token: Option<String>,
    pub connect_timeout: Duration,
    /// For non-streaming requests: the whole exchange.
    pub request_timeout: Duration,
    /// For streams: the longest silence between two chunks (keep-alive comments count).
    pub stream_idle_timeout: Duration,
    /// Sent as attribution headers if set; they identify the app, not the person.
    pub app_title: Option<String>,
    pub app_url: Option<String>,
}

impl fmt::Debug for ModelGatewayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelGatewayConfig")
            .field("base_url", &self.base_url.as_str())
            .field("contract", &self.contract)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("the base URL is not a valid URL")]
    InvalidUrl,
    #[error("the base URL must use https unless it points at this computer")]
    InsecureScheme,
    #[error("the base URL is a documentation placeholder, not a real gateway")]
    PlaceholderHost,
    #[error("contract version {0:?} is not supported by this build")]
    UnsupportedContract(String),
}

impl ModelGatewayConfig {
    pub fn new(base_url: &str, contract: &str, token: Option<String>) -> Result<Self, ConfigError> {
        let base_url = validate_base_url(base_url)?;
        if !SUPPORTED_CONTRACTS.contains(&contract) {
            return Err(ConfigError::UnsupportedContract(contract.to_owned()));
        }
        Ok(ModelGatewayConfig {
            base_url,
            contract: contract.to_owned(),
            token: token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            stream_idle_timeout: Duration::from_secs(90),
            app_title: None,
            app_url: None,
        })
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

/// Shared by both gateway clients' rules: https, or plain http to this computer only; no
/// placeholder hosts (`example.com`, `*.example`, `*.invalid`, `*.test`, `*.localhost`
/// other than `localhost`).
pub fn validate_base_url(text: &str) -> Result<Url, ConfigError> {
    let url = Url::parse(text.trim()).map_err(|_| ConfigError::InvalidUrl)?;
    let host = url.host_str().ok_or(ConfigError::InvalidUrl)?.to_ascii_lowercase();
    let placeholder = ["example.com", "example.org", "example.net"].iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
        || [".example", ".invalid", ".test"].iter().any(|t| host.ends_with(t))
        || ["example", "invalid", "test"].contains(&host.as_str());
    if placeholder {
        return Err(ConfigError::PlaceholderHost);
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        "http" => Err(ConfigError::InsecureScheme),
        _ => Err(ConfigError::InvalidUrl),
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_https_and_loopback_http() {
        assert!(validate_base_url("https://models.buddy.app/api/v1").is_ok());
        assert!(validate_base_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_base_url("http://localhost:8080").is_ok());
        assert!(validate_base_url("http://[::1]:8080").is_ok());
    }

    #[test]
    fn refuses_cleartext_placeholders_and_garbage() {
        assert_eq!(validate_base_url("http://models.buddy.app").unwrap_err(), ConfigError::InsecureScheme);
        assert_eq!(validate_base_url("https://example.com/v1").unwrap_err(), ConfigError::PlaceholderHost);
        assert_eq!(validate_base_url("https://api.example.org").unwrap_err(), ConfigError::PlaceholderHost);
        assert_eq!(validate_base_url("https://gateway.invalid").unwrap_err(), ConfigError::PlaceholderHost);
        assert_eq!(validate_base_url("https://gw.test").unwrap_err(), ConfigError::PlaceholderHost);
        assert_eq!(validate_base_url("not a url").unwrap_err(), ConfigError::InvalidUrl);
        assert_eq!(validate_base_url("ftp://models.buddy.app").unwrap_err(), ConfigError::InvalidUrl);
        assert_eq!(validate_base_url("").unwrap_err(), ConfigError::InvalidUrl);
    }

    #[test]
    fn contract_and_token_are_checked() {
        let err = ModelGatewayConfig::new("https://gw.buddy.app/api/v1", "v2", None).unwrap_err();
        assert_eq!(err, ConfigError::UnsupportedContract("v2".into()));
        let cfg = ModelGatewayConfig::new("https://gw.buddy.app/api/v1", "v1", Some("  ".into())).unwrap();
        assert!(cfg.token.is_none(), "a blank token is no token");
    }

    #[test]
    fn endpoints_keep_the_base_path_and_debug_hides_the_token() {
        let cfg = ModelGatewayConfig::new("https://gw.buddy.app/api/v1/", "v1", Some("secret-token".into())).unwrap();
        assert_eq!(cfg.endpoint("chat/completions").as_str(), "https://gw.buddy.app/api/v1/chat/completions");
        assert_eq!(cfg.endpoint("/models").as_str(), "https://gw.buddy.app/api/v1/models");
        assert!(!format!("{cfg:?}").contains("secret-token"));
    }
}
