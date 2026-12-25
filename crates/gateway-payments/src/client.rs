//! HTTP exchanges with the payment gateway.

use crate::attempt::{Purchase, PurchaseAttempt};
use crate::config::PaymentGatewayConfig;
use crate::error::{PaymentError, PaymentErrorKind};
use crate::form;
use crate::prices::{CheckoutLine, Price};
use crate::session::CheckoutSession;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::Deserialize;
use std::time::Duration;

/// The processor's prices list: `{ "object": "list", "data": [...] }`, read leniently.
#[derive(Deserialize)]
struct PriceList {
    #[serde(default)]
    data: Vec<Price>,
}

pub struct PaymentGateway {
    cfg: PaymentGatewayConfig,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorObject,
}

#[derive(Deserialize)]
struct ErrorObject {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    metadata: ErrorMetadata,
}

#[derive(Default, Deserialize)]
struct ErrorMetadata {
    #[serde(default)]
    reason: Option<String>,
}

impl PaymentGateway {
    pub fn new(cfg: PaymentGatewayConfig) -> Result<Self, PaymentError> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .timeout(cfg.request_timeout)
            .user_agent(concat!("golden-retriever/", env!("CARGO_PKG_VERSION")));
        if cfg.is_loopback() {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|e| PaymentError::new(PaymentErrorKind::Protocol, format!("building the HTTP client: {e}")))?;
        Ok(PaymentGateway { cfg, http })
    }

    pub fn config(&self) -> &PaymentGatewayConfig {
        &self.cfg
    }

    /// The gateway's catalogue for `lookup_keys` (the processor allows at most 10).
    /// `GET /v1/prices?lookup_keys[]=…`. The caller decides what is offered; this reads the
    /// fields leniently and never filters by `active`, so an inactive price the gateway
    /// returns is reported as inactive rather than as missing.
    pub async fn prices(&self, lookup_keys: &[&str]) -> Result<Vec<Price>, PaymentError> {
        if lookup_keys.len() > 10 {
            return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "at most 10 lookup keys"));
        }
        let token = self.token()?;
        let fields: Vec<(String, String)> = lookup_keys.iter().map(|key| ("lookup_keys[]".to_owned(), (*key).to_owned())).collect();
        let mut url = self.cfg.endpoint("v1/prices");
        url.set_query(Some(&form::encode(&fields)));
        let req = self.http.get(url).header(AUTHORIZATION, format!("Bearer {token}")).header("Stripe-Version", &self.cfg.api_version);
        let list = self.exchange::<PriceList>(req).await?;
        Ok(list.data)
    }

    /// The Checkout Session parameters for an attempt and the line its offer produced. The
    /// identifiers come from the gateway's catalogue; the amount charged is always decided by
    /// the gateway.
    fn form_for(&self, attempt: &PurchaseAttempt, line: &CheckoutLine) -> Result<Vec<(String, String)>, PaymentError> {
        let mut f: Vec<(String, String)> = vec![("line_items[0][quantity]".into(), "1".into())];
        match (line, &attempt.purchase) {
            (CheckoutLine::Price { id }, Purchase::TimePass { plan }) => {
                if id.trim().is_empty() {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a price id is required"));
                }
                f.push(("line_items[0][price]".into(), id.clone()));
                f.push(("metadata[purchase]".into(), "time_pass".into()));
                f.push(("metadata[plan]".into(), plan.clone()));
            }
            (CheckoutLine::Amount { product, amount_cents }, Purchase::TopUp { .. }) => {
                if product.trim().is_empty() {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a top-up needs a product"));
                }
                if *amount_cents <= 0 {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a top-up must be positive"));
                }
                f.push(("line_items[0][price_data][currency]".into(), self.cfg.currency.clone()));
                f.push(("line_items[0][price_data][product]".into(), product.clone()));
                f.push(("line_items[0][price_data][unit_amount]".into(), amount_cents.to_string()));
                f.push(("metadata[purchase]".into(), "credit_top_up".into()));
            }
            (CheckoutLine::Skill { price_cents }, Purchase::Skill { listing_id, version_id }) => {
                let listing_id = listing_id.trim();
                if listing_id.is_empty() {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a skill listing id is required"));
                }
                // The server owns the amount and refuses wallet fields on a skill purchase.
                // A consistency price, when supplied, is only compared against that amount.
                if let Some(cents) = price_cents
                    && *cents <= 0
                {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a skill price must be positive"));
                }
                if let Some(cents) = price_cents {
                    f.push(("line_items[0][price]".into(), cents.to_string()));
                }
                f.push(("metadata[purchase]".into(), "skill".into()));
                f.push(("metadata[listing_id]".into(), listing_id.to_owned()));
                if let Some(version_id) = version_id.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
                    f.push(("metadata[version_id]".into(), version_id.to_owned()));
                }
            }
            _ => {
                return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "the checkout line does not match the purchase"));
            }
        }
        Ok(f)
    }

    /// `POST /v1/checkout/sessions` for an attempt in `Creating`. Safe to call again with
    /// the same attempt after any failure: the attempt's idempotency key makes the gateway
    /// return the checkout it already created.
    pub async fn create_checkout_session(&self, attempt: &PurchaseAttempt, line: &CheckoutLine) -> Result<CheckoutSession, PaymentError> {
        let token = self.token()?;
        let mut fields = self.form_for(attempt, line)?;
        fields.push(("mode".into(), "payment".into()));
        fields.push(("client_reference_id".into(), attempt.account_id.clone()));
        fields.push(("success_url".into(), self.cfg.success_url.to_string()));
        fields.push(("cancel_url".into(), self.cfg.cancel_url.to_string()));
        fields.push(("metadata[attempt]".into(), attempt.id.clone()));
        let req = self
            .http
            .post(self.cfg.endpoint("v1/checkout/sessions"))
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header("Stripe-Version", &self.cfg.api_version)
            .header("Idempotency-Key", &attempt.idempotency_key)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form::encode(&fields));
        self.exchange(req).await
    }

    /// `GET /v1/checkout/sessions/{id}`, with the payment expanded: a failed delayed payment
    /// reads `complete` + `unpaid` just like one still settling, and only the payment's own
    /// status tells them apart (SC-06).
    pub async fn retrieve_checkout_session(&self, id: &str) -> Result<CheckoutSession, PaymentError> {
        let token = self.token()?;
        // Session ids are opaque but plain; anything else could steer the request path.
        if id.is_empty() || id.len() > 255 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "not a checkout id"));
        }
        let mut url = self.cfg.endpoint(&format!("v1/checkout/sessions/{id}"));
        url.set_query(Some(&form::encode(&[("expand[]".to_owned(), "payment_intent".to_owned())])));
        let req = self.http.get(url).header(AUTHORIZATION, format!("Bearer {token}")).header("Stripe-Version", &self.cfg.api_version);
        self.exchange(req).await
    }

    fn token(&self) -> Result<&str, PaymentError> {
        self.cfg.token.as_deref().ok_or_else(|| PaymentError::new(PaymentErrorKind::NotSignedIn, "no credential configured"))
    }

    async fn exchange<T: serde::de::DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T, PaymentError> {
        let resp = req.send().await.map_err(|e| PaymentError::from_transport(&e))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| Duration::from_secs(s.min(3600)));
        let text = resp.text().await.map_err(|e| PaymentError::from_transport(&e))?;
        if !(200..300).contains(&status) {
            let env: Option<ErrorEnvelope> = serde_json::from_str(&text).ok();
            let kind = env.as_ref().and_then(|e| e.error.kind.clone());
            let reason = env.as_ref().and_then(|e| e.error.metadata.reason.clone());
            let detail = env.and_then(|e| e.error.message).unwrap_or_else(|| text.chars().take(300).collect());
            return Err(PaymentError::from_status(status, kind.as_deref(), reason.as_deref(), retry_after, detail));
        }
        serde_json::from_str(&text).map_err(|e| PaymentError::new(PaymentErrorKind::Protocol, format!("unexpected response: {e}")))
    }
}
