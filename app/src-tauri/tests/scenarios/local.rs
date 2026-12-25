//! SC-70 to SC-72: the local route works whatever the remote services do, and every local
//! chat is shown by the sim's request counter to have made no remote request.

use crate::support::{self, Fixture, assert_clean};
use gateway_sim::Fault;
use golden_retriever_lib::testing;
use std::sync::Arc;
use std::time::Duration;

const LOCAL_MODEL: &str = "gemma4:e4b";
const PLAN_1M: &str = "cloud_pass_1m";

fn cancel() -> Arc<tokio::sync::Notify> {
    Arc::new(tokio::sync::Notify::new())
}

/// A local stub with the replies one local chat and the two list reads need, in order.
async fn local_stub() -> http_stub::Stub {
    support::local_runtime(vec![support::local_tags_reply(), support::local_chat_reply(), support::local_tags_reply()]).await
}

/// Runs one local chat and asserts it finished, made no remote request, and left the local
/// model list alone.
async fn assert_local_chat(fixture: &Fixture, state: &testing::AppState, request: &str) {
    let before = fixture.sim.requests_served();
    let list_before: Vec<String> = state.ai.local().models().await.expect("the local list").into_iter().map(|model| model.name).collect();
    let events = support::Events::default();
    support::drive(state, support::turn(request, testing::Route::Local, LOCAL_MODEL, "hi", false), &events, cancel()).await;
    assert!(events.finished(), "{request}: the local chat finished: {:?}", events.all());
    assert!(events.failed().is_empty(), "{request}: no failure reaches the person");
    assert_eq!(events.deltas(), ["woof", "!"], "{request}: the answer streamed");
    assert_eq!(fixture.sim.requests_served(), before, "{request}: zero remote requests during the local chat");
    let list_after: Vec<String> = state.ai.local().models().await.expect("the local list").into_iter().map(|model| model.name).collect();
    assert_eq!(list_after, list_before, "{request}: the local model list is unchanged");
    assert_clean(&fixture.sim);
}

/// The metered charge of one "hi" answer, for the debt condition.
fn charged_for_hi() -> i64 {
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    support::price_micro(support::actual_cost_micro(&model, "hi"), support::MARGIN_BP)
}

// SC-70: under each remote failure in turn, a local chat streams to Finished, the mock's
// counters do not change during it, and the local model list is unchanged.
#[tokio::test]
async fn sc_70_a_local_chat_ignores_each_remote_failure() {
    // Not set up: no gateways.json at all.
    {
        let fixture = Fixture::bare("sc70-bare", support::sim_config()).await;
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        assert_local_chat(&fixture, &state, "sc70-not-set-up").await;
    }

    // Unreachable: a configured model gateway nothing listens on.
    {
        let fixture = Fixture::start("sc70-unreachable", support::sim_config()).await;
        support::write_model_gateway(&fixture.paths, "http://127.0.0.1:9/api");
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        assert_local_chat(&fixture, &state, "sc70-unreachable").await;
    }

    // 401 and 500 from the model gateway.
    for (code, tag) in [(401_u16, "sc70-401"), (500, "sc70-500")] {
        let fixture = Fixture::start(tag, support::sim_config()).await;
        fixture
            .sim
            .control()
            .set_fault(Fault::Status { path: "models/v1/chat/completions".into(), code, retry_after: None })
            .await
            .expect("fail the gateway");
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        assert_local_chat(&fixture, &state, tag).await;
    }

    // Signed out.
    {
        let fixture = Fixture::start("sc70-signed-out", support::sim_config()).await;
        let stub = local_stub().await;
        let state = support::app_state(fixture.paths.clone(), None, &stub.base, fixture.clock.clone());
        assert_local_chat(&fixture, &state, "sc70-signed-out").await;
    }

    // A pass that has ended (the account never bought one).
    {
        let fixture = Fixture::start("sc70-pass-ended", support::sim_config()).await;
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        state.account.refresh_entitlements(&state).await;
        assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: None });
        assert_local_chat(&fixture, &state, "sc70-pass-ended").await;
    }

    // An allowance at its limit: the next pass reservation does not fit.
    {
        let pass_model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::PASS_MODEL).expect("the pass model");
        let mut config = support::sim_config();
        config.settings.allowance_limit_micro = support::estimate_micro(&pass_model, "hi") + 1;
        let fixture = Fixture::start("sc70-allowance", config).await;
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        let _ = support::buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
        let first = support::Events::default();
        support::drive(&state, support::turn("sc70-pass", testing::Route::TimePass, support::PASS_MODEL, "hi", false), &first, cancel()).await;
        assert!(first.finished());
        let second = support::Events::default();
        support::drive(&state, support::turn("sc70-pass-full", testing::Route::TimePass, support::PASS_MODEL, "hi", false), &second, cancel()).await;
        assert_eq!(second.failed(), [(testing::FailureCode::AllowanceExhausted, None)], "the allowance is at its limit");
        state.account.refresh_entitlements(&state).await;
        assert_local_chat(&fixture, &state, "sc70-allowance").await;
    }

    // A zero or negative balance.
    {
        let fixture = Fixture::start("sc70-debt", support::sim_config()).await;
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        let (_, session) = support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
        let events = support::Events::default();
        support::drive(&state, support::turn("sc70-spend", testing::Route::Metered, support::METERED_MODEL, "hi", false), &events, cancel()).await;
        fixture.sim.control().refund(&session, 500).await.expect("refund the top-up");
        state.account.refresh_entitlements(&state).await;
        assert_eq!(
            state.account.entitlements().credits,
            testing::CreditState::Balance { remaining: testing::MicroUsd(-charged_for_hi()) },
            "the balance is in debt"
        );
        assert_local_chat(&fixture, &state, "sc70-debt").await;
    }

    // A route's service switched off.
    {
        let fixture = Fixture::start("sc70-service", support::sim_config()).await;
        for route in ["time_pass", "metered"] {
            fixture
                .sim
                .control()
                .set_fault(Fault::RouteSwitch { route: route.into(), sales: true, service: false })
                .await
                .expect("switch the route off");
        }
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        assert_local_chat(&fixture, &state, "sc70-service").await;
    }

    // The identity service down, and the processor down.
    for (path, tag) in [("id/token", "sc70-identity"), ("pay/v1/prices", "sc70-processor")] {
        let fixture = Fixture::start(tag, support::sim_config()).await;
        fixture.sim.control().set_fault(Fault::Status { path: path.to_owned(), code: 503, retry_after: None }).await.expect("fail the service");
        let stub = local_stub().await;
        let state = fixture.state_with_local(&stub.base);
        assert_local_chat(&fixture, &state, tag).await;
    }
}

// SC-71: with every remote failure at once and no sign-in, a local chat still streams to
// Finished with zero remote requests.
#[tokio::test]
async fn sc_71_a_local_chat_under_every_remote_failure_at_once() {
    let fixture = Fixture::start("sc71", support::sim_config()).await;
    for path in ["models/v1/chat/completions", "models/v1/models", "models/v1/credits", "models/v1/access/time-pass", "pay/v1/prices", "id/token"] {
        fixture.sim.control().set_fault(Fault::Status { path: path.to_owned(), code: 503, retry_after: None }).await.expect("fail the service");
    }
    for route in ["time_pass", "metered"] {
        fixture
            .sim
            .control()
            .set_fault(Fault::RouteSwitch { route: route.into(), sales: false, service: false })
            .await
            .expect("switch the route off");
    }
    let stub = local_stub().await;
    let state = support::app_state(fixture.paths.clone(), None, &stub.base, fixture.clock.clone());
    assert_local_chat(&fixture, &state, "sc71").await;
    assert_clean(&fixture.sim);
}

// SC-72: the mock stops mid-answer; the remote answer ends interrupted, the local chat still
// completes, and the panel keeps working. This is the one scenario that drops the sim mid-run,
// so the invariant check is made just before the drop, while the held answer's reservation and
// usage are open (which the invariants allow). It cannot be made after the drop: a dead sim
// cannot report. The post-drop evidence is the counter handle, the interrupted record and the
// Unknown entitlements.
#[tokio::test]
async fn sc_72_the_mock_stopping_mid_answer_leaves_the_local_route_working() {
    let fixture = Fixture::start("sc72", support::sim_config()).await;
    let stub = support::local_runtime(vec![support::local_chat_reply()]).await;
    let state = Arc::new(fixture.state_with_local(&stub.base));
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    // The answer is held long enough that the mock's shutdown certainly lands mid-stream.
    fixture.sim.control().set_fault(Fault::Silence(Duration::from_secs(2))).await.expect("hold the answer");

    let events = support::Events::default();
    let before = fixture.sim.requests_served();
    // The counter handle outlives the mock, so the later local chat is still checked against it.
    let counter = fixture.sim.request_counter();
    let task = support::spawn_turn(
        Arc::clone(&state),
        support::turn("sc72-remote", testing::Route::Metered, support::METERED_MODEL, "hi", false),
        events.clone(),
        cancel(),
    );
    support::wait_until(|| fixture.sim.requests_served() > before).await;
    // Let the response headers reach the client, so the kill cuts the body mid-stream rather
    // than failing the request itself.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_clean(&fixture.sim);
    drop(fixture.sim);

    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the cut answer ends").expect("the task ends");
    assert_eq!(events.failed(), [(testing::FailureCode::Interrupted, None)], "the remote answer ends interrupted: {:?}", events.all());
    assert_eq!(support::records(&state)[0].request_state, testing::RequestState::Interrupted);

    // The local chat completes, and the panel's entitlement refresh reads unknown, not none.
    let before_local = counter.served();
    let local = support::Events::default();
    support::drive(&state, support::turn("sc72-local", testing::Route::Local, LOCAL_MODEL, "hi", false), &local, cancel()).await;
    assert!(local.finished(), "{:?}", local.all());
    assert_eq!(counter.served(), before_local, "the local chat made no request, even to the dead mock's address");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Unknown, "the panel stays usable and says it does not know");
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Unknown);
}
