//! The client against a scripted gateway on a loopback socket.

use gateway_payments::{AttemptState, PaymentErrorKind, PaymentGateway, PaymentGatewayConfig, PaymentSettings, Purchase, PurchaseAttempt};
use http_stub::{Reply, Stub};
use std::collections::BTreeMap;

fn gateway(stub: &Stub, token: Option<&str>) -> PaymentGateway {
    let settings = PaymentSettings {
        base_url: &stub.base,
        api_version: "2026-11-18.endive",
        token: token.map(str::to_owned),
        success_url: "https://pay.buddy.app/done?session_id={CHECKOUT_SESSION_ID}",
        cancel_url: "https://pay.buddy.app/cancelled",
        currency: "usd",
        plan_prices: BTreeMap::from([("cloud_pass_1m".to_owned(), "price_1m".to_owned())]),
        top_up_product: Some("prod_credits".into()),
    };
    PaymentGateway::new(PaymentGatewayConfig::new(settings).unwrap()).unwrap()
}

const OPEN: &str = r#"{"id":"cs_test_1","object":"checkout.session","url":"https://checkout.pay.buddy.app/c/cs_test_1",
  "status":"open","payment_status":"unpaid","client_reference_id":"acct_1","expires_at":1900000000,"metadata":{}}"#;

fn form(body: &[u8]) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

#[tokio::test]
async fn creating_a_plan_checkout_sends_the_contract_fields() {
    let stub = Stub::start(vec![Reply::json(200, OPEN)]).await;
    let mut attempt = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1);
    let session = gateway(&stub, Some("tok")).create_checkout_session(&attempt).await.unwrap();
    attempt.created(&session).unwrap();
    assert!(matches!(attempt.state, AttemptState::AwaitingPayment { .. }));

    let req = &stub.requests()[0];
    assert_eq!((req.method.as_str(), req.path.as_str()), ("POST", "/v1/checkout/sessions"));
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
    assert_eq!(req.header("stripe-version"), Some("2026-11-18.endive"));
    assert_eq!(req.header("idempotency-key"), Some(attempt.idempotency_key.as_str()));
    assert_eq!(req.header("content-type"), Some("application/x-www-form-urlencoded"));
    let f = form(&req.body);
    assert_eq!(f["mode"], "payment");
    assert_eq!(f["client_reference_id"], "acct_1");
    assert_eq!(f["line_items[0][price]"], "price_1m");
    assert_eq!(f["line_items[0][quantity]"], "1");
    assert_eq!(f["metadata[plan]"], "cloud_pass_1m");
    assert_eq!(f["metadata[attempt]"], attempt.id);
    assert_eq!(f["success_url"], "https://pay.buddy.app/done?session_id={CHECKOUT_SESSION_ID}", "the placeholder survives encoding");
}

#[tokio::test]
async fn a_retry_after_a_lost_answer_reuses_the_same_key() {
    // First answer is cut off mid-body (outcome unknown), the retry gets the session.
    let stub = Stub::start(vec![Reply::json(200, OPEN).truncated(), Reply::json(200, OPEN)]).await;
    let gw = gateway(&stub, Some("tok"));
    let attempt = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 1250 }, "acct_1", 1);
    let err = gw.create_checkout_session(&attempt).await.unwrap_err();
    assert!(err.is_transient(), "{err}");
    gw.create_checkout_session(&attempt).await.unwrap();
    let reqs = stub.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].header("idempotency-key"), reqs[1].header("idempotency-key"));
    assert_eq!(reqs[0].body, reqs[1].body, "identical parameters, or the gateway would refuse the key");
    let f = form(&reqs[1].body);
    assert_eq!(f["line_items[0][price_data][unit_amount]"], "1250");
    assert_eq!(f["line_items[0][price_data][currency]"], "usd");
    assert_eq!(f["line_items[0][price_data][product]"], "prod_credits");
}

#[tokio::test]
async fn unoffered_or_unsigned_purchases_send_nothing() {
    let stub = Stub::start(vec![]).await;
    let gw = gateway(&stub, Some("tok"));
    let nine = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_9m".into() }, "acct_1", 1);
    assert_eq!(gw.create_checkout_session(&nine).await.unwrap_err().kind, PaymentErrorKind::NotOffered);
    assert!(!gw.offers(&nine.purchase));
    let zero = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 0 }, "acct_1", 1);
    assert_eq!(gw.create_checkout_session(&zero).await.unwrap_err().kind, PaymentErrorKind::InvalidRequest);
    let unsigned = gateway(&stub, None);
    let one = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1);
    assert_eq!(unsigned.create_checkout_session(&one).await.unwrap_err().kind, PaymentErrorKind::NotSignedIn);
    assert_eq!(unsigned.retrieve_checkout_session("cs_1").await.unwrap_err().kind, PaymentErrorKind::NotSignedIn);
    assert!(stub.requests().is_empty());
}

#[tokio::test]
async fn retrieval_validates_the_id_and_maps_errors() {
    let paid = OPEN.replace(r#""status":"open","payment_status":"unpaid""#, r#""status":"complete","payment_status":"paid""#);
    let stub = Stub::start(vec![
        Reply::json(200, &paid),
        Reply::json(
            400,
            r#"{"error":{"type":"idempotency_error","message":"Keys for idempotent requests can only be used with the same parameters"}}"#,
        ),
        Reply::json(404, r#"{"error":{"type":"invalid_request_error","message":"No such checkout.session"}}"#),
        Reply::json(429, r#"{"error":{"type":"rate_limit_error"}}"#).header("Retry-After", "2"),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));
    let session = gw.retrieve_checkout_session("cs_test_1").await.unwrap();
    assert!(session.is_settled());
    assert_eq!(stub.requests()[0].path, "/v1/checkout/sessions/cs_test_1");
    assert_eq!(gw.retrieve_checkout_session("cs_test_1").await.unwrap_err().kind, PaymentErrorKind::IdempotencyConflict);
    assert_eq!(gw.retrieve_checkout_session("cs_missing").await.unwrap_err().kind, PaymentErrorKind::NotFound);
    let limited = gw.retrieve_checkout_session("cs_x").await.unwrap_err();
    assert_eq!(limited.kind, PaymentErrorKind::RateLimited);
    assert_eq!(limited.retry_after, Some(std::time::Duration::from_secs(2)));
    for bad in ["", "../admin", "cs_1/../../x", "cs 1"] {
        assert_eq!(gw.retrieve_checkout_session(bad).await.unwrap_err().kind, PaymentErrorKind::InvalidRequest, "{bad:?}");
    }
    assert_eq!(stub.requests().len(), 4, "invalid ids never reach the network");
}
