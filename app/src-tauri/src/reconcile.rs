//! Settles finished answers from the gateway's generation record (D-017; SC-25 to SC-29).
//!
//! The stream's reported cost is a hint that may be wrong or missing; the server's
//! `GET generation?id=` is the figure that counts. This module only records what the gateway
//! says: it never grants access and never computes a balance. Checks run on the absolute
//! schedule kept in each record, so a restart neither loses nor repeats one.

use crate::AppState;
use crate::log::{info, warning};
use buddy_account::MicroUsd;
use buddy_usage::{CHECK_DEADLINE_SECS, CheckResult, UsageRecord, UsageRoute, UsageStore};
use gateway_models::Generation;

/// The most lookups one tick performs, so an outage cannot turn into a burst of requests.
const MAX_LOOKUPS: usize = 10;

/// Settles every due usage record it can at `now` (Unix seconds), and returns how many were
/// settled (`Found` or `Unavailable`). `now` is passed in so a test never depends on the wall
/// clock.
pub async fn reconcile_due(state: &AppState, now: i64) -> usize {
    let Some(usage) = state.usage.as_ref() else { return 0 };
    let due = match usage.due_for_check(now, MAX_LOOKUPS) {
        Ok(due) => due,
        Err(e) => {
            warning!("could not read usage records due for a check: {e}");
            return 0;
        }
    };
    let connections = state.connections();
    let mut settled = 0;
    let mut refresh = false;
    for record in &due {
        let Some(generation_id) = record.generation_id.as_deref() else { continue };
        let at_deadline = record.ended_at.is_some_and(|ended_at| now >= ended_at.saturating_add(CHECK_DEADLINE_SECS));

        let Some(gateway) = connections.model_gateway.as_ref() else {
            // No gateway: nothing can be learned and no check is consumed. The deadline still
            // ends the wait (SC-29).
            if at_deadline && note_not_yet(usage, record, now) {
                settled += 1;
            }
            continue;
        };
        match gateway.generation(generation_id).await {
            Ok(Some(generation)) => {
                let server_cost_micro = server_cost(&record.id, &generation);
                let result = CheckResult::Found {
                    server_cost_micro,
                    served_model: generation.model.clone(),
                    prompt_tokens: generation.tokens_prompt,
                    completion_tokens: generation.tokens_completion,
                    reasoning_tokens: generation.native_tokens_reasoning,
                    cached_tokens: generation.native_tokens_cached,
                };
                match usage.record_check(&record.id, result, now) {
                    Ok(()) => {
                        settled += 1;
                        // The balance moved on the server; refresh it once per tick, not once
                        // per record.
                        refresh |= record.route == UsageRoute::Metered;
                        // SC-28: logged only once the settlement is stored, so a write that
                        // failed is retried without repeating the line. Both figures are kept;
                        // the record's id and the two amounts are all it may say, never text.
                        if let (Some(reported), Some(server)) = (record.reported_cost_micro, server_cost_micro)
                            && reported != server
                        {
                            info!("usage record {}: reported {reported} micro-dollars, the server says {server}", record.id);
                        }
                    }
                    Err(e) => warning!("could not record a settlement for usage record {}: {e}", record.id),
                }
            }
            // A 404 is the one answer that consumes a check: the generation is not (yet) on
            // the server, and the stored schedule decides when to look again.
            Ok(None) => {
                if note_not_yet(usage, record, now) {
                    settled += 1;
                }
            }
            // Not configured, unreachable, 401, 5xx, timeout, protocol: no check is consumed
            // and the next tick tries again.
            Err(e) => {
                info!("generation check failed for usage record {}: {:?} {}", record.id, e.kind, e.detail);
                if at_deadline && note_not_yet(usage, record, now) {
                    settled += 1;
                }
            }
        }
    }
    if refresh {
        state.account.refresh_entitlements(state).await;
    }
    settled
}

/// The server's figure in integer micro-dollars. [`MicroUsd::from_usd`] refuses NaN,
/// infinities and absurd magnitudes; a negative amount is not a cost either, so it stays
/// unknown rather than becoming a fabricated figure.
fn server_cost(record_id: &str, generation: &Generation) -> Option<i64> {
    let reported = generation.total_cost?;
    match MicroUsd::from_usd(reported) {
        Some(cost) if cost.0 >= 0 => Some(cost.0),
        Some(_) => {
            warning!("usage record {record_id}: the gateway reported a negative cost; leaving the server figure unknown");
            None
        }
        None => {
            warning!("usage record {record_id}: the gateway reported an unusable cost; leaving the server figure unknown");
            None
        }
    }
}

/// Records a `NotYet` check. The store settles the record `Unavailable` when this is the
/// check at or after the 24-hour deadline; the returned flag reports that settlement.
fn note_not_yet(usage: &UsageStore, record: &UsageRecord, now: i64) -> bool {
    match usage.record_check(&record.id, CheckResult::NotYet, now) {
        Ok(()) => record.ended_at.is_some_and(|ended_at| now >= ended_at.saturating_add(CHECK_DEADLINE_SECS)),
        Err(e) => {
            warning!("could not record a usage check for record {}: {e}", record.id);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log;
    use crate::models::Ai;
    use crate::paths::Paths;
    use buddy_account::{AccountSession, CreditState, MicroUsd, SecretToken};
    use buddy_usage::{NewRecord, Observed, RequestState, Settlement, UsageRoute};
    use http_stub::{Reply, Stub};
    use std::path::PathBuf;

    /// A loopback address nothing listens on, for the app's unused local runtime.
    const DEAD_LOCAL: &str = "http://127.0.0.1:9";
    /// The contract's 24-hour deadline (SC-29), shared with the store.
    const DAY: i64 = buddy_usage::CHECK_DEADLINE_SECS;

    /// A unique directory under the system temp dir, removed when the test ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-reconcile-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            // The settings file is explicit, so no test can ever read BUDDY_GATEWAYS_FILE.
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session() -> AccountSession {
        AccountSession { account_id: "acct-test".into(), token: SecretToken::new("test-token").unwrap() }
    }

    /// Points the app's model gateway at a loopback stub through its settings file.
    fn gateway_settings(paths: &Paths, base_url: &str) {
        let text = format!(r#"{{ "model_gateway": {{ "base_url": "{base_url}", "contract": "v1" }} }}"#);
        std::fs::write(paths.settings_file(), text).unwrap();
    }

    fn state_with(paths: Paths, session: Option<AccountSession>) -> AppState {
        AppState::with_ai(paths, session, Ai::with_local_url(DEAD_LOCAL), std::sync::Arc::new(crate::ports::SystemClock::new())).unwrap()
    }

    /// A loopback gateway that accepts every connection and closes it unanswered: a transport
    /// error, never a 404. No fixed port is assumed to be free.
    async fn refusing_gateway() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                drop(socket);
            }
        });
        base
    }

    /// Begins a remote record and observes its acceptance and generation id.
    fn begin_observed(
        state: &AppState,
        request_id: &str,
        route: UsageRoute,
        generation_id: &str,
        reported_cost_micro: Option<i64>,
        started_at: i64,
    ) -> String {
        let store = state.usage.as_ref().expect("a usage store");
        let id =
            store.begin(NewRecord { request_id: request_id.into(), round: 0, route, requested_model: "asked-model".into(), started_at }).unwrap();
        store
            .observe(
                &id,
                &Observed {
                    accepted: true,
                    generation_id: Some(generation_id.into()),
                    served_model: Some("streamed-model".into()),
                    prompt_tokens: Some(10),
                    completion_tokens: Some(20),
                    reported_cost_micro,
                },
            )
            .unwrap();
        id
    }

    /// Begins a remote record, observes it, and closes it `Completed`.
    fn seed(state: &AppState, request_id: &str, route: UsageRoute, generation_id: &str, reported_cost_micro: Option<i64>, ended_at: i64) -> String {
        let id = begin_observed(state, request_id, route, generation_id, reported_cost_micro, ended_at - 5);
        state.usage.as_ref().unwrap().close(&id, RequestState::Completed, Some("stop"), ended_at).unwrap();
        id
    }

    fn load(state: &AppState, id: &str) -> buddy_usage::UsageRecord {
        state
            .usage
            .as_ref()
            .unwrap()
            .recent(1_000, None, None)
            .unwrap()
            .into_iter()
            .find(|record| record.id == id)
            .expect("the record is in the store")
    }

    fn generation_body(id: &str) -> String {
        format!(
            r#"{{"data":{{"id":"{id}","model":"served-model","total_cost":0.0007,"tokens_prompt":12,
                 "tokens_completion":34,"native_tokens_reasoning":5,"native_tokens_cached":6,
                 "cancelled":false,"finish_reason":"stop"}}}}"#
        )
    }

    /// Parses as both a time-pass and a credits answer, so the refresh's two requests may
    /// arrive in either order.
    const REFRESH_BODY: &str = r#"{"data":{"active":false,"server_time":1700000000,"total_credits":2.0,"total_usage":0.5}}"#;

    fn request_count(stub: &Stub, prefix: &str) -> usize {
        stub.requests().iter().filter(|request| request.path.starts_with(prefix)).count()
    }

    #[tokio::test]
    async fn due_records_are_settled_from_the_generation_record() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let ended = 1_000_000_i64;
        let stub = Stub::start(vec![
            Reply::json(200, &generation_body("gen-stopped")),
            Reply::json(200, &generation_body("gen-abandoned")),
            Reply::json(200, REFRESH_BODY),
            Reply::json(200, REFRESH_BODY),
        ])
        .await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        let store = state.usage.as_ref().expect("a usage store");

        // SC-25: a stopped answer that streamed no cost. SC-27: a record a previous run left
        // open, closed `abandoned` at this start.
        let stopped = begin_observed(&state, "req-stopped", UsageRoute::Metered, "gen-stopped", None, ended - 5);
        store.close(&stopped, RequestState::Stopped, None, ended).unwrap();
        let abandoned = begin_observed(&state, "req-abandoned", UsageRoute::Metered, "gen-abandoned", None, ended - 5);
        assert_eq!(store.abandon_open(ended).unwrap(), 1, "the open record becomes abandoned");

        let settled = reconcile_due(&state, ended + 60).await;

        assert_eq!(settled, 2, "both records are settled from the generation record");
        for (id, request_state) in [(&stopped, RequestState::Stopped), (&abandoned, RequestState::Abandoned)] {
            let record = load(&state, id);
            assert_eq!(record.request_state, request_state);
            assert_eq!(record.settlement, Settlement::Reconciled);
            assert_eq!(record.next_check_at, None);
            assert_eq!(record.reported_cost_micro, None, "nothing was streamed");
            assert_eq!(record.server_cost_micro, Some(700), "0.0007 USD, converted once to micro-dollars");
            assert_eq!(record.served_model.as_deref(), Some("served-model"));
            assert_eq!(record.prompt_tokens, Some(12));
            assert_eq!(record.completion_tokens, Some(34));
            assert_eq!(record.reasoning_tokens, Some(5));
            assert_eq!(record.cached_tokens, Some(6));
        }
        assert_eq!(reconcile_due(&state, ended + 120).await, 0, "a settled record is never checked again");
        assert_eq!(request_count(&stub, "/generation"), 2, "one lookup per record, never a duplicate");
        assert_eq!(request_count(&stub, "/access/time-pass"), 1, "one refresh per tick, not per record");
        assert_eq!(request_count(&stub, "/credits"), 1);
        let entitlements = state.account.entitlements();
        assert_eq!(entitlements.server_time, 1_700_000_000, "the server's answer was fetched");
        assert_eq!(entitlements.credits, CreditState::Balance { remaining: MicroUsd(1_500_000) });
    }

    #[tokio::test]
    async fn a_404_schedules_the_next_check_and_a_day_makes_it_unavailable() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let ended = 2_000_000_i64;
        let not_found = r#"{"error":{"code":404,"message":"generation not found"}}"#;
        let stub = Stub::start(vec![Reply::json(404, not_found), Reply::json(404, not_found)]).await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        let id = seed(&state, "req-404", UsageRoute::TimePass, "gen-missing", None, ended);

        assert_eq!(reconcile_due(&state, ended + 60).await, 0, "a 404 settles nothing");
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Pending, "the cost is still unknown");
        assert_eq!(record.checks, 1, "the 404 consumed the check");
        assert_eq!(record.next_check_at, Some(ended + 300), "5 minutes after the end");
        assert_eq!(load(&state, &id).server_cost_micro, None);

        // A day later the schedule's last check runs; a 404 at the deadline gives up (SC-29).
        assert_eq!(reconcile_due(&state, ended + DAY).await, 1, "the deadline settles it");
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Unavailable);
        assert_eq!(record.next_check_at, None);
        assert_eq!(record.checks, 2);
        assert!(state.usage.as_ref().unwrap().due_for_check(ended + DAY + 1, 10).unwrap().is_empty(), "no retry after the day");
    }

    #[tokio::test]
    async fn an_unreachable_gateway_consumes_no_check() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let base = refusing_gateway().await;
        gateway_settings(&paths, &base);
        let state = state_with(paths, Some(session()));
        let ended = 3_000_000_i64;
        let id = seed(&state, "req-unreachable", UsageRoute::Metered, "gen-1", Some(500), ended);

        assert_eq!(reconcile_due(&state, ended + 60).await, 0);
        assert_eq!(reconcile_due(&state, ended + 120).await, 0, "the next tick retries");

        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Reported, "the streamed figure is untouched");
        assert_eq!(record.checks, 0, "an unreachable gateway consumes no check");
        assert_eq!(record.next_check_at, Some(ended + 60), "still due on the next tick");
        let due = state.usage.as_ref().unwrap().due_for_check(ended + 120, 10).unwrap();
        assert!(due.iter().any(|record| record.id == id), "the record stays due");
    }

    #[tokio::test]
    async fn a_difference_is_kept_logged_and_the_server_wins() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let log_dir = dir.0.join("logs");
        // The log module has one process-wide sink; this is the only test in the crate that
        // initializes it, and it is initialized before any line is inspected.
        log::init(log_dir.clone());
        let ended = 4_000_000_i64;
        let stub =
            Stub::start(vec![Reply::json(200, &generation_body("gen-difference")), Reply::json(200, REFRESH_BODY), Reply::json(200, REFRESH_BODY)])
                .await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        // The stream said 500 micro-dollars; the server's record says 700 (SC-28).
        let id = seed(&state, "req-difference", UsageRoute::Metered, "gen-difference", Some(500), ended);

        assert_eq!(reconcile_due(&state, ended + 60).await, 1);

        let record = load(&state, &id);
        assert_eq!(record.reported_cost_micro, Some(500), "the streamed figure is kept");
        assert_eq!(record.server_cost_micro, Some(700), "the server's figure is kept beside it and wins");
        assert_eq!(record.settlement, Settlement::Reconciled);
        let entitlements = state.account.entitlements();
        assert_eq!(entitlements.credits, CreditState::Balance { remaining: MicroUsd(1_500_000) }, "the balance shown is the server's");
        assert_eq!(reconcile_due(&state, ended + 120).await, 0, "a settled record is never checked again");

        let text = std::fs::read_to_string(log_dir.join("golden-retriever.log")).expect("the log file");
        let lines: Vec<&str> = text.lines().filter(|line| line.contains(&id)).collect();
        assert_eq!(lines.len(), 1, "the difference is logged once: {text}");
        let expected = format!("usage record {id}: reported 500 micro-dollars, the server says 700");
        assert!(lines[0].ends_with(&expected), "the one line names the record and both figures, and no text: {}", lines[0]);
        assert!(!lines[0].contains("asked-model"), "no model or answer text in the log line: {}", lines[0]);
    }

    #[tokio::test]
    async fn a_generation_record_at_the_deadline_still_wins() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let ended = 7_000_000_i64;
        let stub = Stub::start(vec![Reply::json(200, &generation_body("gen-late"))]).await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        let id = seed(&state, "req-late", UsageRoute::TimePass, "gen-late", None, ended);

        // The deadline would end the wait, but the server's figure arrived: it wins.
        assert_eq!(reconcile_due(&state, ended + DAY).await, 1);
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Reconciled, "the server's figure wins over the deadline");
        assert_eq!(record.server_cost_micro, Some(700));
        assert_eq!(record.next_check_at, None);
    }

    #[tokio::test]
    async fn a_negative_server_cost_stays_unknown_and_the_tokens_are_kept() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let ended = 8_000_000_i64;
        let body = r#"{"data":{"id":"gen-negative","model":"served-model","total_cost":-0.5,
                        "tokens_prompt":12,"tokens_completion":34,"native_tokens_reasoning":5,
                        "native_tokens_cached":6}}"#;
        let stub = Stub::start(vec![Reply::json(200, body)]).await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        let id = seed(&state, "req-negative", UsageRoute::TimePass, "gen-negative", None, ended);

        assert_eq!(reconcile_due(&state, ended + 60).await, 1);
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Reconciled);
        assert_eq!(record.server_cost_micro, None, "a negative amount is not a cost: no fabricated figure");
        assert_eq!(record.served_model.as_deref(), Some("served-model"), "the rest of the record is still kept");
        assert_eq!(record.prompt_tokens, Some(12));
        assert_eq!(record.completion_tokens, Some(34));
        assert_eq!(record.reasoning_tokens, Some(5));
        assert_eq!(record.cached_tokens, Some(6));
    }

    #[tokio::test]
    async fn at_most_ten_lookups_per_tick() {
        let dir = TempDir::new();
        let paths = dir.paths();
        let ended = 5_000_000_i64;
        let not_found = r#"{"error":{"code":404,"message":"generation not found"}}"#;
        let stub = Stub::start((0..15).map(|_| Reply::json(404, not_found)).collect()).await;
        gateway_settings(&paths, &stub.base);
        let state = state_with(paths, Some(session()));
        for round in 0..15 {
            seed(&state, &format!("req-{round}"), UsageRoute::TimePass, &format!("gen-{round}"), None, ended);
        }

        assert_eq!(reconcile_due(&state, ended + 60).await, 0, "every answer was a 404");

        let requests = stub.requests();
        assert_eq!(requests.len(), 10, "at most ten lookups per tick");
        assert!(requests.iter().all(|request| request.path.starts_with("/generation?id=")), "only generation lookups: {requests:?}");
        let records = state.usage.as_ref().unwrap().recent(100, None, None).unwrap();
        let checked = records.iter().filter(|record| record.checks == 1).count();
        let untouched = records.iter().filter(|record| record.checks == 0).count();
        assert_eq!((checked, untouched), (10, 5), "ten checked this tick, five wait for the next");
        assert!(records.iter().filter(|record| record.checks == 1).all(|record| record.next_check_at == Some(ended + 300)));
        assert!(records.iter().filter(|record| record.checks == 0).all(|record| record.next_check_at == Some(ended + 60)));
    }

    #[tokio::test]
    async fn an_unreachable_gateway_at_the_deadline_settles_unavailable() {
        // A configured gateway that cannot be reached: the deadline still ends the wait.
        let dir = TempDir::new();
        let paths = dir.paths();
        let base = refusing_gateway().await;
        gateway_settings(&paths, &base);
        let state = state_with(paths, Some(session()));
        let ended = 6_000_000_i64;
        let id = seed(&state, "req-dead", UsageRoute::Metered, "gen-dead", Some(500), ended);

        assert_eq!(reconcile_due(&state, ended + DAY - 1).await, 0, "before the deadline the check is retried");
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Reported);
        assert_eq!(record.checks, 0, "a failed lookup consumes no check");

        assert_eq!(reconcile_due(&state, ended + DAY).await, 1, "the deadline settles it");
        let record = load(&state, &id);
        assert_eq!(record.settlement, Settlement::Unavailable);
        assert_eq!(record.next_check_at, None);
        assert_eq!(record.checks, 1, "the deadline check is consumed once");

        // The same deadline applies with no gateway configured at all.
        let other = TempDir::new();
        let no_gateway = state_with(other.paths(), None);
        let id = seed(&no_gateway, "req-none", UsageRoute::TimePass, "gen-none", None, ended);
        assert_eq!(reconcile_due(&no_gateway, ended + 60).await, 0, "no gateway consumes no check");
        assert_eq!(load(&no_gateway, &id).checks, 0);
        assert_eq!(reconcile_due(&no_gateway, ended + DAY).await, 1, "the deadline still applies");
        let record = load(&no_gateway, &id);
        assert_eq!(record.settlement, Settlement::Unavailable);
        assert_eq!(record.next_check_at, None);
        assert_eq!(record.checks, 1);
    }
}
