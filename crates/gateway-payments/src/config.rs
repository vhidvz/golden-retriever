//! Connection settings for the payment gateway. No defaults for anything that names a
//! place, a key or a price: until the real gateway is configured, payments are unavailable.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;
use thiserror::Error;
use url::{Host, Url};

/// The API version this client was written and tested against (Stripe changelog,
/// December 2026). Another version is accepted, since the gateway pins its own, but response
/// fields this client reads are all optional so a newer shape degrades to "unknown".
pub const TESTED_API_VERSION: &str = "2026-11-18.endive";

#[derive(Clone)]
pub struct PaymentGatewayConfig {
    /// Root of the contract; `/v1/checkout/sessions` is appended.
    pub base_url: Url,
    /// Sent as `Stripe-Version`.
    pub api_version: String,
    /// The person's bearer credential for the gateway. It is never a payment secret key.
    pub token: Option<String>,
    /// Where the hosted checkout sends the browser afterwards. A page the gateway serves
    /// that tells the person to return to the app; the app does not rely on it.
    pub success_url: Url,
    pub cancel_url: Url,
    /// ISO currency code, lower case.
    pub currency: String,
    /// Plan key (`cloud_pass_1m`, …) → the gateway's price identifier.
    pub plan_prices: BTreeMap<String, String>,
    /// The product a free-amount top-up is sold as.
    pub top_up_product: Option<String>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl fmt::Debug for PaymentGatewayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaymentGatewayConfig")
            .field("base_url", &self.base_url.as_str())
            .field("api_version", &self.api_version)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("plans", &self.plan_prices.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} is not a valid URL")]
    InvalidUrl(&'static str),
    #[error("{0} must use https unless it points at this computer")]
    InsecureScheme(&'static str),
    #[error("{0} is a documentation placeholder, not a real address")]
    PlaceholderHost(&'static str),
    #[error("the API version {0:?} is not of the form YYYY-MM-DD.name")]
    BadApiVersion(String),
    #[error("the currency {0:?} is not supported; this build charges in USD only")]
    BadCurrency(String),
}

/// The raw values a configuration is built from, as read from the settings file.
pub struct PaymentSettings<'a> {
    pub base_url: &'a str,
    pub api_version: &'a str,
    pub token: Option<String>,
    pub success_url: &'a str,
    pub cancel_url: &'a str,
    pub currency: &'a str,
    pub plan_prices: BTreeMap<String, String>,
    pub top_up_product: Option<String>,
}

impl PaymentGatewayConfig {
    pub fn new(s: PaymentSettings<'_>) -> Result<Self, ConfigError> {
        let base_url = checked_url(s.base_url, "the base URL")?;
        let success_url = checked_url(s.success_url, "the success URL")?;
        let cancel_url = checked_url(s.cancel_url, "the cancel URL")?;
        if !valid_api_version(s.api_version) {
            return Err(ConfigError::BadApiVersion(s.api_version.to_owned()));
        }
        // USD only until the configured currency is carried through the plan and top-up views
        // and the interface formatting. Accepting "eur" here would charge euros while the
        // panel showed dollars.
        let currency = s.currency.trim().to_ascii_lowercase();
        if currency != "usd" {
            return Err(ConfigError::BadCurrency(s.currency.to_owned()));
        }
        Ok(PaymentGatewayConfig {
            base_url,
            api_version: s.api_version.to_owned(),
            token: s.token.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()),
            success_url,
            cancel_url,
            currency,
            plan_prices: s.plan_prices.into_iter().filter(|(_, v)| !v.trim().is_empty()).collect(),
            top_up_product: s.top_up_product.filter(|p| !p.trim().is_empty()),
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
        })
    }

    pub(crate) fn endpoint(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        let joined = format!("{}/{}", url.path().trim_end_matches('/'), path.trim_start_matches('/'));
        url.set_path(&joined);
        url
    }

    pub(crate) fn is_loopback(&self) -> bool {
        is_loopback(&self.base_url)
    }
}

fn valid_api_version(v: &str) -> bool {
    let Some((date, name)) = v.split_once('.') else { return false };
    let b = date.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Same rule as the model gateway's (kept separate so the two gateways share no code):
/// https, or http to this computer; no documentation placeholder hosts.
pub(crate) fn checked_url(text: &str, what: &'static str) -> Result<Url, ConfigError> {
    let url = Url::parse(text.trim()).map_err(|_| ConfigError::InvalidUrl(what))?;
    let host = url.host_str().ok_or(ConfigError::InvalidUrl(what))?.to_ascii_lowercase();
    let placeholder = ["example.com", "example.org", "example.net"].iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
        || [".example", ".invalid", ".test"].iter().any(|t| host.ends_with(t))
        || ["example", "invalid", "test"].contains(&host.as_str());
    if placeholder {
        return Err(ConfigError::PlaceholderHost(what));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        "http" => Err(ConfigError::InsecureScheme(what)),
        _ => Err(ConfigError::InvalidUrl(what)),
    }
}

pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(test)]
pub(crate) fn test_settings(base: &str) -> PaymentSettings<'_> {
    PaymentSettings {
        base_url: base,
        api_version: TESTED_API_VERSION,
        token: Some("person-token".into()),
        success_url: "https://pay.buddy.app/done?session_id={CHECKOUT_SESSION_ID}",
        cancel_url: "https://pay.buddy.app/cancelled",
        currency: "USD",
        plan_prices: BTreeMap::from([("cloud_pass_1m".to_owned(), "price_1m".to_owned())]),
        top_up_product: Some("prod_credits".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_configuration_is_accepted_and_normalised() {
        let cfg = PaymentGatewayConfig::new(test_settings("https://pay.buddy.app")).unwrap();
        assert_eq!(cfg.currency, "usd");
        assert_eq!(cfg.endpoint("v1/checkout/sessions").as_str(), "https://pay.buddy.app/v1/checkout/sessions");
        assert!(!format!("{cfg:?}").contains("person-token"));
    }

    #[test]
    fn bad_values_are_refused_with_the_field_named() {
        let mut s = test_settings("http://pay.buddy.app");
        assert_eq!(PaymentGatewayConfig::new(s).unwrap_err(), ConfigError::InsecureScheme("the base URL"));
        s = test_settings("https://pay.buddy.app");
        s.success_url = "https://example.com/ok";
        assert_eq!(PaymentGatewayConfig::new(s).unwrap_err(), ConfigError::PlaceholderHost("the success URL"));
        s = test_settings("https://pay.buddy.app");
        s.api_version = "latest";
        assert!(matches!(PaymentGatewayConfig::new(s).unwrap_err(), ConfigError::BadApiVersion(_)));
        s = test_settings("https://pay.buddy.app");
        s.currency = "dollars";
        assert!(matches!(PaymentGatewayConfig::new(s).unwrap_err(), ConfigError::BadCurrency(_)));
        s = test_settings("https://pay.buddy.app");
        s.currency = "eur";
        assert!(
            matches!(PaymentGatewayConfig::new(s).unwrap_err(), ConfigError::BadCurrency(_)),
            "only USD is supported until the views carry a currency"
        );
    }

    #[test]
    fn api_version_shape() {
        assert!(valid_api_version("2026-11-18.endive"));
        assert!(valid_api_version("2026-11-18.preview"));
        assert!(!valid_api_version("2026-11-18"));
        assert!(!valid_api_version("2026-1-18.endive"));
        assert!(!valid_api_version("2026-11-18."));
    }
}
