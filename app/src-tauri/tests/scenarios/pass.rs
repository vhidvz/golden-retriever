//! SC-30 to SC-34: the pass, its allowance and its model ceiling.

use crate::support::{self, Fixture, assert_clean, buy_pass, expires_at};
use gateway_sim::Fault;
use golden_retriever_lib::testing::{self, Clock};
use std::sync::Arc;
use std::time::Duration;

const PLAN_1M: &str = "cloud_pass_1m";
const PLAN_3M: &str = "cloud_pass_3m";
/// The sim's allowance window; thirty days, as `ServerSettings::default` sets it.
const WINDOW: i64 = 30 * 24 * 60 * 60;

fn cancel() -> Arc<tokio::sync::Notify> {
    Arc::new(tokio::sync::Notify::new())
}

fn pass_model() -> gateway_sim::SimModel {
    support::sim_config().catalog.into_iter().find(|model| model.public_id == support::PASS_MODEL).expect("the pass model")
}

/// Runs one pass turn and returns its events.
async fn run_pass(state: &testing::AppState, model: &str, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, testing::Route::TimePass, model, "hi", false), &events, cancel()).await;
    events
}

/// The final usage cost the interface was told about.
fn reported_cost(events: &support::Events) -> Option<i64> {
    events
        .all()
        .into_iter()
        .filter_map(|event| match event {
            testing::ModelEvent::Usage { cost_micro_usd, .. } => Some(cost_micro_usd),
            _ => None,
        })
        .next_back()
        .flatten()
}

/// The pass's allowance as the last refresh left it.
fn allowance(state: &testing::AppState) -> testing::PassAllowance {
    state.account.entitlements().allowance.expect("the pass reports an allowance")
}

/// The latest pass purchase's fulfilment instant, from the server's activity list.
async fn last_pass_purchase_at(state: &testing::AppState) -> i64 {
    let gateway = state.connections().model_gateway.clone().expect("the gateway");
    let page = gateway.activity(None, 100).await.expect("the activity");
    let rows = serde_json::to_value(&page.data).unwrap();
    rows.as_array().unwrap().iter().filter(|row| row["kind"] == "pass_purchase").filter_map(|row| row["at"].as_i64()).max().expect("a pass purchase")
}

// SC-30: a pass answer costs nothing in the final chunk; the allowance rises by the upstream
// cost; the view carries the share used and the reset date.
#[tokio::test]
async fn sc_30_a_pass_answer_draws_the_allowance_and_costs_nothing() {
    let fixture = Fixture::start("sc30", support::sim_config()).await;
    let state = fixture.state();
    let end = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    assert!(end > state.account.entitlements().server_time);
    let before = allowance(&state);

    let events = run_pass(&state, support::PASS_MODEL, "sc30").await;
    assert!(events.finished(), "{:?}", events.all());
    assert_eq!(reported_cost(&events), Some(0), "the final chunk's cost is zero");
    let record = support::records(&state).remove(0);
    assert_eq!(record.reported_cost_micro, Some(0), "the pass answer costs the person nothing");

    state.account.refresh_entitlements(&state).await;
    let after = allowance(&state);
    assert_eq!(after.used, testing::MicroUsd(support::actual_cost_micro(&pass_model(), "hi")), "the allowance drew the upstream cost");
    assert_eq!(after.share_used_percent(), 0, "four micro-dollars of ten million rounds down");
    assert_eq!(after.resets_at, before.resets_at, "the reset date is the window's");
    assert!(after.resets_at > state.account.entitlements().server_time, "the reset date is in the future");
    assert_clean(&fixture.sim);
}

// SC-31: an exhausted allowance refuses the pass route with its own reason, leaves the credit
// alone, and metered models still work on credit.
#[tokio::test]
async fn sc_31_an_exhausted_allowance_refuses_the_pass_but_not_the_credit() {
    let model = pass_model();
    let estimate = support::estimate_micro(&model, "hi");
    let mut config = support::sim_config();
    config.settings.allowance_limit_micro = estimate + 1;
    let fixture = Fixture::start("sc31", config).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let _ = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    assert_eq!(allowance(&state).limit, testing::MicroUsd(estimate + 1));

    let events = run_pass(&state, support::PASS_MODEL, "sc31-first").await;
    assert!(events.finished(), "{:?}", events.all());
    state.account.refresh_entitlements(&state).await;
    let used = allowance(&state).used;
    assert_eq!(used, testing::MicroUsd(support::actual_cost_micro(&model, "hi")));

    let events = run_pass(&state, support::PASS_MODEL, "sc31-second").await;
    assert_eq!(events.failed(), [(testing::FailureCode::AllowanceExhausted, None)], "the reservation over the limit is refused");
    state.account.refresh_entitlements(&state).await;
    assert!(allowance(&state).resets_at > state.account.entitlements().server_time, "the reset date is shown");
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) },
        "the credit is untouched"
    );

    let metered_model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    let metered_charge = support::price_micro(support::actual_cost_micro(&metered_model, "hi"), support::MARGIN_BP);
    let events = support::Events::default();
    support::drive(&state, support::turn("sc31-metered", testing::Route::Metered, support::METERED_MODEL, "hi", false), &events, cancel()).await;
    assert!(events.finished(), "metered models still work on credit: {:?}", events.all());
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - metered_charge) });
    assert_clean(&fixture.sim);
}

// SC-32 (the reset and the extension): the allowance renews at its window's start, and a pass
// bought while one is active continues the chain.
#[tokio::test]
async fn sc_32_the_allowance_window_resets_and_an_extension_continues_the_chain() {
    let fixture = Fixture::start("sc32-reset", support::sim_config()).await;
    let state = fixture.state();
    let first_end = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let first_reset = allowance(&state).resets_at;
    let _ = run_pass(&state, support::PASS_MODEL, "sc32-use").await;
    state.account.refresh_entitlements(&state).await;
    assert!(allowance(&state).used.is_positive());

    // An extension continues the chain: the end grows, the window does not move.
    let started = support::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: PLAN_3M.to_owned() }).await;
    let attempt = support::attempt_id(&started);
    let session = support::session_id(&started);
    fixture.sim.control().pay(&session).await.expect("the extension is paid");
    testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the extension confirms");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(expires_at(&state), support::add_months(first_end, 3), "the chain grew by three calendar months");
    assert_eq!(allowance(&state).resets_at, first_reset, "the window still starts where the chain did");
    assert_eq!(allowance(&state).used, testing::MicroUsd(support::actual_cost_micro(&pass_model(), "hi")), "the used share is kept");

    // Thirty-one days later the window has renewed; the chain has not.
    let offset = 31 * 24 * 60 * 60;
    fixture.sim.control().set_fault(Fault::ClockOffset(offset)).await.expect("move the server a month on");
    fixture.clock.advance(offset as f64);
    state.account.refresh_entitlements(&state).await;
    assert_eq!(allowance(&state).used, testing::MicroUsd(0), "the allowance renewed at the window start");
    assert_eq!(allowance(&state).resets_at, first_reset + WINDOW, "the next reset is one window on");
    assert_clean(&fixture.sim);
}

// SC-32 (the gap): a pass bought after the previous one ended starts a new chain, and its
// allowance window starts with it.
#[tokio::test]
async fn sc_32_a_gap_starts_a_new_chain() {
    let fixture = Fixture::start("sc32-gap", support::sim_config()).await;
    let state = fixture.state();
    let _ = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let old_reset = allowance(&state).resets_at;

    let offset = 35 * 24 * 60 * 60;
    fixture.sim.control().set_fault(Fault::ClockOffset(offset)).await.expect("let the pass end");
    fixture.clock.advance(offset as f64);
    state.account.refresh_entitlements(&state).await;
    assert!(matches!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { .. }), "the pass ended before the new one");

    let _ = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let started_at = last_pass_purchase_at(&state).await;
    assert_eq!(allowance(&state).resets_at, started_at + WINDOW, "a new chain's window starts with its purchase");
    assert_eq!(allowance(&state).used, testing::MicroUsd(0), "the new window is unused");
    assert!(allowance(&state).resets_at > old_reset, "the reset moved with the new chain");
    assert_clean(&fixture.sim);
}

// SC-33: an answer started before the pass ends completes; the next is refused, and the panel
// shows the pass as ended.
#[tokio::test]
async fn sc_33_a_pass_that_ends_during_use_stops_the_next_answer() {
    let fixture = Fixture::start("sc33", support::sim_config()).await;
    let state = fixture.state();
    let end = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let server_time = state.account.entitlements().server_time;
    let to_end = end - server_time;

    // Two seconds before the server-side end; the app's snapshot is fresh and active.
    fixture.sim.control().set_fault(Fault::ClockOffset(to_end - 2)).await.expect("approach the pass's end");
    state.account.refresh_entitlements(&state).await;
    assert!(state.account.entitlements().pass_seconds_left(fixture.clock.mono()).is_some_and(|left| left > 0));

    // The first answer starts while the pass is active and is held mid-stream; the pass ends
    // while it runs, and the answer still completes.
    let state = Arc::new(state);
    fixture.sim.control().set_fault(Fault::Silence(Duration::from_millis(100))).await.expect("hold the answer");
    let events = support::Events::default();
    let before = fixture.sim.requests_served();
    let task = support::spawn_turn(
        Arc::clone(&state),
        support::turn("sc33-first", testing::Route::TimePass, support::PASS_MODEL, "hi", false),
        events.clone(),
        cancel(),
    );
    support::wait_until(|| fixture.sim.requests_served() > before).await;
    fixture.sim.control().set_fault(Fault::ClockOffset(to_end + 3)).await.expect("the pass ends mid-answer");
    fixture.clock.advance(5.0);
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the held answer finishes").expect("the task ends");
    assert!(events.finished(), "an answer started before expiry completes: {:?}", events.all());

    // The next answer is refused; the local view of the ended pass never sends it.
    assert_eq!(state.account.entitlements().pass_seconds_left(fixture.clock.mono()), None, "the panel sees the pass as ended");
    let before = fixture.sim.requests_served();
    let events = support::Events::default();
    support::drive(&state, support::turn("sc33-second", testing::Route::TimePass, support::PASS_MODEL, "hi", false), &events, cancel()).await;
    assert_eq!(events.failed(), [(testing::FailureCode::TimePassRequired, None)]);
    assert_eq!(fixture.sim.requests_served(), before, "the ended pass sends nothing");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: Some(end) });
    assert_clean(&fixture.sim);
}

// SC-34: a catalogue model above the pass ceiling is listed as metered, and a pass-route turn
// for it draws the wallet, never the allowance.
#[tokio::test]
async fn sc_34_a_model_above_the_pass_ceiling_is_metered() {
    let fixture = Fixture::start("sc34", support::sim_config()).await;
    let state = fixture.state();
    testing::refresh_models(&state).await;
    let listed = testing::remote_models(&state);
    let access = |id: &str| {
        let model = listed.iter().find(|model| model.id == id).unwrap_or_else(|| panic!("{id} is listed"));
        serde_json::to_value(model.access).expect("the access class is JSON")
    };
    assert_eq!(access(support::CEILING_MODEL), serde_json::json!("metered"), "above the ceiling, a model is listed as metered");
    assert_eq!(access(support::PASS_MODEL), serde_json::json!("time_pass"));

    let _ = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    // With no credit, a pass-route turn for the above-ceiling model is refused as metered.
    let events = run_pass(&state, support::CEILING_MODEL, "sc34-broke").await;
    let failed = events.failed();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, testing::FailureCode::CreditsRequired, "a metered model needs credit, not a pass");
    assert!(failed[0].1.is_some(), "the refusal names the amount the wallet did not cover");
    // With credit it answers, and the allowance did not move.
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let events = run_pass(&state, support::CEILING_MODEL, "sc34-paid").await;
    assert!(events.finished(), "{:?}", events.all());
    assert!(reported_cost(&events).is_some_and(|cost| cost > 0), "the answer was charged to the credit");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(allowance(&state).used, testing::MicroUsd(0), "an above-ceiling model never draws the allowance");
    assert_clean(&fixture.sim);
}
