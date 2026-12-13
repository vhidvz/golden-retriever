//! SC-20 to SC-29: credit, metered answers and the cost reconciliation.

use crate::support::{self, Fixture, MARGIN_BP, assert_clean, records};
use gateway_sim::Fault;
use golden_retriever_lib::testing;
use std::sync::Arc;
use std::time::Duration;

/// The metered catalogue model's cost of one plain "hi" answer, charged to the wallet.
fn charged_for_hi() -> i64 {
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::METERED_MODEL).expect("the metered model");
    support::price_micro(support::actual_cost_micro(&model, "hi"), MARGIN_BP)
}

fn cancel() -> Arc<tokio::sync::Notify> {
    Arc::new(tokio::sync::Notify::new())
}

/// Moves the test clock to `at` (Unix seconds) and runs one reconciliation tick there.
async fn check_at(fixture: &Fixture, state: &testing::AppState, at: i64) -> usize {
    fixture.clock.advance((at - state.now_unix()) as f64);
    testing::reconcile_due(state, state.now_unix()).await
}

/// Runs one turn and returns the events.
async fn run(state: &testing::AppState, route: testing::Route, model: &str, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, route, model, "hi", false), &events, cancel()).await;
    events
}

// SC-20: a top-up credits the balance by the amount in micro-dollars and appears in activity.
#[tokio::test]
async fn sc_20_a_top_up_shows_the_balance_and_the_activity() {
    let fixture = Fixture::start("sc20", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) },
        "amount x 10,000 micro-dollars"
    );

    let gateway = state.connections().model_gateway.clone().expect("the gateway");
    let page = gateway.activity(None, 20).await.expect("read the activity");
    let rows = serde_json::to_value(&page.data).unwrap();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1, "one row: the top-up");
    assert_eq!(rows[0]["kind"], "top_up");
    assert_eq!(rows[0]["amount_micro_usd"], 5_000_000);
    assert_clean(&fixture.sim);
}

// SC-21: the served model and the generation id from the first chunk are recorded beside the
// requested model, with the streamed cost and the new balance.
#[tokio::test]
async fn sc_21_a_fallback_answer_keeps_both_models_and_the_streamed_cost() {
    let fixture = Fixture::start("sc21", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::ServeModel("fallback-model".into())).await.expect("serve another model");
    fixture.sim.control().set_fault(Fault::OmitGenerationHeader).await.expect("omit the generation header");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc21").await;
    assert!(events.finished(), "{:?}", events.all());
    let records = records(&state);
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.requested_model, support::METERED_MODEL);
    assert_eq!(record.served_model.as_deref(), Some("fallback-model"), "the model that answered");
    assert!(record.generation_id.as_deref().is_some_and(|id| id.starts_with("gen-")), "the id came from the first chunk: {:?}", record.generation_id);
    assert!(record.prompt_tokens.is_some() && record.completion_tokens == Some(4));
    assert_eq!(record.reported_cost_micro, Some(charged_for_hi()));
    assert_eq!(record.settlement, testing::Settlement::Reported);

    state.account.refresh_entitlements(&state).await;
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged_for_hi()) },
        "balance = before - charged"
    );
    assert_clean(&fixture.sim);
}

// SC-22: a reservation that does not fit is refused before the stream, with the amount needed.
#[tokio::test]
async fn sc_22_a_reservation_that_does_not_fit_is_refused_with_the_amount_needed() {
    let fixture = Fixture::start("sc22", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let model = support::sim_config().catalog.into_iter().find(|model| model.public_id == support::EXPENSIVE_MODEL).expect("the expensive model");
    let required = support::price_micro(support::estimate_micro(&model, "hi"), MARGIN_BP);
    assert!(required > 5_000_000, "the test model must not fit the balance: {required}");

    let events = run(&state, testing::Route::Metered, support::EXPENSIVE_MODEL, "sc22").await;
    assert!(events.deltas().is_empty(), "nothing streamed");
    assert_eq!(events.failed(), [(testing::FailureCode::CreditsRequired, Some(required))], "the refusal carries the reservation");
    let records = records(&state);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].request_state, testing::RequestState::Failed);
    assert_eq!(records[0].settlement, testing::Settlement::NotApplicable, "a refused request is never charged");
    assert_eq!(records[0].generation_id, None);
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000) }, "nothing moved");
    assert_clean(&fixture.sim);
}

// SC-23: the balance falls below the next answer's reservation; the second answer is refused
// with 402 and the panel shows the remaining balance (and therefore offers Top up).
#[tokio::test]
async fn sc_23_the_second_answer_after_the_balance_falls_is_refused() {
    // One cent is the whole balance; the model's rate is chosen so that one reservation is
    // about seven thousand micro-dollars, and the answer's charge nearly empties it.
    let prompt_tokens = (support::plain_body_len(support::METERED_MODEL, "hi") as u64).div_ceil(3);
    let rate = 6_900 * 1_000_000 / i64::try_from(prompt_tokens).expect("a small prompt");
    let model = support::model(support::METERED_MODEL, gateway_sim::Route::Metered, rate, 0);
    let mut config = support::sim_config();
    config.catalog = vec![model.clone(), support::model(support::PASS_MODEL, gateway_sim::Route::TimePass, 0, 1_000_000)];
    config.settings.top_up_min_cents = 1;
    let fixture = Fixture::start("sc23", config).await;
    support::write_gateways_with_top_up_min(&fixture.paths, &fixture.sim, 1);
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 1).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(10_000) });

    let reservation = support::price_micro(support::estimate_micro(&model, "hi"), MARGIN_BP);
    let charge = support::price_micro(support::actual_cost_micro(&model, "hi"), MARGIN_BP);
    assert!(reservation <= 10_000 && charge < 10_000, "the first answer fits: reservation {reservation}, charge {charge}");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc23-first").await;
    assert!(events.finished(), "{:?}", events.all());
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(10_000 - charge) });

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc23-second").await;
    assert_eq!(events.failed(), [(testing::FailureCode::CreditsRequired, Some(reservation))], "the second answer does not fit");
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(10_000 - charge) },
        "the refusal moved nothing; the panel shows the server's balance"
    );
    assert_clean(&fixture.sim);
}

// SC-24: with a concurrency limit of one, a second answer while the first streams is refused;
// nothing is charged twice and the balance never goes below zero.
#[tokio::test]
async fn sc_24_a_second_concurrent_answer_is_refused() {
    let mut config = support::sim_config();
    config.settings.max_concurrent_per_account = 1;
    let fixture = Fixture::start("sc24", config).await;
    let state = Arc::new(fixture.state());
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::Silence(Duration::from_millis(100))).await.expect("hold the first answer");

    let first = support::Events::default();
    let before = fixture.sim.requests_served();
    let task = support::spawn_turn(
        Arc::clone(&state),
        support::turn("sc24-first", testing::Route::Metered, support::METERED_MODEL, "hi", false),
        first.clone(),
        cancel(),
    );
    support::wait_until(|| fixture.sim.requests_served() > before).await;
    let second = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc24-second").await;
    assert_eq!(second.failed(), [(testing::FailureCode::RateLimited, None)], "the second concurrent answer is refused");
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the first answer finishes").expect("the task ends");
    assert!(first.finished(), "{:?}", first.all());

    let records = records(&state);
    assert_eq!(records.len(), 2);
    let completed = records.iter().find(|record| record.request_state == testing::RequestState::Completed).expect("one answer");
    let refused = records.iter().find(|record| record.request_state == testing::RequestState::Failed).expect("one refusal");
    assert_eq!(refused.settlement, testing::Settlement::NotApplicable);
    assert_eq!(completed.reported_cost_micro, Some(charged_for_hi()));
    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged_for_hi()) },
        "charged once"
    );
    assert_clean(&fixture.sim);
}

// SC-25: a stop keeps the partial text, closes the record `stopped` and `pending`, and the
// reconciler settles it from the generation record.
#[tokio::test]
async fn sc_25_a_stopped_answer_is_reconciled_from_the_generation_record() {
    let fixture = Fixture::start("sc25", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;

    let events = support::Events::default();
    let cancel = cancel();
    let notify = Arc::clone(&cancel);
    let send = |event: testing::ModelEvent| {
        let is_delta = matches!(event, testing::ModelEvent::Delta { .. });
        events.send(event);
        if is_delta && events.deltas().len() == 3 {
            notify.notify_one();
        }
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::run_turn(&state, support::turn("sc25", testing::Route::Metered, support::METERED_MODEL, "hi", false), &send, cancel),
    )
    .await
    .expect("the turn finishes");
    let deltas = events.deltas();
    assert!(deltas.len() >= 3, "the partial text is kept: {deltas:?}");
    assert_eq!(events.all().last(), Some(&testing::ModelEvent::Failed { code: testing::FailureCode::Cancelled, required_micro_usd: None }));

    let record = records(&state).remove(0);
    assert_eq!(record.request_state, testing::RequestState::Stopped);
    assert_eq!(record.settlement, testing::Settlement::Pending, "the stopped answer's cost is checked later");
    assert!(record.generation_id.is_some());
    assert_eq!(record.reported_cost_micro, None);

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 1, "the generation record settles it");
    let record = records(&state).remove(0);
    assert_eq!(record.request_state, testing::RequestState::Stopped);
    assert_eq!(record.settlement, testing::Settlement::Reconciled);
    assert_eq!(record.server_cost_micro, Some(charged_for_hi()));
    fixture.sim.control().reconcile().await.expect("settle the sim's own side");
    state.account.refresh_entitlements(&state).await;
    assert_eq!(state.account.entitlements().credits, testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged_for_hi()) });
    assert_clean(&fixture.sim);
}

// SC-26 (the cut): a stream cut before its final frame keeps the partial text and is
// reconciled.
#[tokio::test]
async fn sc_26_a_cut_stream_is_interrupted_and_reconciled() {
    let fixture = Fixture::start("sc26-cut", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::CutStreamAfter(2)).await.expect("cut the stream");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc26-cut").await;
    assert_eq!(events.deltas().len(), 2, "the partial answer stays");
    assert_eq!(events.failed(), [(testing::FailureCode::Interrupted, None)]);
    let record = records(&state).remove(0);
    assert_eq!(record.request_state, testing::RequestState::Interrupted);
    assert_eq!(record.settlement, testing::Settlement::Pending);
    assert!(record.generation_id.is_some());

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 1);
    let record = records(&state).remove(0);
    assert_eq!(record.settlement, testing::Settlement::Reconciled);
    assert_eq!(record.server_cost_micro, Some(charged_for_hi()));
    fixture.sim.control().reconcile().await.expect("settle the sim's own side");
    assert_clean(&fixture.sim);
}

// SC-26 (the error frame): a mid-stream error is a failed record that keeps its partial text,
// and it is reconciled the same way.
#[tokio::test]
async fn sc_26_a_mid_stream_error_frame_is_failed_and_reconciled() {
    let fixture = Fixture::start("sc26-error", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::ErrorFrameAfter(2)).await.expect("fail mid-stream");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc26-error").await;
    assert_eq!(events.deltas().len(), 2, "the text before the error stays");
    assert_eq!(events.failed(), [(testing::FailureCode::Unavailable, None)]);
    let record = records(&state).remove(0);
    assert_eq!(record.request_state, testing::RequestState::Failed);
    assert_eq!(record.settlement, testing::Settlement::Pending);
    assert!(record.generation_id.is_some());

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 1);
    assert_eq!(records(&state).remove(0).settlement, testing::Settlement::Reconciled);
    fixture.sim.control().reconcile().await.expect("settle the sim's own side");
    assert_clean(&fixture.sim);
}

// SC-26's idle timeout is not re-driven here: it is a client timer already pinned by the P1
// stub test `silence_longer_than_the_idle_limit_times_out`, and re-driving it against the sim
// would need 90 seconds of real time. The cut stream and the error frame cover the record and
// reconcile path the row names.

// SC-27: a process killed after Started leaves its row open; the next start reads it
// `abandoned`, with no generation id to check, so nothing is reconciled and nothing is
// duplicated.
#[tokio::test]
async fn sc_27_a_killed_answer_is_abandoned_and_never_checked() {
    let fixture = Fixture::start("sc27", support::sim_config()).await;
    let state = Arc::new(fixture.state());
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    // The answer is held so the process dies with the request in flight.
    fixture.sim.control().set_fault(Fault::Silence(Duration::from_secs(2))).await.expect("hold the answer");
    let events = support::Events::default();
    let before = fixture.sim.requests_served();
    let task = support::spawn_turn(
        Arc::clone(&state),
        support::turn("sc27-killed", testing::Route::Metered, support::METERED_MODEL, "hi", false),
        events,
        cancel(),
    );
    support::wait_until(|| fixture.sim.requests_served() > before).await;
    task.abort();
    let _ = task.await;
    drop(state);

    let state = fixture.state();
    state.startup_maintenance(state.now_unix());
    let record = records(&state).into_iter().find(|record| record.request_id == "sc27-killed").expect("the killed record");
    assert_eq!(record.request_state, testing::RequestState::Abandoned, "the next start closes it as abandoned");
    assert_eq!(record.settlement, testing::Settlement::NotApplicable, "a row killed before it identified itself has no cost to check");
    assert_eq!(record.generation_id, None);
    assert!(!record.accepted);
    assert_eq!(record.next_check_at, None);

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 0, "a row with no generation id is never checked");
    let record = records(&state).into_iter().find(|record| record.request_id == "sc27-killed").expect("the killed record");
    assert_eq!(record.settlement, testing::Settlement::NotApplicable, "nothing reconciled it");
    assert_eq!(records(&state).iter().filter(|record| record.request_id == "sc27-killed").count(), 1, "never a duplicate");
    assert_clean(&fixture.sim);
}

// SC-27 (supplementary): the narrow crash window after the round returned. The driver writes
// its identification when the round ends (D-017), so this window, not a kill during the stream,
// is the only way an open row carries a generation id; the controller records the gap. The
// scenario seeds the identified open row and asserts abandon → reconcile → no duplicate end to
// end against the sim.
#[tokio::test]
async fn sc_27_an_identified_answer_left_open_by_a_crash_reconciles() {
    let fixture = Fixture::start("sc27-window", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    // A cut answer leaves one record with the generation id the gateway named.
    fixture.sim.control().set_fault(Fault::CutStreamAfter(0)).await.expect("cut the answer");
    let _ = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc27-cut").await;
    let generation = records(&state)[0].generation_id.clone().expect("the cut answer identified its generation");

    let identified = state
        .usage
        .as_ref()
        .expect("the usage store")
        .begin(testing::NewRecord {
            request_id: "sc27-window".to_owned(),
            round: 0,
            route: testing::UsageRoute::Metered,
            requested_model: support::METERED_MODEL.to_owned(),
            started_at: state.now_unix(),
        })
        .expect("open the identified record");
    state
        .usage
        .as_ref()
        .unwrap()
        .observe(&identified, &testing::Observed { accepted: true, generation_id: Some(generation), ..testing::Observed::default() })
        .expect("the identified record names its generation");
    drop(state);

    let state = fixture.state();
    state.startup_maintenance(state.now_unix());
    let record =
        records(&state).into_iter().find(|record| record.request_state == testing::RequestState::Abandoned).expect("the open record was abandoned");
    assert_eq!(record.id, identified);
    assert_eq!(record.settlement, testing::Settlement::Pending, "its generation id makes the cost checkable");

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 2, "the cut and the identified records settle");
    let settled = records(&state);
    assert_eq!(settled.iter().filter(|record| record.settlement == testing::Settlement::Reconciled).count(), 2);
    assert_eq!(settled.iter().filter(|record| record.request_id == "sc27-window").count(), 1, "never a duplicate");
    fixture.sim.control().reconcile().await.expect("settle the sim's own side");
    assert_clean(&fixture.sim);
}

// SC-28: the streamed cost differs from the server's record; both are kept, the server's figure
// wins, one log line counts the difference, and the balance is the server's.
#[tokio::test]
async fn sc_28_a_reported_cost_that_differs_is_kept_logged_and_the_server_wins() {
    let fixture = Fixture::start("sc28", support::sim_config()).await;
    // The log is one process-wide sink; the suite's log-reading scenarios take turns and
    // point it at their own folder.
    let _log = testing::log_test_guard().await;
    testing::redirect_log(fixture.paths.log_dir());
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    let charged = charged_for_hi();
    let server_cost = charged + 300;
    fixture.sim.control().report_next_generation_cost(server_cost).await.expect("the record reports another figure");

    let events = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc28").await;
    assert!(events.finished(), "{:?}", events.all());
    let record = records(&state).remove(0);
    assert_eq!(record.reported_cost_micro, Some(charged), "the stream's figure");
    assert_eq!(record.settlement, testing::Settlement::Reported);

    fixture.clock.advance(61.0);
    assert_eq!(testing::reconcile_due(&state, state.now_unix()).await, 1);
    let record = records(&state).remove(0);
    assert_eq!(record.reported_cost_micro, Some(charged), "both figures are kept");
    assert_eq!(record.server_cost_micro, Some(server_cost), "the server's figure is kept beside it");
    assert_eq!(record.settlement, testing::Settlement::Reconciled, "the server's figure wins");

    let log = std::fs::read_to_string(fixture.paths.log_dir().join("golden-retriever.log")).expect("the log file");
    let lines: Vec<&str> = log.lines().filter(|line| line.contains(&record.id)).collect();
    assert_eq!(lines.len(), 1, "the difference is logged once: {log}");
    let expected = format!("usage record {}: reported {charged} micro-dollars, the server says {server_cost}", record.id);
    assert!(lines[0].ends_with(&expected), "the one line names the record and both figures: {}", lines[0]);

    assert_eq!(
        state.account.entitlements().credits,
        testing::CreditState::Balance { remaining: testing::MicroUsd(5_000_000 - charged) },
        "the balance shown is the server's charge"
    );
    assert_clean(&fixture.sim);
}

// SC-29: a generation record that never appears is checked at the fixed schedule and then
// settles `unavailable`, with no retry afterwards.
#[tokio::test]
async fn sc_29_a_missing_generation_record_is_checked_on_schedule_then_unavailable() {
    let fixture = Fixture::start("sc29", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::CutStreamAfter(0)).await.expect("cut the answer");
    let _ = run(&state, testing::Route::Metered, support::METERED_MODEL, "sc29").await;
    let record = records(&state).remove(0);
    assert_eq!(record.settlement, testing::Settlement::Pending);
    let ended = record.ended_at.expect("the record ended");
    fixture.sim.control().set_fault(Fault::GenerationNotFoundFor(Duration::from_secs(120))).await.expect("the record is not available");

    let now = state.now_unix();
    fixture.clock.advance((ended - now) as f64);
    assert_eq!(check_at(&fixture, &state, ended + 60).await, 0, "a 404 consumes the check");
    let record = records(&state).remove(0);
    assert_eq!(record.checks, 1);
    assert_eq!(record.next_check_at, Some(ended + 300), "the next check is five minutes after the end");
    assert_eq!(record.settlement, testing::Settlement::Pending);

    assert_eq!(check_at(&fixture, &state, ended + 300).await, 0);
    assert_eq!(records(&state).remove(0).next_check_at, Some(ended + 1_800), "then thirty minutes");
    assert_eq!(check_at(&fixture, &state, ended + 1_800).await, 0);
    assert_eq!(records(&state).remove(0).next_check_at, Some(ended + 5_400), "then hourly");

    assert_eq!(check_at(&fixture, &state, ended + 86_400).await, 1, "the 24-hour deadline settles it");
    let record = records(&state).remove(0);
    assert_eq!(record.settlement, testing::Settlement::Unavailable);
    assert_eq!(record.server_cost_micro, None, "the cost stays unknown, never zero");
    assert_eq!(record.next_check_at, None, "no retry after the day");
    assert_eq!(check_at(&fixture, &state, ended + 86_401).await, 0, "a settled record is never checked again");
    assert_clean(&fixture.sim);
}
