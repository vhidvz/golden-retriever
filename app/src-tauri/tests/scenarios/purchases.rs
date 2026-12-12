//! SC-01 to SC-17: the purchase flow, the checkout, its webhooks and the reversals.

use crate::support::{self, Fixture, add_months, assert_clean, attempt_id, buy_pass, persisted_attempts, rewrite_attempt_state, session_id};
use gateway_sim::Fault;
use golden_retriever_lib::testing::{self, Clock};
use serde_json::json;
use std::sync::Arc;

/// The plan key the owner's table sells for one month.
const PLAN_1M: &str = "cloud_pass_1m";

fn pass_1m() -> testing::Purchase {
    testing::Purchase::TimePass { plan: PLAN_1M.to_owned() }
}

fn top_up(cents: i64) -> testing::Purchase {
    testing::Purchase::TopUp { amount_cents: cents }
}

/// The state of an attempt as the interface receives it.
fn state_of(view: &serde_json::Value) -> String {
    view["state"].as_str().expect("the state tag").to_owned()
}

/// The app's activity list, as JSON.
async fn activity(state: &testing::AppState) -> Vec<serde_json::Value> {
    let gateway = state.connections().model_gateway.clone().expect("the model gateway is configured");
    let page = gateway.activity(None, 100).await.expect("read the activity");
    serde_json::to_value(&page.data).expect("the rows are JSON").as_array().cloned().unwrap_or_default()
}

/// A pass purchase's fulfilment instant, from the server's own activity row.
async fn pass_purchase_start(state: &testing::AppState) -> i64 {
    let rows = activity(state).await;
    let row = rows.iter().find(|row| row["kind"] == "pass_purchase").expect("the pass purchase is in the activity");
    row["at"].as_i64().expect("the fulfilment instant")
}

// SC-01: the first creation answer is lost; the retry reuses the same key and meets the
// processor's idempotency record, so one checkout exists.
#[tokio::test]
async fn sc_01_a_checkout_is_created_once() {
    let fixture = Fixture::start("sc01", support::sim_config()).await;
    let state = fixture.state();
    fixture
        .sim
        .control()
        .set_fault(Fault::LoseNextResponse { path: "pay/v1/checkout/sessions".into() })
        .await
        .expect("lose the next creation answer");

    let before = fixture.sim.requests_served();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    // The catalogue read and two creation sends: the lost answer and its retry.
    assert_eq!(fixture.sim.requests_served() - before, 3, "the same creation is sent again, with its fixed key");
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    assert_eq!(state_of(&started), "awaiting_payment");

    // A second press reads the open attempt first and resumes this very checkout.
    let again = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    assert_eq!(attempt_id(&again), attempt, "one attempt");
    assert_eq!(session_id(&again), session, "one checkout session");

    // The processor's own books: one session, created once under the attempt's fixed key.
    let attempts = persisted_attempts(&fixture.paths);
    let key = attempts[0]["idempotency_key"].as_str().expect("the attempt's fixed key");
    let report = fixture.sim.control().account_report(gateway_sim::SIM_ACCOUNT_ID).await.expect("read the account report");
    assert_eq!(report["data"]["sessions"], 1, "the processor holds one session");
    assert_eq!(report["data"]["session_ids"], json!([session]), "the one the app reads");
    assert_eq!(report["data"]["client_keys"], json!([key]), "every creation try carried the attempt's fixed key");
    assert_eq!(report["data"]["purchases"], 1, "one purchase");
    assert_clean(&fixture.sim);
}

// SC-02: paying by card fulfils once, the attempt reads Confirmed, and the pass is shown.
#[tokio::test]
async fn sc_02_paid_by_card_grants_access() {
    let fixture = Fixture::start("sc02", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().pay(&session).await.expect("the card payment");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the paid attempt reads");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed", "the signed event confirmed the checkout");

    state.account.refresh_entitlements(&state).await;
    let entitlements = state.account.entitlements();
    let end = support::expires_at(&state);
    let start = pass_purchase_start(&state).await;
    assert_eq!(end, add_months(start, 1), "the pass runs one calendar month from its fulfilment");
    assert!(end > entitlements.server_time, "the pass is active");
    let purchases = activity(&state).await.into_iter().filter(|row| row["kind"] == "pass_purchase").count();
    assert_eq!(purchases, 1, "one fulfilment");
    assert_clean(&fixture.sim);
}

// SC-03: a declined card changes nothing; the later payment on the same page fulfils once.
#[tokio::test]
async fn sc_03_a_declined_card_then_a_paid_one_fulfils_once() {
    let fixture = Fixture::start("sc03", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().decline(&session).await.expect("the first card is declined");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the declined reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "awaiting_payment", "the page stays open");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: None }, "the decline grants nothing");
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(0) });

    fixture.sim.control().pay(&session).await.expect("the second card is paid");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the paid reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed");
    state.account.refresh_entitlements(&state).await;
    assert!(support::expires_at(&state) > state.account.entitlements().server_time);
    assert_clean(&fixture.sim);
}

// SC-04: an abandoned checkout expires; the attempt closes and Buy works again.
#[tokio::test]
async fn sc_04_an_expired_checkout_closes_the_attempt() {
    let fixture = Fixture::start("sc04", support::sim_config()).await;
    let state = fixture.state();
    let first = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&first);
    let session = session_id(&first);

    fixture.sim.control().expire(&session).await.expect("the checkout lapses");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the lapsed reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "expired");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: None }, "an abandoned page grants nothing");

    let second = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    assert_ne!(attempt_id(&second), attempt, "a closed attempt lets Buy start another");
    assert_ne!(session_id(&second), session, "a new checkout");
    assert_eq!(state_of(&second), "awaiting_payment");
    assert_clean(&fixture.sim);
}

// SC-05: a delayed payment completes unpaid (the app shows it settling), survives a restart,
// and fulfils once when it succeeds.
#[tokio::test]
async fn sc_05_a_delayed_payment_survives_a_restart_and_fulfils_once() {
    let fixture = Fixture::start("sc05", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().pay_async(&session).await.expect("the delayed payment completes");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the settling reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "awaiting_payment", "the app shows the payment settling");
    drop(state);

    // The app restarts from the same folders while the payment settles.
    let state = fixture.state();
    fixture.sim.control().async_succeed(&session).await.expect("the delayed payment succeeds");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the settled reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed");
    state.account.refresh_entitlements(&state).await;
    assert!(support::expires_at(&state) > state.account.entitlements().server_time, "the pass is active");
    let purchases = activity(&state).await.into_iter().filter(|row| row["kind"] == "pass_purchase").count();
    assert_eq!(purchases, 1, "one fulfilment on success");
    assert_clean(&fixture.sim);
}

// SC-06: a delayed payment fails; the attempt reads Failed, no access is granted, and Buy is
// available again.
#[tokio::test]
async fn sc_06_a_failed_delayed_payment_grants_nothing() {
    let fixture = Fixture::start("sc06", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().pay_async(&session).await.expect("the delayed payment completes");
    fixture.sim.control().async_fail(&session).await.expect("the delayed payment fails");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the failed reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "failed", "the expanded payment says it did not go through");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: None });

    let second = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    assert_ne!(attempt_id(&second), attempt, "a failed attempt lets Buy start another");
    assert_clean(&fixture.sim);
}

// SC-07: every event is delivered three times, out of order, and the first delivery is
// answered 500; the fulfilment still happens exactly once.
#[tokio::test]
async fn sc_07_duplicate_and_reordered_webhooks_fulfil_once() {
    let fixture = Fixture::start("sc07", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, top_up(1_000)).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().set_fault(Fault::DuplicateWebhooks(3)).await.expect("three deliveries per event");
    fixture.sim.control().set_fault(Fault::ReorderWebhooks).await.expect("deliver out of order");
    fixture.sim.control().fail_next_webhook_delivery().await.expect("the first delivery is answered 500");

    let before = fixture.sim.requests_served();
    fixture.sim.control().pay_async(&session).await.expect("the delayed payment completes");
    fixture.sim.control().async_succeed(&session).await.expect("the delayed payment succeeds");
    // Two control calls and six webhook deliveries (two events, three copies each).
    assert_eq!(fixture.sim.requests_served() - before, 8, "every event was delivered three times");

    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the paid reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(10_000_000) },
        "three deliveries of the paid event credit once"
    );
    let top_ups: Vec<serde_json::Value> = activity(&state).await.into_iter().filter(|row| row["kind"] == "top_up").collect();
    assert_eq!(top_ups.len(), 1, "one ledger entry");
    assert_eq!(top_ups[0]["amount_micro_usd"], 10_000_000);
    assert_clean(&fixture.sim);
}

// SC-08: a dropped webhook is repaired by the app's next reading; with the app closed, the
// server's reconciliation repairs it.
#[tokio::test]
async fn sc_08_a_dropped_webhook_is_repaired_by_the_reading_or_reconciliation() {
    let fixture = Fixture::start("sc08", support::sim_config()).await;
    let state = fixture.state();
    fixture.sim.control().set_fault(Fault::DropWebhooks).await.expect("drop every webhook");

    // The app's own poll fulfils the paid session on the read.
    let first = support::start_purchase(&state, &fixture.opener, top_up(500)).await;
    let first_attempt = attempt_id(&first);
    let first_session = session_id(&first);
    fixture.sim.control().pay(&first_session).await.expect("the payment is made with no delivery");
    let view = testing::advance_purchase(&state, &fixture.opener, &first_attempt, false).await.expect("the app's poll");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) });

    // With the app not polling, the server's reconciliation fulfils the next one.
    let second = support::start_purchase(&state, &fixture.opener, top_up(500)).await;
    let second_session = session_id(&second);
    fixture.sim.control().pay(&second_session).await.expect("a second payment with no delivery");
    fixture.sim.control().reconcile().await.expect("the server's reconciliation");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(10_000_000) });
    assert_clean(&fixture.sim);
}

// SC-09: a late payment arrives after the checkout expired; paid wins, once, and the pass is
// granted.
#[tokio::test]
async fn sc_09_paid_after_expired_wins() {
    let fixture = Fixture::start("sc09", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    fixture.sim.control().expire(&session).await.expect("the checkout lapses");
    fixture.sim.control().pay(&session).await.expect("the payment arrives late");
    let view = testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the later reading");
    assert_eq!(state_of(&serde_json::to_value(&view).unwrap()), "confirmed", "a paid reading after an expiry is still paid");
    state.account.refresh_entitlements(&state).await;
    assert!(support::expires_at(&state) > state.account.entitlements().server_time, "the late payment grants its pass");
    assert_clean(&fixture.sim);
}

// SC-10: a process killed in Creating replays with the same key and meets the same checkout;
// one killed in AwaitingPayment resumes it. There is never a second session.
#[tokio::test]
async fn sc_10_a_killed_purchase_never_creates_a_second_session() {
    let fixture = Fixture::start("sc10", support::sim_config()).await;
    let state = fixture.state();
    let first = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let first_attempt = attempt_id(&first);
    let first_session = session_id(&first);
    drop(state);

    // Killed in Creating: the attempt was persisted, but the answer that moved it on was not.
    rewrite_attempt_state(&fixture.paths, &first_attempt, json!({"state": "creating"}));
    let state = fixture.state();
    let resumed = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    assert_eq!(attempt_id(&resumed), first_attempt, "the Creating attempt is resumed");
    assert_eq!(session_id(&resumed), first_session, "its replay meets the checkout its key already created");
    drop(state);

    // Killed in AwaitingPayment: the open attempt is read and reopened.
    let state = fixture.state();
    let resumed = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    assert_eq!(attempt_id(&resumed), first_attempt, "the open attempt is resumed");
    assert_eq!(session_id(&resumed), first_session, "still one checkout");
    assert_eq!(fixture.opener.opened().len(), 3, "the page opened on every press and on both resumes");
    assert_eq!(persisted_attempts(&fixture.paths).len(), 1, "one attempt");
    assert_clean(&fixture.sim);
}

// SC-11: a second pass bought while one is active extends the chain by its calendar months.
#[tokio::test]
async fn sc_11_a_second_pass_extends_the_first() {
    let fixture = Fixture::start("sc11", support::sim_config()).await;
    let state = fixture.state();
    let first_end = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;

    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    fixture.sim.control().pay(&session).await.expect("the second pass is paid");
    testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the second purchase confirms");
    state.account.refresh_entitlements(&state).await;
    let second_end = support::expires_at(&state);
    assert_eq!(second_end, add_months(first_end, 1), "the new end is the old end plus one calendar month");
    assert_clean(&fixture.sim);
}

// SC-12: remaining time is counted on the server's clock, whatever the local clock says; the
// gateway refuses only after the server-side end, and the panel then reads it as ended.
#[tokio::test]
async fn sc_12_a_wrong_local_clock_never_moves_the_pass() {
    let fixture = Fixture::start("sc12", support::sim_config()).await;
    let state = fixture.state();
    let end = buy_pass(&state, &fixture.sim, &fixture.opener, PLAN_1M).await;
    let server_time = state.account.entitlements().server_time;

    // A wall clock three hours ahead, and one three hours behind: the remaining seconds are
    // the server's either way.
    for offset in [3 * 3_600, -3 * 3_600] {
        let clock = Arc::new(testing::FakeClock::new(server_time + offset, 0.0));
        let shifted = support::app_state(fixture.paths.clone(), Some(fixture.session.clone()), support::DEAD_LOCAL, clock);
        shifted.account.refresh_entitlements(&shifted).await;
        let entitlements = shifted.account.entitlements();
        assert_eq!(entitlements.pass_seconds_left(0.0), Some(end - entitlements.server_time), "the wall clock is not used ({offset})");
        // While the pass is active server-side, a pass answer is served, whatever the wall clock reads.
        let events = support::Events::default();
        let request = format!("sc12-{offset}");
        support::drive(
            &shifted,
            support::turn(&request, testing::Route::TimePass, support::PASS_MODEL, "hi", false),
            &events,
            Arc::new(tokio::sync::Notify::new()),
        )
        .await;
        assert!(events.finished(), "a pass answer is served while the pass is active: {:?}", events.all());
    }

    // The server's pass ends: the panel reads it as ended on the server clock.
    let clock = Arc::new(testing::FakeClock::new(server_time + 3 * 3_600, 0.0));
    let ahead = support::app_state(fixture.paths.clone(), Some(fixture.session.clone()), support::DEAD_LOCAL, clock.clone());
    ahead.account.refresh_entitlements(&ahead).await;
    let left = ahead.account.entitlements().pass_seconds_left(0.0).expect("still active");
    clock.advance(left as f64 + 1.0);
    assert_eq!(ahead.account.entitlements().pass_seconds_left(clock.mono()), None, "the snapshot has run out on the server clock");
    let before = fixture.sim.requests_served();
    let events = support::Events::default();
    support::drive(
        &ahead,
        support::turn("sc12-late", testing::Route::TimePass, support::PASS_MODEL, "hi", false),
        &events,
        Arc::new(tokio::sync::Notify::new()),
    )
    .await;
    assert_eq!(events.failed(), [(testing::FailureCode::TimePassRequired, None)], "the ended pass blocks the pass route");
    assert_eq!(fixture.sim.requests_served(), before, "nothing was sent");

    // The server-side end also refuses the gateway itself: a state that never fetched the
    // pass sends the request, and the gateway answers time_pass_inactive.
    let future = fixture.sim.control();
    future.set_fault(Fault::ClockOffset((end - server_time) + 5)).await.expect("move the server past the pass's end");
    let fresh = fixture.state();
    let before = fixture.sim.requests_served();
    let events = support::Events::default();
    support::drive(
        &fresh,
        support::turn("sc12-gateway", testing::Route::TimePass, support::PASS_MODEL, "hi", false),
        &events,
        Arc::new(tokio::sync::Notify::new()),
    )
    .await;
    assert_eq!(events.failed(), [(testing::FailureCode::TimePassRequired, None)], "the gateway refuses after its own end");
    assert!(fixture.sim.requests_served() > before, "the request reached the gateway");
    fresh.account.refresh_entitlements(&fresh).await;
    assert_eq!(
        fresh.account.entitlements().time_pass,
        testing::TimePassState::Inactive { expired_at: Some(end) },
        "the panel shows the pass as ended"
    );
    assert_clean(&fixture.sim);
}

// SC-13: refunds, partial then full, are debited exactly once each; a top-up may go negative.
#[tokio::test]
async fn sc_13_refunds_are_partial_then_full_and_once_each() {
    let fixture = Fixture::start("sc13", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, top_up(1_000)).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    fixture.sim.control().pay(&session).await.expect("the top-up is paid");
    testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the top-up confirms");
    state.account.refresh_entitlements(&state).await;

    fixture.sim.control().set_fault(Fault::DuplicateWebhooks(2)).await.expect("each event is delivered twice");
    fixture.sim.control().refund(&session, 500).await.expect("refund half");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) },
        "half is debited once"
    );
    fixture.sim.control().refund(&session, 500).await.expect("refund the rest");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(0) }, "the rest is debited once");
    let refunds = activity(&state).await.into_iter().filter(|row| row["kind"] == "refund").count();
    assert_eq!(refunds, 2, "one entry per partial refund, duplicates included");
    assert_clean(&fixture.sim);
}

// SC-13 (the negative balance): a full refund after some usage can leave the wallet in debt.
#[tokio::test]
async fn sc_13_a_refund_can_leave_the_balance_negative() {
    let fixture = Fixture::start("sc13-neg", support::sim_config()).await;
    let state = fixture.state();
    let (_, session) = support::top_up(&state, &fixture.sim, &fixture.opener, 1_000).await;

    let events = support::Events::default();
    support::drive(
        &state,
        support::turn("sc13-spend", testing::Route::Metered, support::METERED_MODEL, "hi", false),
        &events,
        Arc::new(tokio::sync::Notify::new()),
    )
    .await;
    assert!(events.finished());
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    let charged = support::price_micro(support::actual_cost_micro(&model, "hi"), support::MARGIN_BP);
    assert!(charged > 0);
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(10_000_000 - charged) },
        "the answer was charged"
    );

    fixture.sim.control().refund(&session, 1_000).await.expect("refund the whole top-up");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(-charged) },
        "the debt keeps its sign"
    );
    assert_clean(&fixture.sim);
}

// SC-13 (the pass): a partial refund shortens the period by its share; a full one ends it.
#[tokio::test]
async fn sc_13_a_refund_shortens_or_ends_a_pass() {
    let fixture = Fixture::start("sc13-pass", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, pass_1m()).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    fixture.sim.control().pay(&session).await.expect("the pass is paid");
    testing::advance_purchase(&state, &fixture.opener, &attempt, false).await.expect("the pass confirms");
    state.account.refresh_entitlements(&state).await;
    let end = support::expires_at(&state);
    let start = pass_purchase_start(&state).await;

    fixture.sim.control().refund(&session, 250).await.expect("refund half the pass");
    state.account.refresh_entitlements(&state).await;
    let shortened = support::expires_at(&state);
    let purchased = end - start;
    assert_eq!(shortened, end - purchased / 2, "half the purchased seconds are removed");
    assert!(shortened > state.account.entitlements().server_time, "the pass still runs");

    fixture.sim.control().refund(&session, 250).await.expect("refund the rest");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().time_pass, testing::TimePassState::Inactive { expired_at: Some(start) }, "a full refund ends the pass");
    assert_clean(&fixture.sim);
}

// SC-14: opening a dispute changes nothing; a loss reverses; a win reinstates.
#[tokio::test]
async fn sc_14_a_dispute_is_lost_then_won() {
    let fixture = Fixture::start("sc14", support::sim_config()).await;
    let state = fixture.state();
    let (_, session) = support::top_up(&state, &fixture.sim, &fixture.opener, 1_000).await;

    fixture.sim.control().dispute(&session).await.expect("the processor reports a dispute");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(10_000_000) },
        "opening changes nothing"
    );

    fixture.sim.control().dispute_lost(&session).await.expect("the dispute is lost");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(0) },
        "the withdrawal reverses the charge"
    );

    fixture.sim.control().dispute_won(&session).await.expect("the dispute is won");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(10_000_000) },
        "the reinstatement restores it"
    );
    assert_clean(&fixture.sim);
}

// SC-15: a session reading that names another account's `client_reference_id` is refused and
// the attempt is left unchanged.
#[tokio::test]
async fn sc_15_a_foreign_client_reference_is_refused() {
    let fixture = Fixture::start("sc15", support::sim_config()).await;
    let state = fixture.state();
    let started = support::start_purchase(&state, &fixture.opener, top_up(500)).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);

    // The sim answers this one reading as though the checkout belonged to another account.
    fixture.sim.control().claim_next_session_owner("another-person").await.expect("make the reading foreign");
    let error = match testing::advance_purchase(&state, &fixture.opener, &attempt, false).await {
        Ok(_) => panic!("the foreign checkout must be refused"),
        Err(error) => error,
    };
    assert_eq!(error.code, "protocol", "the client refuses another account's checkout");

    let attempts = persisted_attempts(&fixture.paths);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["state"]["state"], "awaiting_payment", "the attempt is unchanged");
    assert_eq!(attempts[0]["state"]["session_id"], session.as_str(), "its checkout is kept");
    // Still open: the next poll reads it again and resumes, rather than starting a new one.
    let resumed = support::start_purchase(&state, &fixture.opener, top_up(500)).await;
    assert_eq!(attempt_id(&resumed), attempt);
    assert_clean(&fixture.sim);
}

// SC-15 (extra): a checkout creation that names another account is refused too; nothing is
// created, and the attempt closes as refused.
#[tokio::test]
async fn sc_15_a_foreign_creation_account_is_refused() {
    let fixture = Fixture::start("sc15-create", support::sim_config()).await;
    // The app's session names an account the sim's token does not: the checkout would credit
    // another person, so the gateway refuses it and nothing is created.
    let foreign = testing::AccountSession { account_id: "another-person".to_owned(), token: fixture.session.token.clone() };
    let state = support::app_state(fixture.paths.clone(), Some(foreign), support::DEAD_LOCAL, fixture.clock.clone());

    let error = match testing::start_purchase(&state, &fixture.opener, top_up(500)).await {
        Ok(_) => panic!("the foreign checkout must be refused"),
        Err(error) => error,
    };
    assert_eq!(error.code, "unauthorized", "the gateway refused the account");
    let attempts = persisted_attempts(&fixture.paths);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["state"]["state"], "refused", "the attempt was closed, not retried");
    assert_eq!(attempts[0]["state"]["reason"], "unauthorized");
    assert_clean(&fixture.sim);
}

// SC-16: a price that is not the owner's, an inactive one, and a missing one all read as not
// offered, and no checkout is sent.
#[tokio::test]
async fn sc_16_a_price_that_is_not_the_owners_is_not_offered() {
    let mut config = support::sim_config();
    config.plans = vec![support::plan(PLAN_1M, 1, 600), {
        let mut inactive = support::plan("cloud_pass_3m", 3, 1_000);
        inactive.active = false;
        inactive
    }];
    let fixture = Fixture::start("sc16", config).await;
    let state = fixture.state();

    for plan in [PLAN_1M, "cloud_pass_3m", "cloud_pass_9m"] {
        let before = fixture.sim.requests_served();
        let error = match testing::start_purchase(&state, &fixture.opener, testing::Purchase::TimePass { plan: plan.to_owned() }).await {
            Ok(_) => panic!("{plan} must not be offered"),
            Err(error) => error,
        };
        assert_eq!(error.code, "not_offered", "{plan}");
        assert_eq!(fixture.sim.requests_served() - before, 1, "{plan}: only the catalogue was read, no checkout was sent");
    }
    assert!(persisted_attempts(&fixture.paths).is_empty(), "no attempt was recorded");
    assert_clean(&fixture.sim);
}

// SC-17: two Buy presses for one purchase resume one attempt and one session.
#[tokio::test]
async fn sc_17_buy_twice_resumes_the_open_attempt() {
    let fixture = Fixture::start("sc17", support::sim_config()).await;
    let state = fixture.state();
    let before = fixture.sim.requests_served();
    let (first, second) =
        tokio::join!(support::start_purchase(&state, &fixture.opener, pass_1m()), support::start_purchase(&state, &fixture.opener, pass_1m()));
    assert_eq!(attempt_id(&first), attempt_id(&second), "one attempt for the same purchase");
    assert_eq!(session_id(&first), session_id(&second), "one checkout");
    assert_eq!(fixture.sim.requests_served() - before, 3, "one creation, one reading of the open attempt, one catalogue read");
    assert_eq!(persisted_attempts(&fixture.paths).len(), 1, "no second attempt was recorded");
    assert_clean(&fixture.sim);
}
