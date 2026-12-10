//! The client against a scripted gateway on a loopback socket.

use gateway_payments::{
    AttemptState, CheckoutLine, Offer, PaymentErrorKind, PaymentGateway, PaymentGatewayConfig, PaymentSettings, PlanPricing, Purchase,
    PurchaseAttempt, TOP_UP_LOOKUP_KEY, offer_for_plan,
};
use http_stub::{Reply, Stub};

const LOOKUP_KEYS: [&str; 4] = ["cloud_pass_1m", "cloud_pass_3m", "cloud_pass_9m", TOP_UP_LOOKUP_KEY];

fn gateway(stub: &Stub, token: Option<&str>) -> PaymentGateway {
    let settings = PaymentSettings {
        base_url: &stub.base,
        api_version: "2026-11-18.endive",
        token: token.map(str::to_owned),
        success_url: "https://pay.buddy.app/done?session_id={CHECKOUT_SESSION_ID}",
        cancel_url: "https://pay.buddy.app/cancelled",
        currency: "usd",
    };
    PaymentGateway::new(PaymentGatewayConfig::new(settings).unwrap()).unwrap()
}

const OPEN: &str = r#"{"id":"cs_test_1","object":"checkout.session","url":"https://checkout.pay.buddy.app/c/cs_test_1",
  "status":"open","payment_status":"unpaid","client_reference_id":"acct_1","expires_at":1900000000,"metadata":{}}"#;

const PRICES: &str = r#"{"object":"list","url":"/v1/prices","has_more":false,"data":[
  {"id":"price_1m","object":"price","lookup_key":"cloud_pass_1m","unit_amount":500,"currency":"usd","active":true,"product":"prod_pass"},
  {"id":"price_3m","object":"price","lookup_key":"cloud_pass_3m","unit_amount":1000,"currency":"usd","active":true,"product":"prod_pass"},
  {"id":"price_9m","object":"price","lookup_key":"cloud_pass_9m","unit_amount":2000,"currency":"usd","active":true,"product":"prod_pass"},
  {"id":"price_top","object":"price","lookup_key":"credit_top_up","unit_amount":null,"currency":"usd","active":true,"product":"prod_credits"},
  {"id":"price_partial","object":"price","active":true}
]}"#;

fn form(body: &[u8]) -> std::collections::BTreeMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

fn query(path: &str) -> Vec<(String, String)> {
    let (_, query) = path.split_once('?').expect("a query string");
    url::form_urlencoded::parse(query.as_bytes()).into_owned().collect()
}

#[tokio::test]
async fn prices_are_read_by_lookup_key() {
    let stub = Stub::start(vec![Reply::json(200, PRICES)]).await;
    let gw = gateway(&stub, Some("tok"));
    let prices = gw.prices(&LOOKUP_KEYS).await.unwrap();

    let req = &stub.requests()[0];
    let (path, _) = req.path.split_once('?').expect("a query string");
    assert_eq!((req.method.as_str(), path), ("GET", "/v1/prices"));
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
    assert_eq!(req.header("stripe-version"), Some("2026-11-18.endive"));
    let parsed = query(&req.path);
    let pairs: Vec<(&str, &str)> = parsed.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    assert_eq!(
        pairs,
        vec![
            ("lookup_keys[]", "cloud_pass_1m"),
            ("lookup_keys[]", "cloud_pass_3m"),
            ("lookup_keys[]", "cloud_pass_9m"),
            ("lookup_keys[]", "credit_top_up"),
        ],
        "all four keys, and no guessed active filter"
    );

    assert_eq!(prices.len(), 5);
    assert_eq!(prices[0].id, "price_1m");
    assert_eq!(prices[0].unit_amount, Some(500));
    assert_eq!(prices[1].lookup_key.as_deref(), Some("cloud_pass_3m"));
    assert_eq!(prices[3].lookup_key.as_deref(), Some("credit_top_up"));
    assert_eq!(prices[3].product.as_deref(), Some("prod_credits"));
    let partial = &prices[4];
    assert_eq!(partial.id, "price_partial");
    assert_eq!((partial.lookup_key.as_deref(), partial.unit_amount, partial.currency.as_str(), partial.active), (None, None, "", true));
}

#[tokio::test]
async fn creating_a_plan_checkout_sends_the_contract_fields() {
    let stub = Stub::start(vec![Reply::json(200, OPEN)]).await;
    let mut attempt = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1);
    let line = CheckoutLine::Price { id: "price_from_gateway".into() };
    let session = gateway(&stub, Some("tok")).create_checkout_session(&attempt, &line).await.unwrap();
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
    assert_eq!(f["line_items[0][price]"], "price_from_gateway");
    assert_eq!(f["line_items[0][quantity]"], "1");
    assert_eq!(f["metadata[plan]"], "cloud_pass_1m");
    assert_eq!(f["metadata[attempt]"], attempt.id);
    assert_eq!(f["success_url"], "https://pay.buddy.app/done?session_id={CHECKOUT_SESSION_ID}", "the placeholder survives encoding");
}

// The price id a checkout carries is the one the gateway returned for the lookup key, never
// a value from the settings file.
#[tokio::test]
async fn checkout_uses_the_returned_price_id() {
    let prices = r#"{"object":"list","data":[
      {"id":"price_gateway_3m","lookup_key":"cloud_pass_3m","unit_amount":1000,"currency":"usd","active":true,"product":"prod_pass"}
    ]}"#;
    let stub = Stub::start(vec![Reply::json(200, prices), Reply::json(200, OPEN)]).await;
    let gw = gateway(&stub, Some("tok"));
    let read = gw.prices(&LOOKUP_KEYS).await.unwrap();
    let offer = offer_for_plan(PlanPricing { lookup_key: "cloud_pass_3m", owner_amount_cents: 1000 }, &read, "usd");
    let Offer::Offered { price_id, amount_cents } = offer else {
        panic!("the gateway's own price is not offered: {offer:?}");
    };
    assert_eq!((price_id.as_str(), amount_cents), ("price_gateway_3m", 1000));

    let attempt = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_3m".into() }, "acct_1", 1);
    gw.create_checkout_session(&attempt, &CheckoutLine::Price { id: price_id }).await.unwrap();
    let f = form(&stub.requests()[1].body);
    assert_eq!(f["line_items[0][price]"], "price_gateway_3m");
    assert_eq!(f["line_items[0][quantity]"], "1");
    assert_eq!(f["metadata[plan]"], "cloud_pass_3m");
    assert_eq!(f["metadata[purchase]"], "time_pass");
}

#[tokio::test]
async fn a_top_up_uses_the_returned_product_and_the_amount() {
    let stub = Stub::start(vec![Reply::json(200, OPEN)]).await;
    let attempt = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 1250 }, "acct_1", 1);
    let line = CheckoutLine::Amount { product: "prod_from_gateway".into(), amount_cents: 1250 };
    gateway(&stub, Some("tok")).create_checkout_session(&attempt, &line).await.unwrap();
    let f = form(&stub.requests()[0].body);
    assert_eq!(f["line_items[0][price_data][currency]"], "usd");
    assert_eq!(f["line_items[0][price_data][product]"], "prod_from_gateway");
    assert_eq!(f["line_items[0][price_data][unit_amount]"], "1250");
    assert_eq!(f["metadata[purchase]"], "credit_top_up");
}

#[tokio::test]
async fn a_retry_after_a_lost_answer_reuses_the_same_key() {
    // First answer is cut off mid-body (outcome unknown), the retry gets the session.
    let stub = Stub::start(vec![Reply::json(200, OPEN).truncated(), Reply::json(200, OPEN)]).await;
    let gw = gateway(&stub, Some("tok"));
    let attempt = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 1250 }, "acct_1", 1);
    let line = CheckoutLine::Amount { product: "prod_credits".into(), amount_cents: 1250 };
    let err = gw.create_checkout_session(&attempt, &line).await.unwrap_err();
    assert!(err.is_transient(), "{err}");
    gw.create_checkout_session(&attempt, &line).await.unwrap();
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
async fn unsigned_or_mismatched_lines_send_nothing() {
    let stub = Stub::start(vec![]).await;
    let gw = gateway(&stub, Some("tok"));
    // A line of another kind than the purchase is a caller bug, refused before sending.
    let pass = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1);
    let mismatched = gw.create_checkout_session(&pass, &CheckoutLine::Amount { product: "prod_1".into(), amount_cents: 500 }).await.unwrap_err();
    assert_eq!(mismatched.kind, PaymentErrorKind::InvalidRequest);
    let zero = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 0 }, "acct_1", 1);
    let zero_line = CheckoutLine::Amount { product: "prod_1".into(), amount_cents: 0 };
    assert_eq!(gw.create_checkout_session(&zero, &zero_line).await.unwrap_err().kind, PaymentErrorKind::InvalidRequest);

    let unsigned = gateway(&stub, None);
    let one = PurchaseAttempt::new(Purchase::TimePass { plan: "cloud_pass_1m".into() }, "acct_1", 1);
    let one_line = CheckoutLine::Price { id: "price_1".into() };
    assert_eq!(unsigned.create_checkout_session(&one, &one_line).await.unwrap_err().kind, PaymentErrorKind::NotSignedIn);
    assert_eq!(unsigned.retrieve_checkout_session("cs_1").await.unwrap_err().kind, PaymentErrorKind::NotSignedIn);
    assert_eq!(unsigned.prices(&LOOKUP_KEYS).await.unwrap_err().kind, PaymentErrorKind::NotSignedIn);
    assert!(stub.requests().is_empty(), "nothing reached the gateway");
}

// The payment must be expanded on every read: without it a failed delayed payment (complete
// + unpaid) is indistinguishable from one still settling (SC-06).
#[tokio::test]
async fn retrieval_sends_the_expand_parameter() {
    let stub = Stub::start(vec![Reply::json(200, OPEN)]).await;
    gateway(&stub, Some("tok")).retrieve_checkout_session("cs_test_1").await.unwrap();
    let req = &stub.requests()[0];
    let (path, _) = req.path.split_once('?').expect("a query string");
    assert_eq!((req.method.as_str(), path), ("GET", "/v1/checkout/sessions/cs_test_1"));
    let pairs: Vec<(String, String)> = query(&req.path);
    assert_eq!(pairs, vec![("expand[]".to_owned(), "payment_intent".to_owned())], "the payment is expanded and nothing else is sent");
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
    assert_eq!(stub.requests()[0].path.split_once('?').unwrap().0, "/v1/checkout/sessions/cs_test_1");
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
