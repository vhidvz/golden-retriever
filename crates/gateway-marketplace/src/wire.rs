//! Request and response shapes of the marketplace contract.
//!
//! Responses are read leniently where the contract or the server permits it: unknown JSON
//! fields are ignored, absent optional fields default, and enum values a newer server adds
//! read as `Other` instead of failing the whole answer. The manifest stays an untyped JSON
//! value because the version signature is over the exact canonical manifest bytes.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A publisher as shown in the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    pub id: String,
    pub display_name: String,
    pub kind: PublisherKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublisherKind {
    Official,
    Unofficial,
    /// A kind a newer server sends: shown, never mistaken for official.
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pricing {
    Free,
    #[default]
    Paid,
    #[serde(other)]
    Other,
}

/// One row of the public catalog or the signed-in listing list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRow {
    pub id: String,
    pub skill_id: String,
    pub title: String,
    pub description: String,
    pub publisher: Publisher,
    pub pricing: Pricing,
    /// Published price in integer micro-EUR (or the listing's currency).
    pub price_micro: i64,
    pub currency: String,
    pub version: u32,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub min_buddy_version: String,
    #[serde(default)]
    pub changelog: String,
    pub official: bool,
}

/// `GET /v1/marketplace/listings/{id}`: a catalog row plus every published version, newest
/// first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListingDetail {
    #[serde(flatten)]
    pub listing: CatalogRow,
    #[serde(default)]
    pub versions: Vec<VersionPublic>,
}

/// Where the artifact key and blob are protected. The values are the contract's fixed
/// algorithms; they are kept as strings here and checked by [`crate::crypto`] before use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptionInfo {
    pub algorithm: String,
    pub key_id: String,
    pub key_algorithm: String,
}

/// One published version's public metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersionPublic {
    /// The version's server UUID; used to pin `metadata[version_id]` on a paid checkout.
    pub id: String,
    pub version: u32,
    /// Kept as raw JSON: the signature covers the exact manifest, including fields a typed
    /// struct would drop.
    pub manifest: serde_json::Value,
    /// Lowercase hex SHA-256 of the encrypted blob.
    pub artifact_hash: String,
    pub artifact_size: u64,
    pub encryption: EncryptionInfo,
    /// Lowercase hex Ed25519 signature over the canonical signing bytes.
    pub signature: String,
    /// Lowercase hex Ed25519 public key.
    pub signing_key: String,
    #[serde(default)]
    pub review_status: String,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub min_buddy_version: String,
    #[serde(default)]
    pub published_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntitlementKind {
    Free,
    Paid,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntitlementState {
    Granted,
    Revoked,
    Expired,
    /// An unknown state is never access.
    #[serde(other)]
    Other,
}

impl EntitlementState {
    /// Only the server's explicit `granted` state grants access.
    pub fn is_granted(self) -> bool {
        matches!(self, EntitlementState::Granted)
    }
}

/// An entitlement as returned by the list endpoint, or the smaller grant response of the free
/// entitlement endpoint (which omits `skill_id`, `title`, `version` and `granted_at`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entitlement {
    pub id: String,
    pub listing_id: String,
    #[serde(default)]
    pub skill_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<u32>,
    pub kind: EntitlementKind,
    pub state: EntitlementState,
    #[serde(default)]
    pub granted_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatus {
    Active,
    Revoked,
    #[serde(other)]
    Other,
}

/// A registered device key. The public key is redacted from `Debug` even though it is not
/// secret, so a diagnostic dump cannot become a key log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub public_key: String,
    pub status: DeviceStatus,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device").field("id", &self.id).field("public_key", &"<redacted>").field("status", &self.status).finish()
    }
}

/// The wrapped content key for one device. `wrapped_key` stays accessible to the crypto layer
/// but is redacted from `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WrappedKey {
    pub algorithm: String,
    pub key_id: String,
    pub version: u32,
    /// Base64 of `ephemeral_public(32) || encrypt(wrap_key, content_key(32))`.
    pub wrapped_key: String,
}

impl fmt::Debug for WrappedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WrappedKey")
            .field("algorithm", &self.algorithm)
            .field("key_id", &self.key_id)
            .field("version", &self.version)
            .field("wrapped_key", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationStatus {
    Pending,
    Approved,
    Rejected,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KycStatus {
    #[serde(rename = "none")]
    NotStarted,
    Pending,
    Approved,
    Rejected,
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayoutStatus {
    Accrued,
    Approved,
    Paid,
    Held,
    Reversed,
    #[serde(other)]
    Other,
}

/// The body of `POST /v1/marketplace/publisher/apply`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherApply {
    pub display_name: String,
    pub title: String,
    pub description: String,
    pub skill_id: String,
    pub pricing: Pricing,
    pub price_min_micro: i64,
    pub price_max_micro: i64,
    pub currency: String,
    #[serde(default)]
    pub terms: String,
    #[serde(default)]
    pub manifest: serde_json::Value,
}

/// An application for a publisher listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherApplication {
    pub id: String,
    pub skill_id: String,
    pub title: String,
    pub display_name: String,
    pub status: ApplicationStatus,
    pub kyc_status: KycStatus,
    #[serde(default)]
    pub pricing: Pricing,
    pub currency: String,
    pub proposed_price_min_micro: i64,
    pub proposed_price_max_micro: i64,
    #[serde(default)]
    pub approved_price_min_micro: Option<i64>,
    #[serde(default)]
    pub approved_price_max_micro: Option<i64>,
    #[serde(default)]
    pub decision_reason: String,
    /// The listing created for an approved application; `None` until it exists.
    #[serde(default)]
    pub listing_id: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub reviewed_at: Option<String>,
}

/// The body of `POST /v1/marketplace/publisher/listings/{listing_id}/versions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherVersionRequest {
    pub manifest: serde_json::Value,
    /// Base64 of the plaintext artifact bytes; the client sends the edited private copy.
    pub artifact_base64: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub changelog: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub min_buddy_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
}

/// A version submitted or published for a publisher's own listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherVersion {
    pub id: String,
    pub listing_id: String,
    pub skill_id: String,
    pub version: u32,
    pub review_status: String,
    pub manifest: serde_json::Value,
    pub artifact_hash: String,
    pub artifact_size: u64,
    #[serde(default)]
    pub changelog: String,
    #[serde(default)]
    pub min_buddy_version: String,
    #[serde(default)]
    pub decision_reason: String,
    pub created_at: String,
    #[serde(default)]
    pub reviewed_at: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub yanked_at: Option<String>,
}

/// The publisher profile inside the earnings answer, with KYC status for display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarningsPublisher {
    pub id: String,
    pub display_name: String,
    pub kind: PublisherKind,
    pub kyc_status: KycStatus,
}

/// One payout row exactly as the server reports it. The client never recalculates a balance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payout {
    pub id: String,
    pub sale_ref: String,
    #[serde(default)]
    pub listing_id: Option<String>,
    #[serde(default)]
    pub skill_id: Option<String>,
    pub gross_micro: i64,
    pub vat_micro: i64,
    pub net_micro: i64,
    pub cost_micro: i64,
    pub profit_micro: i64,
    pub share_bp: u32,
    pub share_micro: i64,
    pub platform_bp: u32,
    pub platform_micro: i64,
    pub withheld_micro: i64,
    pub paid_micro: i64,
    pub offset_micro: i64,
    pub unpaid_micro: i64,
    #[serde(default)]
    pub withholding_tax_record_id: Option<String>,
    pub currency: String,
    pub status: PayoutStatus,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub paid_at: Option<String>,
}

/// `GET /v1/marketplace/publisher/earnings`: the server's figures, unmodified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Earnings {
    /// `None` when the account is not a publisher yet.
    #[serde(default)]
    pub publisher: Option<EarningsPublisher>,
    pub accrued_micro: i64,
    pub withheld_micro: i64,
    pub paid_micro: i64,
    #[serde(default)]
    pub payouts: Vec<Payout>,
}

/// The server's error envelope: `{"error":{"code","message","metadata"?}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    pub error: ErrorObject,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorObject {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub metadata: ErrorMetadata,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMetadata {
    #[serde(default)]
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_exact_catalog_fixture() {
        let json = r#"{
            "id": "11111111-1111-4111-8111-111111111111",
            "skill_id": "catalog-skill",
            "title": "Skill catalog-skill",
            "description": "A described skill",
            "publisher": {"id": "22222222-2222-4222-8222-222222222222", "display_name": "Official catalog-skill", "kind": "official"},
            "pricing": "free",
            "price_micro": 0,
            "currency": "EUR",
            "version": 1,
            "permissions": ["storage.read", "net.local"],
            "min_buddy_version": "",
            "changelog": "first",
            "official": true
        }"#;
        let row: CatalogRow = serde_json::from_str(json).unwrap();
        assert_eq!(row.id, "11111111-1111-4111-8111-111111111111");
        assert_eq!(row.skill_id, "catalog-skill");
        assert_eq!(row.pricing, Pricing::Free);
        assert_eq!(row.publisher.kind, PublisherKind::Official);
        assert_eq!(row.version, 1);
        assert_eq!(row.permissions, ["storage.read", "net.local"]);
        assert!(row.official);
    }

    #[test]
    fn parses_the_exact_listing_detail_and_version_fixture() {
        let json = r#"{
            "id": "11111111-1111-4111-8111-111111111111",
            "skill_id": "catalog-skill",
            "title": "Skill catalog-skill",
            "description": "A described skill",
            "publisher": {"id": "22222222-2222-4222-8222-222222222222", "display_name": "Official", "kind": "unofficial"},
            "pricing": "paid",
            "price_micro": 2000000,
            "currency": "EUR",
            "version": 2,
            "permissions": ["storage.read"],
            "min_buddy_version": "0.2.0",
            "changelog": "second version",
            "official": false,
            "versions": [
                {
                    "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                    "version": 2,
                    "manifest": {"permissions": ["storage.read"], "entry": "main.js", "custom": [1, true, null]},
                    "artifact_hash": "48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2",
                    "artifact_size": 142,
                    "encryption": {"algorithm": "hmac-ctr-v1", "key_id": "33333333-3333-4333-8333-333333333333", "key_algorithm": "x25519-hmac-ctr-v1"},
                    "signature": "9e5f8e6510b086ea9c3fb16e2f9d6fb59e1b86c3c59550a75c9f08eb8c3828d2ba02a4705a9c9854627dff4b2e36e796cc7281aaca38d8814dd1b10bef25f30b",
                    "signing_key": "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
                    "review_status": "approved",
                    "changelog": "second version",
                    "min_buddy_version": "0.2.0",
                    "published_at": "2026-12-25T10:00:00+00:00"
                }
            ]
        }"#;
        let detail: ListingDetail = serde_json::from_str(json).unwrap();
        assert_eq!(detail.listing.version, 2);
        assert_eq!(detail.listing.pricing, Pricing::Paid);
        assert_eq!(detail.listing.price_micro, 2_000_000);
        assert_eq!(detail.versions.len(), 1);
        let version = &detail.versions[0];
        assert_eq!(version.id, "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
        assert_eq!(version.encryption.algorithm, "hmac-ctr-v1");
        assert_eq!(version.manifest["permissions"][0], "storage.read");
        assert_eq!(version.manifest["custom"], serde_json::json!([1, true, null]));
        assert_eq!(version.published_at.as_deref(), Some("2026-12-25T10:00:00+00:00"));
    }

    #[test]
    fn parses_entitlement_list_and_free_grant_shapes() {
        let list = r#"{"data":[{
            "id":"44444444-4444-4444-8444-444444444444",
            "listing_id":"11111111-1111-4111-8111-111111111111",
            "skill_id":"free-skill",
            "title":"Free",
            "version":1,
            "kind":"free",
            "state":"granted",
            "granted_at":"2026-12-25T10:00:00+00:00",
            "expires_at":null
        }]}"#;
        #[derive(Deserialize)]
        struct ListEnvelope {
            data: Vec<Entitlement>,
        }
        #[derive(Deserialize)]
        struct OneEnvelope {
            data: Entitlement,
        }
        let env: ListEnvelope = serde_json::from_str(list).unwrap();
        assert_eq!(env.data[0].skill_id.as_deref(), Some("free-skill"));
        assert_eq!(env.data[0].state, EntitlementState::Granted);
        assert_eq!(env.data[0].expires_at, None);
        assert!(env.data[0].state.is_granted());

        let grant = r#"{"data":{"id":"44444444-4444-4444-8444-444444444444","listing_id":"11111111-1111-4111-8111-111111111111","kind":"free","state":"granted"}}"#;
        let env: OneEnvelope = serde_json::from_str(grant).unwrap();
        assert_eq!(env.data.skill_id, None);
        assert_eq!(env.data.version, None);
        assert_eq!(env.data.kind, EntitlementKind::Free);
    }

    #[test]
    fn parses_device_wrapped_key_and_redacts_their_debug() {
        let device: Device = serde_json::from_str(
            r#"{"id":"55555555-5555-4555-8555-555555555555","public_key":"3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08=","status":"active"}"#,
        )
        .unwrap();
        assert_eq!(device.status, DeviceStatus::Active);
        assert!(format!("{device:?}").contains("<redacted>"));
        assert!(!format!("{device:?}").contains("3p7bfXt9"));

        let key: WrappedKey = serde_json::from_str(
            r#"{"algorithm":"x25519-hmac-ctr-v1","key_id":"33333333-3333-4333-8333-333333333333","version":1,"wrapped_key":"3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08QERITFBUWFxgZGhscHR4fjA4ECqESDTObp2LelVfTXWw5zsKQfi/DlDCgYE6r0FP3KJnagJlTsAfiLnmd70LWOHbrcifPcmP1ZUSg+ZUatg=="}"#,
        )
        .unwrap();
        assert_eq!(key.algorithm, "x25519-hmac-ctr-v1");
        assert_eq!(key.version, 1);
        assert!(format!("{key:?}").contains("<redacted>"));
        assert!(!format!("{key:?}").contains("3p7bfXt9"));
    }

    #[test]
    fn parses_publisher_application_and_earnings_fixtures() {
        let app: PublisherApplication = serde_json::from_str(
            r#"{
            "id":"66666666-6666-4666-8666-666666666666",
            "skill_id":"author-skill",
            "title":"Author Skill",
            "display_name":"Independent Author",
            "status":"pending",
            "kyc_status":"pending",
            "pricing":"paid",
            "currency":"EUR",
            "proposed_price_min_micro":1000000,
            "proposed_price_max_micro":5000000,
            "approved_price_min_micro":null,
            "approved_price_max_micro":null,
            "decision_reason":"",
            "created_at":"2026-12-25T10:00:00+00:00",
            "reviewed_at":null
        }"#,
        )
        .unwrap();
        assert_eq!(app.status, ApplicationStatus::Pending);
        assert_eq!(app.kyc_status, KycStatus::Pending);
        assert_eq!(app.pricing, Pricing::Paid);
        assert_eq!(app.decision_reason, "");
        assert_eq!(app.approved_price_min_micro, None);

        let earnings: Earnings = serde_json::from_str(
            r#"{
            "publisher":{"id":"77777777-7777-4777-8777-777777777777","display_name":"Unofficial","kind":"unofficial","kyc_status":"approved"},
            "accrued_micro":0,
            "withheld_micro":142500,
            "paid_micro":1282500,
            "payouts":[{
                "id":"88888888-8888-4888-8888-888888888888",
                "sale_ref":"99999999-9999-4999-8999-999999999999",
                "listing_id":"11111111-1111-4111-8111-111111111111",
                "skill_id":"catalog-skill",
                "gross_micro":2000000,
                "vat_micro":0,
                "net_micro":2000000,
                "cost_micro":100000,
                "profit_micro":1900000,
                "share_bp":7500,
                "share_micro":1425000,
                "platform_bp":2500,
                "platform_micro":475000,
                "withheld_micro":142500,
                "paid_micro":1282500,
                "offset_micro":0,
                "unpaid_micro":0,
                "withholding_tax_record_id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                "currency":"EUR",
                "status":"paid",
                "created_at":"2026-12-25T10:00:00+00:00",
                "paid_at":"2026-12-26T10:00:00+00:00"
            }]
        }"#,
        )
        .unwrap();
        let publisher = earnings.publisher.unwrap();
        assert_eq!(publisher.kind, PublisherKind::Unofficial);
        assert_eq!(publisher.kyc_status, KycStatus::Approved);
        assert_eq!(earnings.payouts[0].share_bp, 7500);
        assert_eq!(earnings.payouts[0].status, PayoutStatus::Paid);
        assert_eq!(earnings.payouts[0].listing_id.as_deref(), Some("11111111-1111-4111-8111-111111111111"));
        assert_eq!(earnings.payouts[0].skill_id.as_deref(), Some("catalog-skill"));
        assert_eq!(earnings.payouts[0].created_at.as_deref(), Some("2026-12-25T10:00:00+00:00"));
        assert_eq!(earnings.payouts[0].paid_at.as_deref(), Some("2026-12-26T10:00:00+00:00"));
        assert_eq!(earnings.payouts[0].withholding_tax_record_id.as_deref(), Some("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"));

        let empty: Earnings = serde_json::from_str(r#"{"publisher":null,"accrued_micro":0,"withheld_micro":0,"paid_micro":0,"payouts":[]}"#).unwrap();
        assert!(empty.publisher.is_none());
        assert!(empty.payouts.is_empty());
    }

    #[test]
    fn parses_the_exact_error_envelopes() {
        let forbidden: ErrorEnvelope = serde_json::from_str(
            r#"{"error":{"code":"forbidden","message":"An entitlement is required.","metadata":{"reason":"entitlement_required"}}}"#,
        )
        .unwrap();
        assert_eq!(forbidden.error.code, "forbidden");
        assert_eq!(forbidden.error.metadata.reason.as_deref(), Some("entitlement_required"));

        let unavailable: ErrorEnvelope = serde_json::from_str(
            r#"{"error":{"code":"unavailable","message":"The artifact could not be verified.","metadata":{"reason":"artifact_verification_failed"}}}"#,
        )
        .unwrap();
        assert_eq!(unavailable.error.metadata.reason.as_deref(), Some("artifact_verification_failed"));

        let plain: ErrorEnvelope = serde_json::from_str(r#"{"error":{"code":"not_found","message":"Not found."}}"#).unwrap();
        assert_eq!(plain.error.metadata.reason, None);
    }

    #[test]
    fn reads_unknown_fields_and_enum_values_leniently() {
        let row: CatalogRow = serde_json::from_str(
            r#"{
            "id":"id","skill_id":"s","title":"t","description":"d",
            "publisher":{"id":"p","display_name":"n","kind":"future-kind","extra":1},
            "pricing":"subscription","price_micro":0,"currency":"EUR","version":1,
            "permissions":[],"min_buddy_version":"","changelog":"","official":false,
            "review_status":"approved","future_field":true
        }"#,
        )
        .unwrap();
        assert_eq!(row.publisher.kind, PublisherKind::Other);
        assert_eq!(row.pricing, Pricing::Other);

        let version: VersionPublic = serde_json::from_str(
            r#"{
            "id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "version":1,
            "manifest":{"permissions":[],"entry":"x"},
            "artifact_hash":"aa","artifact_size":0,
            "encryption":{"algorithm":"hmac-ctr-v1","key_id":"k","key_algorithm":"x25519-hmac-ctr-v1"},
            "signature":"bb","signing_key":"cc",
            "published_at":null,
            "future_field":"ignored"
        }"#,
        )
        .unwrap();
        assert_eq!(version.review_status, "");
        assert_eq!(version.published_at, None);
        assert_eq!(version.changelog, "");

        let app: PublisherApplication = serde_json::from_str(
            r#"{
            "id":"i","skill_id":"s","title":"t","display_name":"d",
            "status":"withdrawn","kyc_status":"manual_review","currency":"EUR",
            "proposed_price_min_micro":1,"proposed_price_max_micro":2,
            "created_at":"now"
        }"#,
        )
        .unwrap();
        assert_eq!(app.status, ApplicationStatus::Other);
        assert_eq!(app.kyc_status, KycStatus::Other);
        assert_eq!(app.pricing, Pricing::Paid);
        assert_eq!(app.decision_reason, "");
        assert_eq!(app.approved_price_max_micro, None);
        assert_eq!(app.reviewed_at, None);
    }

    #[test]
    fn rejects_a_malformed_required_field() {
        let missing_manifest = r#"{
            "version":1,"artifact_hash":"aa","artifact_size":0,
            "encryption":{"algorithm":"hmac-ctr-v1","key_id":"k","key_algorithm":"x25519-hmac-ctr-v1"},
            "signature":"bb","signing_key":"cc"
        }"#;
        assert!(serde_json::from_str::<VersionPublic>(missing_manifest).is_err());

        let bad_error = r#"{"error":{"message":"no code"}}"#;
        assert!(serde_json::from_str::<ErrorEnvelope>(bad_error).is_err());
    }
}
