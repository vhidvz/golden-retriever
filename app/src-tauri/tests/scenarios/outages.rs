//! SC-60, SC-61 and SC-63 to SC-66: failures before the stream, an unavailable gateway, and
//! the two route switches.

use crate::support::{self, Fixture, assert_clean, persisted_attempts};
use gateway_sim::Fault;
use golden_retriever_lib::testing;
use std::sync::Arc;

const PLAN_1M: &str = "cloud_pass_1m";

fn cancel() -> Arc<tokio::sync::Notify> {
    Arc::new(tokio::sync::Notify::new())
}

fn charged_for_hi() -> i64 {
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    support::price_micro(support::actual_cost_micro(&model, "hi"), support::MARGIN_BP)
}

/// Runs one metered turn with the prompt "hi".
async fn run_metered(state: &testing::AppState, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, testing::Route::Metered, support::METERED_MODEL, "hi", false), &events, cancel()).await;
    events
}

/// Runs one pass turn with the prompt "hi".
async fn run_pass(state: &testing::AppState, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, testing::Route::TimePass, support::PASS_MODEL, "hi", false), &events, cancel()).await;
    events
}

// SC-60: each failure before the stream maps to its own code; nothing is charged, and the
// person can retry.
#[tokio::test]
async fn sc_60_failures_before_the_stream_map_to_their_codes() {
    let fixture = Fixture::start("sc60", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;

    for (code, expected, retry_after) in [
        (500_u16, testing::FailureCode::Unavailable, None),
        (502, testing::FailureCode::Unavailable, None),
        (503, testing::FailureCode::Unavailable, None),
        (429, testing::FailureCode::RateLimited, Some(30_u64)),
    ] {
        fixture
            .sim
            .control()
            .set_fault(Fault::Status { path: "models/v1/chat/completions".into(), code, retry_after })
            .await
            .expect("fail the chat before the stream");
        let events = run_metered(&state, &format!("sc60-{code}")).await;
        assert_eq!(events.failed(), [(expected, None)], "HTTP {code} maps to its code");
        assert!(events.deltas().is_empty(), "HTTP {code}: nothing streamed");
        let record = support::records(&state).remove(0);
        assert_eq!(record.request_state, testing::RequestState::Failed);
        assert_eq!(record.settlement, testing::Settlement::NotApplicable, "HTTP {code}: nothing is charged");
        state.account.refresh_entitlements(&state).await;
        assert_eq!(
            state.account.entitlements().credits,
            testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) },
            "HTTP {code}: the balance did not move"
        );
        fixture.sim.control().clear_faults().await.expect("clear the fault");
    }

    // With the gateway back, the same request succeeds.
    let events = run_metered(&state, "sc60-retry").await;
    assert!(events.finished(), "the person can retry: {:?}", events.all());
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged_for_hi()) });
    assert_clean(&fixture.sim);
}

// SC-61: the payment gateway is down while the creation is in flight; the attempt stays
// Creating and resumes with the same key when the gateway is back. The refused-answer variant
// (three 503s, the app's retry loop) is the first half; the transport variant (the gateway's
// address points at a dead loopback port, so every connection is refused) is the second.
#[tokio::test]
async fn sc_61_an_unavailable_payment_gateway_leaves_the_attempt_creating() {
    let fixture = Fixture::start("sc61", support::sim_config()).await;
    let state = fixture.state();
    fixture
        .sim
        .control()
        .set_fault(Fault::Status { path: "pay/v1/checkout/sessions".into(), code: 503, retry_after: None })
        .await
        .expect("refuse every creation");

    let before = fixture.sim.requests_served();
    let error = match testing::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await {
        Ok(_) => panic!("the creation must fail"),
        Err(error) => error,
    };
    assert_eq!(error.code, "unavailable", "the gateway is unavailable");
    assert_eq!(fixture.sim.requests_served() - before, 4, "one catalogue read and three creation tries");
    let attempts = persisted_attempts(&fixture.paths);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["state"]["state"], "creating", "the attempt is kept resumable");
    assert_clean(&fixture.sim);

    // The transport path: the payment gateway's address is a dead loopback port, so the
    // connection itself is refused. The resumable attempt survives three such failures.
    support::write_gateways_with_payment_base(&fixture.paths, &fixture.sim, "http://127.0.0.1:9");
    state.reload_connections();
    for _ in 0..3 {
        let error = match testing::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await {
            Ok(_) => panic!("the unreachable gateway must fail"),
            Err(error) => error,
        };
        assert_eq!(error.code, "unreachable", "the connection was refused");
        assert_eq!(persisted_attempts(&fixture.paths)[0]["state"]["state"], "creating", "the attempt is still resumable");
    }

    // The gateway comes back: the same attempt resumes with its fixed key and one session.
    support::write_gateways(&fixture.paths, &fixture.sim);
    state.reload_connections();
    fixture.sim.control().clear_faults().await.expect("the sim is back too");
    let resumed = support::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await;
    assert_eq!(support::attempt_id(&resumed), attempts[0]["id"].as_str().unwrap(), "the same attempt resumes");
    assert_eq!(resumed["state"], "awaiting_payment");
    let key = attempts[0]["idempotency_key"].as_str().expect("the fixed key");
    let report = fixture.sim.control().account_report(gateway_sim::SIM_ACCOUNT_ID).await.expect("read the account report");
    assert_eq!(report["data"]["sessions"], 1, "one session, created on the resume");
    assert_eq!(report["data"]["client_keys"], serde_json::json!([key]), "under the attempt's fixed key");
    assert_clean(&fixture.sim);
}

// SC-63: a processor failure refuses the checkout as unavailable and changes nothing else.
#[tokio::test]
async fn sc_63_a_failing_processor_reads_as_unavailable_and_changes_nothing() {
    let fixture = Fixture::start("sc63", support::sim_config()).await;
    let state = fixture.state();
    state.account.refresh_entitlements(&state).await;
    fixture
        .sim
        .control()
        .set_fault(Fault::Status { path: "pay/v1/checkout/sessions".into(), code: 500, retry_after: None })
        .await
        .expect("the processor fails");

    let error = match testing::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await {
        Ok(_) => panic!("the checkout must fail"),
        Err(error) => error,
    };
    assert_eq!(error.code, "unavailable", "the payment gateway is unavailable");
    state.account.refresh_entitlements(&state).await;
    let entitlements = state.account.entitlements();
    assert_eq!(entitlements.time_pass, testing::TimePassState::Inactive { expired_at: None }, "the pass is unaffected");
    assert_eq!(entitlements.credits, testing::CreditState::Balance { remaining: testing::MicroUsd(0) }, "the credit is unaffected");
    assert_clean(&fixture.sim);

    fixture.sim.control().clear_faults().await.expect("the processor is back");
    let resumed = support::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await;
    assert_eq!(resumed["state"], "awaiting_payment");
    assert_clean(&fixture.sim);
}

// SC-64: a failed entitlement refresh reads "unknown", never "none", and the gateway still
// decides every request.
#[tokio::test]
async fn sc_64_a_failed_refresh_reads_unknown_and_the_gateway_still_decides() {
    let fixture = Fixture::start("sc64", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let _ = support::buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    assert!(matches!(state.account.entitlements().time_pass, testing::TimePassState::Active { .. }));
    assert!(matches!(state.account.entitlements().credits, testing::CreditState::Balance { .. }));

    fixture.clock.advance(90.0);
    for path in ["models/v1/access/time-pass", "models/v1/credits"] {
        fixture
            .sim
            .control()
            .set_fault(Fault::Status { path: path.to_owned(), code: 500, retry_after: None })
            .await
            .expect("fail the entitlement reads");
    }
    state.account.refresh_entitlements(&state).await;
    let entitlements = state.account.entitlements();
    assert_eq!(entitlements.time_pass, testing::TimePassState::Unknown, "a failed read is unknown, never inactive");
    assert_eq!(entitlements.credits, testing::CreditState::Unknown, "a failed read is unknown, never zero");
    let overview = testing::account_overview(&state).await;
    assert_eq!(overview["entitlements"]["time_pass"]["state"], "unknown");
    assert_eq!(overview["entitlements"]["credits"]["state"], "unknown");
    assert_eq!(overview["entitlements"]["age_secs"], 90.0, "the age is the last successful read's, not the failed refresh's");

    // The gateway still decides: the pass is active there, so a pass answer is served.
    let events = run_pass(&state, "sc64").await;
    assert!(events.finished(), "the gateway decides every request: {:?}", events.all());
    assert_clean(&fixture.sim);
}

// SC-65: a paid route's sales are switched off; its plans read not offered, while an existing
// pass and the other routes keep working.
#[tokio::test]
async fn sc_65_a_route_with_sales_off_keeps_the_other_routes() {
    let fixture = Fixture::start("sc65", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let end = support::buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let events = run_pass(&state, "sc65-before").await;
    assert!(events.finished(), "the existing pass works: {:?}", events.all());

    fixture
        .sim
        .control()
        .set_fault(Fault::RouteSwitch { route: "time_pass".into(), sales: false, service: true })
        .await
        .expect("switch the pass route's sales off");
    let before = fixture.sim.requests_served();
    let error = match testing::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }).await {
        Ok(_) => panic!("the plan must not be offered"),
        Err(error) => error,
    };
    assert_eq!(error.code, "not_offered", "its plans read not offered yet");
    assert_eq!(fixture.sim.requests_served() - before, 1, "no checkout was sent");

    let events = run_pass(&state, "sc65-existing").await;
    assert!(events.finished(), "an existing pass keeps working: {:?}", events.all());
    assert_eq!(support::expires_at(&state), end, "its time is unchanged");
    let events = run_metered(&state, "sc65-metered").await;
    assert!(events.finished(), "the metered route is unaffected: {:?}", events.all());

    let local = support::local_runtime(vec![support::local_chat_reply()]).await;
    let local_state = fixture.state_with_local(&local.base);
    let events = support::Events::default();
    support::drive(&local_state, support::turn("sc65-local", testing::Route::Local, "gemma4:e4b", "hi", false), &events, cancel()).await;
    assert!(events.finished(), "the local route is unaffected: {:?}", events.all());
    assert_clean(&fixture.sim);
}

// A catalogue read that fails (a wrong address, a server error) is not an empty catalogue:
// the last known list stays and the paid routes read the gateway as unreachable. A later
// successful refresh replaces the list and brings the gateway back.
#[tokio::test]
async fn a_failed_model_list_keeps_the_known_models_and_blocks_the_paid_routes() {
    let fixture = Fixture::start("list-failure", support::sim_config()).await;
    let state = fixture.state();
    testing::refresh_models(&state).await;
    assert!(testing::remote_models(&state).iter().any(|model| model.id == support::METERED_MODEL), "the list is seeded");
    assert_eq!(testing::ai_overview(&state)["gateway"]["state"], "reachable");

    fixture
        .sim
        .control()
        .set_fault(Fault::Status { path: "models/v1/models".into(), code: 404, retry_after: None })
        .await
        .expect("fail the model list like a wrong address");
    testing::refresh_models(&state).await;
    assert!(
        testing::remote_models(&state).iter().any(|model| model.id == support::METERED_MODEL),
        "a failed read does not erase the models the person was using"
    );
    let overview = testing::ai_overview(&state);
    assert_eq!(overview["gateway"]["state"], "unreachable", "the failed read is not a reachable empty catalogue");
    assert_eq!(overview["routes"]["metered"]["blocker"], "gateway_unreachable");
    assert_eq!(overview["routes"]["time_pass"]["blocker"], "gateway_unreachable");

    fixture.sim.control().clear_faults().await.expect("clear the fault");
    testing::refresh_models(&state).await;
    assert_eq!(testing::ai_overview(&state)["gateway"]["state"], "reachable", "the list returns when the address is fixed");
}

// SC-66: a paid route's service is switched off; its models disappear, a direct request is a
// gone model, existing passes keep their time, and the other routes are unaffected.
#[tokio::test]
async fn sc_66_a_route_with_its_service_off_hides_its_models() {
    let fixture = Fixture::start("sc66", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let end = support::buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    testing::refresh_models(&state).await;
    assert!(testing::remote_models(&state).iter().any(|model| model.id == support::PASS_MODEL), "the pass model is listed");

    fixture
        .sim
        .control()
        .set_fault(Fault::RouteSwitch { route: "time_pass".into(), sales: true, service: false })
        .await
        .expect("switch the pass route's service off");
    testing::refresh_models(&state).await;
    assert!(!testing::remote_models(&state).iter().any(|model| model.id == support::PASS_MODEL), "its models disappear");
    assert!(testing::remote_models(&state).iter().any(|model| model.id == support::METERED_MODEL), "the metered models remain");

    let events = run_pass(&state, "sc66").await;
    assert_eq!(events.failed(), [(testing::FailureCode::ModelGone, None)], "a direct request is a gone model");
    assert!(!testing::remote_models(&state).iter().any(|model| model.id == support::PASS_MODEL), "the failed turn's refresh keeps it gone");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(support::expires_at(&state), end, "an existing pass keeps its time while the service is off (OQ-15, provisional)");

    let events = run_metered(&state, "sc66-metered").await;
    assert!(events.finished(), "the metered route is unaffected: {:?}", events.all());
    let local = support::local_runtime(vec![support::local_chat_reply()]).await;
    let local_state = fixture.state_with_local(&local.base);
    let events = support::Events::default();
    support::drive(&local_state, support::turn("sc66-local", testing::Route::Local, "gemma4:e4b", "hi", false), &events, cancel()).await;
    assert!(events.finished(), "the local route is unaffected: {:?}", events.all());
    assert_clean(&fixture.sim);
}
