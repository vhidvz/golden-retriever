//! HTTP exchanges with the payment gateway.

use crate::attempt::{Purchase, PurchaseAttempt};
use crate::config::PaymentGatewayConfig;
use crate::error::{PaymentError, PaymentErrorKind};
use crate::form;
use crate::session::CheckoutSession;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::Deserialize;
use std::time::Duration;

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

    /// Whether this configuration can sell `purchase` at all, without sending anything.
    pub fn offers(&self, purchase: &Purchase) -> bool {
        self.form_for(purchase).is_ok()
    }

    /// The Checkout Session parameters for a purchase. Prices and products come from
    /// configuration; the amount charged is always decided by the gateway.
    fn form_for(&self, purchase: &Purchase) -> Result<Vec<(String, String)>, PaymentError> {
        let mut f: Vec<(String, String)> = vec![("line_items[0][quantity]".into(), "1".into())];
        match purchase {
            Purchase::TimePass { plan } => {
                let price = self
                    .cfg
                    .plan_prices
                    .get(plan)
                    .ok_or_else(|| PaymentError::new(PaymentErrorKind::NotOffered, format!("no price configured for {plan}")))?;
                f.push(("line_items[0][price]".into(), price.clone()));
                f.push(("metadata[purchase]".into(), "time_pass".into()));
                f.push(("metadata[plan]".into(), plan.clone()));
            }
            Purchase::TopUp { amount_cents } => {
                let product = self
                    .cfg
                    .top_up_product
                    .as_ref()
                    .ok_or_else(|| PaymentError::new(PaymentErrorKind::NotOffered, "no top-up product configured"))?;
                if *amount_cents <= 0 {
                    return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "a top-up must be positive"));
                }
                f.push(("line_items[0][price_data][currency]".into(), self.cfg.currency.clone()));
                f.push(("line_items[0][price_data][product]".into(), product.clone()));
                f.push(("line_items[0][price_data][unit_amount]".into(), amount_cents.to_string()));
                f.push(("metadata[purchase]".into(), "credit_top_up".into()));
            }
        }
        Ok(f)
    }

    /// `POST /v1/checkout/sessions` for an attempt in `Creating`. Safe to call again with
    /// the same attempt after any failure: the attempt's idempotency key makes the gateway
    /// return the checkout it already created.
    pub async fn create_checkout_session(&self, attempt: &PurchaseAttempt) -> Result<CheckoutSession, PaymentError> {
        let token = self.token()?;
        let mut fields = self.form_for(&attempt.purchase)?;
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

    /// `GET /v1/checkout/sessions/{id}`.
    pub async fn retrieve_checkout_session(&self, id: &str) -> Result<CheckoutSession, PaymentError> {
        let token = self.token()?;
        // Session ids are opaque but plain; anything else could steer the request path.
        if id.is_empty() || id.len() > 255 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(PaymentError::new(PaymentErrorKind::InvalidRequest, "not a checkout id"));
        }
        let req = self
            .http
            .get(self.cfg.endpoint(&format!("v1/checkout/sessions/{id}")))
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header("Stripe-Version", &self.cfg.api_version);
        self.exchange(req).await
    }

    fn token(&self) -> Result<&str, PaymentError> {
        self.cfg.token.as_deref().ok_or_else(|| PaymentError::new(PaymentErrorKind::NotSignedIn, "no credential configured"))
    }

    async fn exchange(&self, req: reqwest::RequestBuilder) -> Result<CheckoutSession, PaymentError> {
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
            let detail = env.and_then(|e| e.error.message).unwrap_or_else(|| text.chars().take(300).collect());
            return Err(PaymentError::from_status(status, kind.as_deref(), retry_after, detail));
        }
        serde_json::from_str(&text).map_err(|e| PaymentError::new(PaymentErrorKind::Protocol, format!("unexpected response: {e}")))
    }
}
