//! HTTP exchanges with the shared server's marketplace surface.
//!
//! Nothing here retries on its own. Personal reads require the account session's bearer token
//! from [`MarketplaceConfig::token`]; without it they fail locally with `not_signed_in` and
//! nothing is sent. The public catalog works anonymously. Responses are never logged, and
//! errors carry stable codes with only a short diagnostic, never the server's raw message.

use crate::config::MarketplaceConfig;
use crate::error::{ErrorKind, MarketplaceError};
use crate::wire::{
    CatalogRow, Device, Earnings, Entitlement, ErrorEnvelope, ListingDetail, PublisherApplication, PublisherApply, PublisherVersion,
    PublisherVersionRequest, VersionPublic, WrappedKey,
};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

/// The Buddy slug the public catalog is scoped to.
pub const BUDDY_SLUG: &str = "golden-retriever";

/// Optional filters for the public catalog and the signed-in listing list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogFilter {
    pub pricing: Option<String>,
    pub publisher_kind: Option<String>,
    pub q: Option<String>,
}

impl CatalogFilter {
    fn pairs(&self) -> Vec<(&'static str, &str)> {
        let mut pairs = Vec::new();
        if let Some(value) = self.pricing.as_deref().filter(|value| !value.is_empty()) {
            pairs.push(("pricing", value));
        }
        if let Some(value) = self.publisher_kind.as_deref().filter(|value| !value.is_empty()) {
            pairs.push(("publisher_kind", value));
        }
        if let Some(value) = self.q.as_deref().filter(|value| !value.is_empty()) {
            pairs.push(("q", value));
        }
        pairs
    }
}

#[derive(Serialize)]
struct DeviceRequest<'a> {
    public_key: &'a str,
}

#[derive(Deserialize)]
struct DataEnvelope<T> {
    data: T,
}

pub struct MarketplaceClient {
    cfg: MarketplaceConfig,
    http: reqwest::Client,
}

impl MarketplaceClient {
    pub fn new(cfg: MarketplaceConfig) -> Result<Self, MarketplaceError> {
        let mut builder = reqwest::Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .timeout(cfg.request_timeout)
            .user_agent(concat!("golden-retriever/", env!("CARGO_PKG_VERSION")));
        if cfg.is_loopback() {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|error| MarketplaceError::new(ErrorKind::Invalid, format!("building the HTTP client: {error}")))?;
        Ok(MarketplaceClient { cfg, http })
    }

    pub fn config(&self) -> &MarketplaceConfig {
        &self.cfg
    }

    /// `GET /v1/marketplace/catalog?buddy=golden-retriever...` — public; works without a
    /// session.
    pub async fn catalog(&self, filter: &CatalogFilter) -> Result<Vec<CatalogRow>, MarketplaceError> {
        let mut url = self.cfg.endpoint("marketplace/catalog");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("buddy", BUDDY_SLUG);
            for (name, value) in filter.pairs() {
                query.append_pair(name, value);
            }
        }
        let req = self.request(reqwest::Method::GET, url, false)?;
        let env: DataEnvelope<Vec<CatalogRow>> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/listings` — scoped to the session's Buddy.
    pub async fn listings(&self, filter: &CatalogFilter) -> Result<Vec<CatalogRow>, MarketplaceError> {
        let mut url = self.cfg.endpoint("marketplace/listings");
        if !filter.pairs().is_empty() {
            let mut query = url.query_pairs_mut();
            for (name, value) in filter.pairs() {
                query.append_pair(name, value);
            }
        }
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<Vec<CatalogRow>> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/listings/{listing_id}` — the row and every published version.
    pub async fn listing_detail(&self, listing_id: Uuid) -> Result<ListingDetail, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/listings/{listing_id}"));
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<ListingDetail> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/listings/{listing_id}/versions/{version}`.
    pub async fn version(&self, listing_id: Uuid, version: u32) -> Result<VersionPublic, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/listings/{listing_id}/versions/{version}"));
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<VersionPublic> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `POST /v1/marketplace/listings/{listing_id}/entitlement` — the free grant, no body.
    pub async fn grant_free_entitlement(&self, listing_id: Uuid) -> Result<Entitlement, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/listings/{listing_id}/entitlement"));
        let req = self.request(reqwest::Method::POST, url, true)?;
        let env: DataEnvelope<Entitlement> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/entitlements`.
    pub async fn entitlements(&self) -> Result<Vec<Entitlement>, MarketplaceError> {
        let url = self.cfg.endpoint("marketplace/entitlements");
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<Vec<Entitlement>> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `POST /v1/marketplace/devices` with the device's base64 X25519 public key.
    pub async fn register_device(&self, public_key_base64: &str) -> Result<Device, MarketplaceError> {
        let url = self.cfg.endpoint("marketplace/devices");
        let req = self.request(reqwest::Method::POST, url, true)?.json(&DeviceRequest { public_key: public_key_base64 });
        let env: DataEnvelope<Device> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/entitlements/{id}/versions/{version}/key?device_id=<uuid>`.
    pub async fn wrapped_key(&self, entitlement_id: Uuid, version: u32, device_id: Uuid) -> Result<WrappedKey, MarketplaceError> {
        let mut url = self.cfg.endpoint(&format!("marketplace/entitlements/{entitlement_id}/versions/{version}/key"));
        url.query_pairs_mut().append_pair("device_id", &device_id.to_string());
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<WrappedKey> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/listings/{id}/versions/{version}/artifact` — the encrypted blob
    /// as raw bytes, never plaintext.
    pub async fn artifact(&self, listing_id: Uuid, version: u32) -> Result<Vec<u8>, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/listings/{listing_id}/versions/{version}/artifact"));
        let req = self.request(reqwest::Method::GET, url, true)?.header(ACCEPT, "application/octet-stream");
        let resp = req.send().await.map_err(|error| MarketplaceError::from_transport(&error))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(self.error_from_response(status, resp).await);
        }
        if let Some(content_type) = resp.headers().get(CONTENT_TYPE) {
            let content_type = content_type.to_str().unwrap_or("").to_ascii_lowercase();
            if !content_type.starts_with("application/octet-stream") {
                return Err(MarketplaceError::new(ErrorKind::Invalid, format!("artifact response has content type {content_type:?}")));
            }
        }
        let bytes = resp.bytes().await.map_err(|error| MarketplaceError::from_transport(&error))?;
        Ok(bytes.to_vec())
    }

    /// `POST /v1/marketplace/publisher/apply`.
    pub async fn apply_publisher(&self, apply: &PublisherApply) -> Result<PublisherApplication, MarketplaceError> {
        let url = self.cfg.endpoint("marketplace/publisher/apply");
        let req = self.request(reqwest::Method::POST, url, true)?.json(apply);
        let env: DataEnvelope<PublisherApplication> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/publisher/applications`.
    pub async fn publisher_applications(&self) -> Result<Vec<PublisherApplication>, MarketplaceError> {
        let url = self.cfg.endpoint("marketplace/publisher/applications");
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<Vec<PublisherApplication>> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `POST /v1/marketplace/publisher/listings/{listing_id}/versions` — a new version
    /// request for an owned listing; the published version stays immutable.
    pub async fn submit_publisher_version(&self, listing_id: Uuid, request: &PublisherVersionRequest) -> Result<PublisherVersion, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/publisher/listings/{listing_id}/versions"));
        let req = self.request(reqwest::Method::POST, url, true)?.json(request);
        let env: DataEnvelope<PublisherVersion> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/publisher/listings/{listing_id}/versions` — the owner's versions,
    /// newest first.
    pub async fn publisher_versions(&self, listing_id: Uuid) -> Result<Vec<PublisherVersion>, MarketplaceError> {
        let url = self.cfg.endpoint(&format!("marketplace/publisher/listings/{listing_id}/versions"));
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<Vec<PublisherVersion>> = self.send_json(req).await?;
        Ok(env.data)
    }

    /// `GET /v1/marketplace/publisher/earnings`.
    pub async fn publisher_earnings(&self) -> Result<Earnings, MarketplaceError> {
        let url = self.cfg.endpoint("marketplace/publisher/earnings");
        let req = self.request(reqwest::Method::GET, url, true)?;
        let env: DataEnvelope<Earnings> = self.send_json(req).await?;
        Ok(env.data)
    }

    fn request(&self, method: reqwest::Method, url: Url, needs_auth: bool) -> Result<reqwest::RequestBuilder, MarketplaceError> {
        let mut req = self.http.request(method, url);
        match (&self.cfg.token, needs_auth) {
            (Some(token), _) => req = req.header(AUTHORIZATION, format!("Bearer {token}")),
            (None, true) => {
                return Err(MarketplaceError::new(ErrorKind::NotSignedIn, "no session token configured"));
            }
            (None, false) => {}
        }
        Ok(req)
    }

    async fn send_json<T: serde::de::DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T, MarketplaceError> {
        let resp = req.send().await.map_err(|error| MarketplaceError::from_transport(&error))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(self.error_from_response(status, resp).await);
        }
        let text = resp.text().await.map_err(|error| MarketplaceError::from_transport(&error))?;
        serde_json::from_str(&text)
            .map_err(|error| MarketplaceError::new(ErrorKind::Invalid, format!("malformed response body (HTTP {status}, {error})")))
    }

    /// Map a non-2xx response to a stable kind without keeping the server's raw message.
    async fn error_from_response(&self, status: u16, resp: reqwest::Response) -> MarketplaceError {
        let text = resp.text().await.unwrap_or_default();
        let envelope: Option<ErrorEnvelope> = serde_json::from_str(&text).ok();
        let server_code = envelope.as_ref().map(|env| env.error.code.as_str());
        let reason = envelope.as_ref().and_then(|env| env.error.metadata.reason.as_deref());
        MarketplaceError::from_status(status, server_code, reason, format!("HTTP {status}"))
    }
}
