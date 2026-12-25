//! The marketplace client against a scripted server on a loopback socket.

use gateway_marketplace::{
    ApplicationStatus, CatalogFilter, DeviceStatus, EntitlementKind, EntitlementState, ErrorKind, KycStatus, MarketplaceClient, MarketplaceConfig,
    Pricing, PublisherApply, PublisherKind, PublisherVersionRequest,
};
use http_stub::{Reply, Stub};
use std::time::Duration;
use uuid::Uuid;

const LISTING_ID: &str = "11111111-1111-4111-8111-111111111111";
const ENTITLEMENT_ID: &str = "44444444-4444-4444-8444-444444444444";
const DEVICE_ID: &str = "55555555-5555-4555-8555-555555555555";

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
    "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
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

const APPLICATION: &str = r#"{
    "id": "66666666-6666-4666-8666-666666666666",
    "skill_id": "author-skill",
    "title": "Author Skill",
    "display_name": "Independent Author",
    "status": "pending",
    "kyc_status": "pending",
    "currency": "EUR",
    "proposed_price_min_micro": 1000000,
    "proposed_price_max_micro": 5000000,
    "approved_price_min_micro": null,
    "approved_price_max_micro": null,
    "created_at": "2026-12-25T10:00:00+00:00",
    "reviewed_at": null
}"#;

fn data(value: &str) -> String {
    format!(r#"{{"data":{value}}}"#)
}

fn client(stub: &Stub, token: Option<&str>) -> MarketplaceClient {
    let cfg = MarketplaceConfig::new(&format!("{}/v1", stub.base), token.map(str::to_owned)).unwrap();
    MarketplaceClient::new(cfg).unwrap()
}

fn listing_id() -> Uuid {
    Uuid::parse_str(LISTING_ID).unwrap()
}

fn entitlement_id() -> Uuid {
    Uuid::parse_str(ENTITLEMENT_ID).unwrap()
}

fn device_id() -> Uuid {
    Uuid::parse_str(DEVICE_ID).unwrap()
}

#[tokio::test]
async fn public_catalog_works_anonymously_with_buddy_and_optional_filters() {
    let stub = Stub::start(vec![Reply::json(200, &data(&format!("[{ROW}]"))), Reply::json(200, &data(&format!("[{ROW}]")))]).await;
    let filter = CatalogFilter { pricing: Some("free".into()), publisher_kind: Some("official".into()), q: Some("dog".into()) };
    let rows = client(&stub, None).catalog(&filter).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].skill_id, "catalog-skill");
    assert_eq!(rows[0].pricing, Pricing::Free);
    assert_eq!(rows[0].publisher.kind, PublisherKind::Official);

    let rows = client(&stub, Some("tok")).catalog(&CatalogFilter::default()).await.unwrap();
    assert_eq!(rows[0].id, LISTING_ID);

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/v1/marketplace/catalog?buddy=golden-retriever&pricing=free&publisher_kind=official&q=dog");
    assert_eq!(reqs[0].header("authorization"), None);
    assert_eq!(reqs[1].path, "/v1/marketplace/catalog?buddy=golden-retriever");
    assert_eq!(reqs[1].header("authorization"), Some("Bearer tok"));
}

#[tokio::test]
async fn personal_endpoints_send_nothing_without_a_session_token() {
    let stub = Stub::start(vec![]).await;
    let client = client(&stub, None);
    assert_eq!(client.listings(&CatalogFilter::default()).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.listing_detail(listing_id()).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.version(listing_id(), 1).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.grant_free_entitlement(listing_id()).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.entitlements().await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.register_device("cHVibGlj").await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.wrapped_key(entitlement_id(), 1, device_id()).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.artifact(listing_id(), 1).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    let apply = PublisherApply {
        display_name: "Author".into(),
        title: "Skill".into(),
        description: "d".into(),
        skill_id: "s".into(),
        pricing: Pricing::Paid,
        price_min_micro: 1,
        price_max_micro: 2,
        currency: "EUR".into(),
        terms: String::new(),
        manifest: serde_json::json!({}),
    };
    assert_eq!(client.apply_publisher(&apply).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.publisher_applications().await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(client.publisher_earnings().await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert!(stub.requests().is_empty(), "nothing was sent");
}

#[tokio::test]
async fn listings_detail_and_version_use_the_exact_paths() {
    let detail = format!(
        r#"{{"id":"{LISTING_ID}","skill_id":"catalog-skill","title":"Skill catalog-skill","description":"A described skill","publisher":{{"id":"22222222-2222-4222-8222-222222222222","display_name":"Official","kind":"official"}},"pricing":"free","price_micro":0,"currency":"EUR","version":1,"permissions":["storage.read","net.local"],"min_buddy_version":"","changelog":"first","official":true,"versions":[{VERSION}]}}"#
    );
    let stub =
        Stub::start(vec![Reply::json(200, &data(&format!("[{ROW}]"))), Reply::json(200, &data(&detail)), Reply::json(200, &data(VERSION))]).await;
    let client = client(&stub, Some("tok"));
    let filter = CatalogFilter { q: Some("cat".into()), ..CatalogFilter::default() };
    let rows = client.listings(&filter).await.unwrap();
    assert_eq!(rows[0].id, LISTING_ID);
    let listing = client.listing_detail(listing_id()).await.unwrap();
    assert_eq!(listing.listing.skill_id, "catalog-skill");
    assert_eq!(listing.versions.len(), 1);
    assert_eq!(listing.versions[0].encryption.key_algorithm, "x25519-hmac-ctr-v1");
    let version = client.version(listing_id(), 1).await.unwrap();
    assert_eq!(version.version, 1);
    assert_eq!(version.review_status, "approved");

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/v1/marketplace/listings?q=cat");
    assert_eq!(reqs[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, format!("/v1/marketplace/listings/{LISTING_ID}"));
    assert_eq!(reqs[2].method, "GET");
    assert_eq!(reqs[2].path, format!("/v1/marketplace/listings/{LISTING_ID}/versions/1"));
    assert!(reqs[2].header("authorization").is_some());
}

#[tokio::test]
async fn free_entitlement_is_an_empty_post_and_entitlements_list() {
    let grant = format!(r#"{{"id":"{ENTITLEMENT_ID}","listing_id":"{LISTING_ID}","kind":"free","state":"granted"}}"#);
    let listed = format!(
        r#"[{{"id":"{ENTITLEMENT_ID}","listing_id":"{LISTING_ID}","skill_id":"catalog-skill","title":"Skill catalog-skill","version":1,"kind":"free","state":"granted","granted_at":"2026-12-25T10:00:00+00:00"}}]"#
    );
    let stub = Stub::start(vec![Reply::json(200, &data(&grant)), Reply::json(200, &data(&listed))]).await;
    let client = client(&stub, Some("tok"));
    let entitlement = client.grant_free_entitlement(listing_id()).await.unwrap();
    assert_eq!(entitlement.kind, EntitlementKind::Free);
    assert_eq!(entitlement.state, EntitlementState::Granted);
    assert!(entitlement.state.is_granted());
    assert_eq!(entitlement.skill_id, None);
    let list = client.entitlements().await.unwrap();
    assert_eq!(list[0].skill_id.as_deref(), Some("catalog-skill"));
    assert_eq!(list[0].version, Some(1));

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, format!("/v1/marketplace/listings/{LISTING_ID}/entitlement"));
    assert!(reqs[0].body.is_empty(), "the free grant has no body");
    assert_eq!(reqs[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, "/v1/marketplace/entitlements");
}

#[tokio::test]
async fn device_registration_sends_the_exact_public_key_body() {
    let stub = Stub::start(vec![Reply::json(
        200,
        &data(&format!(r#"{{"id":"{DEVICE_ID}","public_key":"3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08=","status":"active"}}"#)),
    )])
    .await;
    let device = client(&stub, Some("tok")).register_device("3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08=").await.unwrap();
    assert_eq!(device.id, DEVICE_ID);
    assert_eq!(device.status, DeviceStatus::Active);
    assert!(format!("{device:?}").contains("<redacted>"));

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/v1/marketplace/devices");
    assert_eq!(reqs[0].header("authorization"), Some("Bearer tok"));
    assert!(reqs[0].header("content-type").unwrap().starts_with("application/json"));
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body, serde_json::json!({"public_key": "3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08="}));
}

#[tokio::test]
async fn wrapped_key_queries_by_device_id_and_artifact_returns_encrypted_bytes() {
    let wrapped = r#"{"algorithm":"x25519-hmac-ctr-v1","key_id":"33333333-3333-4333-8333-333333333333","version":1,"wrapped_key":"3p7bfXt9wbTTW2HC7OQ1Nz+DQ8hbeGdNrfx+FG+IK08QERITFBUWFxgZGhscHR4fjA4ECqESDTObp2LelVfTXWw5zsKQfi/DlDCgYE6r0FP3KJnagJlTsAfiLnmd70LWOHbrcifPcmP1ZUSg+ZUatg=="}"#;
    let blob = vec![0u8, 1, 2, 3, 250, 251, 252, 253];
    let artifact_reply = Reply {
        status: 200,
        headers: vec![("Content-Type".into(), "application/octet-stream".into())],
        chunks: vec![blob.clone()],
        pause: Duration::ZERO,
        truncate: false,
    };
    let stub = Stub::start(vec![Reply::json(200, &data(wrapped)), artifact_reply]).await;
    let client = client(&stub, Some("tok"));
    let key = client.wrapped_key(entitlement_id(), 1, device_id()).await.unwrap();
    assert_eq!(key.algorithm, "x25519-hmac-ctr-v1");
    assert_eq!(key.version, 1);
    assert!(format!("{key:?}").contains("<redacted>"));
    let bytes = client.artifact(listing_id(), 1).await.unwrap();
    assert_eq!(bytes, blob);

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, format!("/v1/marketplace/entitlements/{ENTITLEMENT_ID}/versions/1/key?device_id={DEVICE_ID}"));
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, format!("/v1/marketplace/listings/{LISTING_ID}/versions/1/artifact"));
    assert_eq!(reqs[1].header("accept"), Some("application/octet-stream"));
}

#[tokio::test]
async fn publisher_apply_list_and_earnings_use_the_contract_shapes() {
    let earnings = r#"{
        "publisher": {"id":"77777777-7777-4777-8777-777777777777","display_name":"Unofficial","kind":"unofficial","kyc_status":"approved"},
        "accrued_micro": 0,
        "withheld_micro": 142500,
        "paid_micro": 1282500,
        "payouts": [{
            "id":"88888888-8888-4888-8888-888888888888",
            "sale_ref":"99999999-9999-4999-8999-999999999999",
            "gross_micro":2000000,"vat_micro":0,"net_micro":2000000,"cost_micro":100000,
            "profit_micro":1900000,"share_bp":7500,"share_micro":1425000,
            "platform_bp":2500,"platform_micro":475000,"withheld_micro":142500,
            "paid_micro":1282500,"offset_micro":0,"unpaid_micro":0,
            "withholding_tax_record_id":null,"currency":"EUR","status":"paid"
        }]
    }"#;
    let stub = Stub::start(vec![
        Reply::json(200, &data(APPLICATION)),
        Reply::json(200, &data(&format!("[{APPLICATION}]"))),
        Reply::json(200, &data(earnings)),
    ])
    .await;
    let client = client(&stub, Some("tok"));
    let apply = PublisherApply {
        display_name: "Independent Author".into(),
        title: "Author Skill".into(),
        description: "Public description only".into(),
        skill_id: "author-skill".into(),
        pricing: Pricing::Paid,
        price_min_micro: 1_000_000,
        price_max_micro: 5_000_000,
        currency: "EUR".into(),
        terms: "terms".into(),
        manifest: serde_json::json!({"permissions": ["storage.read"], "entry": "main.js"}),
    };
    let application = client.apply_publisher(&apply).await.unwrap();
    assert_eq!(application.status, ApplicationStatus::Pending);
    assert_eq!(application.kyc_status, KycStatus::Pending);
    assert_eq!(application.approved_price_min_micro, None);
    let applications = client.publisher_applications().await.unwrap();
    assert_eq!(applications.len(), 1);
    assert_eq!(applications[0].skill_id, "author-skill");
    let earnings = client.publisher_earnings().await.unwrap();
    assert_eq!(earnings.withheld_micro, 142_500);
    assert_eq!(earnings.payouts[0].share_bp, 7500);
    assert_eq!(earnings.publisher.unwrap().display_name, "Unofficial");

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/v1/marketplace/publisher/apply");
    assert!(reqs[0].header("content-type").unwrap().starts_with("application/json"));
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "display_name": "Independent Author",
            "title": "Author Skill",
            "description": "Public description only",
            "skill_id": "author-skill",
            "pricing": "paid",
            "price_min_micro": 1_000_000,
            "price_max_micro": 5_000_000,
            "currency": "EUR",
            "terms": "terms",
            "manifest": {"permissions": ["storage.read"], "entry": "main.js"}
        })
    );
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, "/v1/marketplace/publisher/applications");
    assert_eq!(reqs[2].method, "GET");
    assert_eq!(reqs[2].path, "/v1/marketplace/publisher/earnings");
}

#[tokio::test]
async fn publisher_versions_submit_and_list_an_owned_listing() {
    let version = format!(
        r#"{{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","listing_id":"{LISTING_ID}","skill_id":"author-skill","version":2,"review_status":"submitted","manifest":{{"permissions":[],"entry":"main.js"}},"artifact_hash":"48f1ac56bee6b64f70ef719b83a6d4ffa2c5ca4a8e92d423c9514a380d83a1c2","artifact_size":142,"changelog":"edited","min_buddy_version":"","decision_reason":"","created_at":"2026-12-25T10:00:00+00:00","reviewed_at":null,"published_at":null,"yanked_at":null}}"#
    );
    let stub = Stub::start(vec![Reply::json(200, &data(&version)), Reply::json(200, &data(&format!("[{version}]")))]).await;
    let client = client(&stub, Some("tok"));
    let request = PublisherVersionRequest {
        manifest: serde_json::json!({"permissions": [], "entry": "main.js"}),
        artifact_base64: "aGVsbG8=".into(),
        changelog: "edited".into(),
        min_buddy_version: String::new(),
        skill_id: Some("author-skill".into()),
    };
    let submitted = client.submit_publisher_version(listing_id(), &request).await.unwrap();
    assert_eq!(submitted.version, 2);
    assert_eq!(submitted.review_status, "submitted");
    assert_eq!(submitted.artifact_size, 142);
    let listed = client.publisher_versions(listing_id()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].listing_id, LISTING_ID);

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, format!("/v1/marketplace/publisher/listings/{LISTING_ID}/versions"));
    assert_eq!(reqs[0].header("authorization"), Some("Bearer tok"));
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "manifest": {"permissions": [], "entry": "main.js"},
            "artifact_base64": "aGVsbG8=",
            "changelog": "edited",
            "skill_id": "author-skill"
        })
    );
    assert_eq!(reqs[1].method, "GET");
    assert_eq!(reqs[1].path, format!("/v1/marketplace/publisher/listings/{LISTING_ID}/versions"));
}

#[tokio::test]
async fn errors_map_to_stable_codes_without_raw_server_messages() {
    let stub = Stub::start(vec![
        Reply::json(401, r#"{"error":{"code":"unauthorized","message":"Your sign-in was not accepted."}}"#),
        Reply::json(403, r#"{"error":{"code":"forbidden","message":"An entitlement is required.","metadata":{"reason":"entitlement_required"}}}"#),
        Reply::json(403, r#"{"error":{"code":"forbidden","message":"User publishers are not enabled.","metadata":{"reason":"user_publishers_disabled"}}}"#),
        Reply::json(404, r#"{"error":{"code":"not_found","message":"The listing is not offered."}}"#),
        Reply::json(400, r#"{"error":{"code":"invalid_request","message":"bad body"}}"#),
        Reply::json(409, r#"{"error":{"code":"idempotency_conflict","message":"same key, other body"}}"#),
        Reply::json(503, r#"{"error":{"code":"unavailable","message":"The artifact could not be verified.","metadata":{"reason":"artifact_verification_failed"}}}"#),
        Reply::json(500, "<html>vendor name leaked here</html>"),
        Reply::json(200, "this is secret malformed response text"),
    ])
    .await;
    let client = client(&stub, Some("tok"));

    let unauthorized = client.entitlements().await.unwrap_err();
    assert_eq!(unauthorized.kind, ErrorKind::Unauthorized);
    assert_eq!(unauthorized.code(), "unauthorized");
    assert!(unauthorized.is_signed_out());
    assert!(!unauthorized.detail.contains("sign-in was not accepted"));

    let entitlement = client.listing_detail(listing_id()).await.unwrap_err();
    assert_eq!(entitlement.kind, ErrorKind::Forbidden);
    assert_eq!(entitlement.reason.as_deref(), Some("entitlement_required"));
    assert!(entitlement.is_entitlement_required());

    let disabled = client
        .apply_publisher(&PublisherApply {
            display_name: "A".into(),
            title: "B".into(),
            description: "C".into(),
            skill_id: "s".into(),
            pricing: Pricing::Paid,
            price_min_micro: 1,
            price_max_micro: 2,
            currency: "EUR".into(),
            terms: String::new(),
            manifest: serde_json::json!({}),
        })
        .await
        .unwrap_err();
    assert!(disabled.is_user_publishers_disabled());

    let missing = client.version(listing_id(), 1).await.unwrap_err();
    assert_eq!(missing.kind, ErrorKind::NotFound);
    assert_eq!(missing.code(), "not_found");

    let invalid = client.grant_free_entitlement(listing_id()).await.unwrap_err();
    assert_eq!(invalid.kind, ErrorKind::InvalidRequest);
    assert_eq!(invalid.code(), "invalid_request");

    let conflict = client.publisher_applications().await.unwrap_err();
    assert_eq!(conflict.kind, ErrorKind::IdempotencyConflict);
    assert_eq!(conflict.code(), "idempotency_conflict");

    let tampered = client.publisher_earnings().await.unwrap_err();
    assert_eq!(tampered.kind, ErrorKind::Unavailable);
    assert!(tampered.is_artifact_verification_failed());
    assert_eq!(tampered.reason.as_deref(), Some("artifact_verification_failed"));
    assert!(!tampered.is_transient());

    let server_error = client.catalog(&CatalogFilter::default()).await.unwrap_err();
    assert_eq!(server_error.kind, ErrorKind::Unavailable);
    assert!(!server_error.detail.contains("vendor name leaked"));

    let malformed = client.catalog(&CatalogFilter::default()).await.unwrap_err();
    assert_eq!(malformed.kind, ErrorKind::Invalid);
    assert_eq!(malformed.code(), "invalid");
    assert!(!malformed.detail.contains("secret malformed"));

    // The bearer token never appears in a diagnostic either.
    assert!(!unauthorized.detail.contains("tok"));
    assert!(!format!("{unauthorized:?}").contains("tok"));
}

#[tokio::test]
async fn artifact_with_a_non_octet_stream_success_is_invalid() {
    let stub = Stub::start(vec![Reply::json(200, r#"{"not":"bytes"}"#)]).await;
    let err = client(&stub, Some("tok")).artifact(listing_id(), 1).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
}

#[tokio::test]
async fn an_unreachable_server_maps_to_unreachable() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = MarketplaceConfig::new(&format!("http://127.0.0.1:{port}/v1"), Some("tok".into())).unwrap();
    let client = MarketplaceClient::new(cfg).unwrap();
    let err = client.entitlements().await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unreachable);
    assert_eq!(err.code(), "unreachable");
    assert!(err.is_transient());
}
