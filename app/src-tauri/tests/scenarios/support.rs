//! The one place the scenario suite sets itself up.
//!
//! A scenario starts the in-process sim, signs its test account in through the sim's own
//! identity service (PKCE, S256), writes `gateways.json` with the sim's loopback URLs, and
//! builds the app's `AppState` in a temp directory with a clock the test moves by hand.
//!
//! With `BUDDY_SCENARIO_BASE_URL` and `BUDDY_SCENARIO_TOKEN` set, the same suite targets a
//! staging server instead (T3.7): `gateways.json` names the staging gateways, the token is the
//! test account's session, and the sim is never started, bound or driven. The scenarios that
//! inject a `Fault` need the sim's fault control, which the real services do not have; the run
//! re-executes its own binary with those scenarios filtered out, prints them as skipped, and
//! never counts them as passing. The setup is kept in this file so both modes share it.

#![allow(dead_code)] // Each scenario file uses the part it needs.

use gateway_sim::{
    Control, ControlCommand, ControlError, Fault, RequestCounter, Route as SimRoute, SIM_ACCOUNT_ID, SIM_CLIENT_ID, ServerSettings, Sim, SimConfig,
    SimModel, SimPlan, Violation,
};
use golden_retriever_lib::testing::{
    self, AccountSession, AppState, ChatMessage, ChatTurn, FakeClock, ModelEvent, Opener, Paths, Purchase, RefreshStore, Route, SecretToken,
};
use http_stub::{Reply, Stub};
use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use url::{Host, Url};

/// The metered catalogue model: a 100-token cap at one micro-dollar per million tokens, so
/// one answer's four completion tokens cost four micro-dollars upstream and six charged.
pub const METERED_MODEL: &str = "companion-metered";
/// The pass catalogue model, priced like the metered one.
pub const PASS_MODEL: &str = "companion-pass";
/// A pass model whose upstream rate is above the default pass ceiling (SC-34).
pub const CEILING_MODEL: &str = "companion-above-ceiling";
/// A metered model whose reservation never fits a small balance (SC-22).
pub const EXPENSIVE_MODEL: &str = "companion-expensive";

/// The sim's default policy margin (30%), used by the estimate helpers below.
pub const MARGIN_BP: u16 = 3_000;
/// The app's per-round completion cap (`MAX_TOKENS` in `chat.rs`).
pub const APP_MAX_TOKENS: u32 = 1_024;

/// One installed local model, as the stub runtime lists it.
pub const LOCAL_TAGS: &str = r#"{"models":[
    {"name":"gemma4:e4b","size":1000000,
     "details":{"family":"gemma","parameter_size":"4B","quantization_level":"Q4_K_M"}}
]}"#;

// --- The run's target: the in-process sim, or a staging server (T3.7) ---------------------

/// The staging server's root. Its gateways are at `models/v1` and `pay`, and its test-control
/// plane at `sim`.
pub const BASE_URL_VAR: &str = "BUDDY_SCENARIO_BASE_URL";
/// The staging test account's bearer token.
pub const TOKEN_VAR: &str = "BUDDY_SCENARIO_TOKEN";
/// Internal: marks the process a staging run re-executes, so it does not re-execute again.
pub const STAGING_CHILD_VAR: &str = "BUDDY_SCENARIO_STAGING_CHILD";

/// Where this run of the suite points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunTarget {
    /// The in-process sim, the default.
    Sim,
    /// A staging server, named by the environment.
    Staging(StagingTarget),
}

/// The staging server this run points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagingTarget {
    /// The server root, with a trailing slash so its paths join beneath it.
    pub base_url: Url,
    /// The test account's bearer token. Its `Debug` and `Display` never print the value.
    pub token: SecretToken,
}

/// Why the environment does not name a run target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetError {
    EmptyBaseUrl,
    EmptyToken,
    MissingToken,
    TokenWithoutBaseUrl,
    InvalidBaseUrl,
}

impl fmt::Display for TargetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            TargetError::EmptyBaseUrl => "BUDDY_SCENARIO_BASE_URL is set but empty: an empty address is not a staging target",
            TargetError::EmptyToken => "BUDDY_SCENARIO_TOKEN is set but empty: an empty token is not a session",
            TargetError::MissingToken => "BUDDY_SCENARIO_BASE_URL is set but BUDDY_SCENARIO_TOKEN is not: a staging run needs its account token",
            TargetError::TokenWithoutBaseUrl => "BUDDY_SCENARIO_TOKEN is set but BUDDY_SCENARIO_BASE_URL is not: a token alone names no server",
            TargetError::InvalidBaseUrl => {
                "BUDDY_SCENARIO_BASE_URL is not an https address (or a loopback http one) without a placeholder host, credentials or a query"
            }
        };
        formatter.write_str(message)
    }
}

/// Reads the suite's target from the two environment values. Both absent is the sim; both
/// present is staging; anything else is an error, never a silent fall back to the sim.
pub fn select_target(base: Option<&str>, token: Option<&str>) -> Result<RunTarget, TargetError> {
    match (base, token) {
        (None, None) => Ok(RunTarget::Sim),
        (None, Some(token)) if token.trim().is_empty() => Err(TargetError::EmptyToken),
        (None, Some(_)) => Err(TargetError::TokenWithoutBaseUrl),
        (Some(base), _) if base.trim().is_empty() => Err(TargetError::EmptyBaseUrl),
        (Some(_), None) => Err(TargetError::MissingToken),
        (Some(_), Some(token)) if token.trim().is_empty() => Err(TargetError::EmptyToken),
        (Some(base), Some(token)) => {
            let base_url = staging_base_url(base)?;
            let token = SecretToken::new(token).ok_or(TargetError::EmptyToken)?;
            Ok(RunTarget::Staging(StagingTarget { base_url, token }))
        }
    }
}

/// The process's target as read from the environment, once.
fn target_result() -> Result<RunTarget, TargetError> {
    static TARGET: OnceLock<Result<RunTarget, TargetError>> = OnceLock::new();
    TARGET
        .get_or_init(|| {
            let base = std::env::var(BASE_URL_VAR).ok();
            let token = std::env::var(TOKEN_VAR).ok();
            select_target(base.as_deref(), token.as_deref())
        })
        .clone()
}

/// The process's target. An invalid environment stops the run instead of quietly running the
/// sim: a staging url that was not set is not a target.
pub fn target() -> RunTarget {
    target_result().unwrap_or_else(|error| panic!("the scenario suite's target is invalid: {error}"))
}

/// The staging root: https, or loopback http; no placeholder host, credentials, query or
/// fragment; a path is kept and given a trailing slash so the routes join beneath it.
fn staging_base_url(text: &str) -> Result<Url, TargetError> {
    let mut url = Url::parse(text.trim()).map_err(|_| TargetError::InvalidBaseUrl)?;
    let host = url.host_str().ok_or(TargetError::InvalidBaseUrl)?.to_ascii_lowercase();
    let placeholder = ["example.com", "example.org", "example.net"].iter().any(|name| host == *name || host.ends_with(&format!(".{name}")))
        || [".example", ".invalid", ".test"].iter().any(|suffix| host.ends_with(suffix))
        || ["example", "invalid", "test"].contains(&host.as_str());
    if placeholder || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
        return Err(TargetError::InvalidBaseUrl);
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_url(&url) => {}
        _ => return Err(TargetError::InvalidBaseUrl),
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Every scenario test the suite runs, sorted by name.
pub const ALL_SCENARIOS: &[&str] = &[
    "a_failed_model_list_keeps_the_known_models_and_blocks_the_paid_routes",
    "a_purchase_refreshes_once_after_an_expired_access_token",
    "refresh_tokens_never_reach_a_file_or_log",
    "sc_01_a_checkout_is_created_once",
    "sc_02_paid_by_card_grants_access",
    "sc_03_a_declined_card_then_a_paid_one_fulfils_once",
    "sc_04_an_expired_checkout_closes_the_attempt",
    "sc_05_a_delayed_payment_survives_a_restart_and_fulfils_once",
    "sc_06_a_failed_delayed_payment_grants_nothing",
    "sc_07_duplicate_and_reordered_webhooks_fulfil_once",
    "sc_08_a_dropped_webhook_is_repaired_by_the_reading_or_reconciliation",
    "sc_09_paid_after_expired_wins",
    "sc_10_a_killed_purchase_never_creates_a_second_session",
    "sc_11_a_second_pass_extends_the_first",
    "sc_12_a_wrong_local_clock_never_moves_the_pass",
    "sc_13_a_refund_can_leave_the_balance_negative",
    "sc_13_a_refund_shortens_or_ends_a_pass",
    "sc_13_refunds_are_partial_then_full_and_once_each",
    "sc_14_a_dispute_is_lost_then_won",
    "sc_15_a_foreign_client_reference_is_refused",
    "sc_15_a_foreign_creation_account_is_refused",
    "sc_16_a_price_that_is_not_the_owners_is_not_offered",
    "sc_17_buy_twice_resumes_the_open_attempt",
    "sc_20_a_top_up_shows_the_balance_and_the_activity",
    "sc_21_a_fallback_answer_keeps_both_models_and_the_streamed_cost",
    "sc_22_a_reservation_that_does_not_fit_is_refused_with_the_amount_needed",
    "sc_23_the_second_answer_after_the_balance_falls_is_refused",
    "sc_24_a_second_concurrent_answer_is_refused",
    "sc_25_a_stopped_answer_is_reconciled_from_the_generation_record",
    "sc_26_a_cut_stream_is_interrupted_and_reconciled",
    "sc_26_a_mid_stream_error_frame_is_failed_and_reconciled",
    "sc_27_a_killed_answer_is_abandoned_and_never_checked",
    "sc_27_an_identified_answer_left_open_by_a_crash_reconciles",
    "sc_28_a_reported_cost_that_differs_is_kept_logged_and_the_server_wins",
    "sc_29_a_missing_generation_record_is_checked_on_schedule_then_unavailable",
    "sc_30_a_pass_answer_draws_the_allowance_and_costs_nothing",
    "sc_31_an_exhausted_allowance_refuses_the_pass_but_not_the_credit",
    "sc_32_a_gap_starts_a_new_chain",
    "sc_32_the_allowance_window_resets_and_an_extension_continues_the_chain",
    "sc_33_a_pass_that_ends_during_use_stops_the_next_answer",
    "sc_34_a_model_above_the_pass_ceiling_is_metered",
    "sc_40_a_remote_tool_call_runs_once_and_the_answer_follows",
    "sc_41_a_fragmented_tool_call_is_reassembled",
    "sc_42_a_local_tool_call_gets_a_synthesized_id",
    "sc_43_the_last_round_forbids_tools_and_answers",
    "sc_44_bad_tool_calls_become_error_results",
    "sc_50_sign_in",
    "sc_51_the_access_token_expires_and_one_refresh_retries",
    "sc_52_a_failed_refresh_signs_out",
    "sc_53_an_interrupted_sign_in_leaves_no_session",
    "sc_60_failures_before_the_stream_map_to_their_codes",
    "sc_61_an_unavailable_payment_gateway_leaves_the_attempt_creating",
    "sc_62_an_unreachable_identity_keeps_the_session",
    "sc_63_a_failing_processor_reads_as_unavailable_and_changes_nothing",
    "sc_64_a_failed_refresh_reads_unknown_and_the_gateway_still_decides",
    "sc_65_a_route_with_sales_off_keeps_the_other_routes",
    "sc_66_a_route_with_its_service_off_hides_its_models",
    "sc_70_a_local_chat_ignores_each_remote_failure",
    "sc_71_a_local_chat_under_every_remote_failure_at_once",
    "sc_72_the_mock_stopping_mid_answer_leaves_the_local_route_working",
    "the_app_runs_without_tauri",
];

/// The scenarios that inject a `Fault`, sorted by name. They need the sim's fault control,
/// which the real services do not have, so a staging run skips them and lists them as skipped.
pub const FAULT_SCENARIOS: &[&str] = &[
    "a_failed_model_list_keeps_the_known_models_and_blocks_the_paid_routes",
    "a_purchase_refreshes_once_after_an_expired_access_token",
    "sc_01_a_checkout_is_created_once",
    "sc_07_duplicate_and_reordered_webhooks_fulfil_once",
    "sc_08_a_dropped_webhook_is_repaired_by_the_reading_or_reconciliation",
    "sc_12_a_wrong_local_clock_never_moves_the_pass",
    "sc_13_refunds_are_partial_then_full_and_once_each",
    "sc_21_a_fallback_answer_keeps_both_models_and_the_streamed_cost",
    "sc_24_a_second_concurrent_answer_is_refused",
    "sc_26_a_cut_stream_is_interrupted_and_reconciled",
    "sc_26_a_mid_stream_error_frame_is_failed_and_reconciled",
    "sc_27_a_killed_answer_is_abandoned_and_never_checked",
    "sc_27_an_identified_answer_left_open_by_a_crash_reconciles",
    "sc_29_a_missing_generation_record_is_checked_on_schedule_then_unavailable",
    "sc_32_a_gap_starts_a_new_chain",
    "sc_32_the_allowance_window_resets_and_an_extension_continues_the_chain",
    "sc_33_a_pass_that_ends_during_use_stops_the_next_answer",
    "sc_41_a_fragmented_tool_call_is_reassembled",
    // The identity scenarios move the sim's clock or fail its service to expire a token and
    // take the identity service down: the real services have no equivalent control.
    "sc_51_the_access_token_expires_and_one_refresh_retries",
    "sc_52_a_failed_refresh_signs_out",
    "sc_60_failures_before_the_stream_map_to_their_codes",
    "sc_61_an_unavailable_payment_gateway_leaves_the_attempt_creating",
    "sc_62_an_unreachable_identity_keeps_the_session",
    "sc_63_a_failing_processor_reads_as_unavailable_and_changes_nothing",
    "sc_64_a_failed_refresh_reads_unknown_and_the_gateway_still_decides",
    "sc_65_a_route_with_sales_off_keeps_the_other_routes",
    "sc_66_a_route_with_its_service_off_hides_its_models",
    "sc_70_a_local_chat_ignores_each_remote_failure",
    "sc_71_a_local_chat_under_every_remote_failure_at_once",
    "sc_72_the_mock_stopping_mid_answer_leaves_the_local_route_working",
];

/// The libtest arguments that filter the fault scenarios out of a re-executed staging run.
pub fn skip_arguments() -> Vec<String> {
    let mut arguments = Vec::with_capacity(FAULT_SCENARIOS.len() * 2);
    for name in FAULT_SCENARIOS {
        arguments.push("--skip".to_owned());
        arguments.push((*name).to_owned());
    }
    arguments
}

/// What a staging run executes and what it skips, and the summary it prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagingSummary {
    pub base_url: String,
    pub date: String,
    pub executed: Vec<&'static str>,
    pub skipped: Vec<&'static str>,
}

impl StagingSummary {
    /// The run's plan: every scenario less the fault-based ones, which are only skipped.
    pub fn new(target: &StagingTarget, date: String) -> StagingSummary {
        let executed = ALL_SCENARIOS.iter().copied().filter(|name| !FAULT_SCENARIOS.contains(name)).collect();
        StagingSummary { base_url: target.base_url.as_str().to_owned(), date, executed, skipped: FAULT_SCENARIOS.to_vec() }
    }

    /// The summary and the skip list. The skipped scenarios are named one per line and are
    /// not counted in the executed total, so the run can never read them as passing.
    pub fn text(&self) -> String {
        let mut text = format!(
            "staging run against {} on {} (UTC)\n{} scenarios execute; {} skipped and not counted as passed:\n",
            self.base_url,
            self.date,
            self.executed.len(),
            self.skipped.len()
        );
        for name in &self.skipped {
            text.push_str(&format!("  - {name}\n"));
        }
        text
    }
}

/// The UTC calendar day of a Unix instant, as `YYYY-MM-DD`.
pub fn utc_date(unix: i64) -> String {
    let (year, month, day) = civil_from_days(unix.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
}

/// Writes past libtest's per-test capture: the summary belongs to the run, not to one test.
fn write_stderr(text: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.flush();
}

/// A staging run re-executes its own test binary with the fault scenarios filtered out, so
/// libtest reports them as filtered rather than passed. This process prints the summary and
/// the skip list, runs the child, and exits with its status; the child (marked by the
/// environment) does the actual work. The sim is never started, bound or driven.
pub fn exec_staging_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::var_os(STAGING_CHILD_VAR).is_some() {
            // The child the staging summary launched: it runs the scenarios.
            return;
        }
        let target = match target_result() {
            Ok(RunTarget::Staging(target)) => target,
            Ok(RunTarget::Sim) => return,
            Err(error) => {
                write_stderr(&format!("the scenario suite's target is invalid: {error}\n"));
                std::process::exit(2);
            }
        };
        let summary = StagingSummary::new(&target, utc_date(now_unix()));
        write_stderr(&summary.text());
        let arguments: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        let serial = arguments.iter().any(|argument| argument.to_string_lossy().starts_with("--test-threads"));
        let executable = std::env::current_exe().unwrap_or_else(|error| {
            write_stderr(&format!("the staging run could not find its own test binary: {error}\n"));
            std::process::exit(1);
        });
        let mut command = Command::new(executable);
        command.args(&arguments);
        command.args(skip_arguments());
        // The scenarios share one staging account and assert its balances, passes and request
        // counts, so they run one at a time.
        if !serial {
            command.arg("--test-threads=1");
        }
        command.env(STAGING_CHILD_VAR, "1");
        let status = command.status().unwrap_or_else(|error| {
            write_stderr(&format!("the staging run could not re-run the scenario suite: {error}\n"));
            std::process::exit(1);
        });
        std::process::exit(status.code().unwrap_or(1));
    });
}

// --- The backend: the in-process sim, or the staging server's test-control plane -----------

/// What a scenario drives: the in-process sim's control endpoint and books, or the staging
/// server's test-control plane and operator report.
pub enum SimTarget {
    Local(Sim),
    Staging(StagingSim),
}

impl SimTarget {
    /// The typed control client: the sim's own, or the staging test-control plane's.
    pub fn control(&self) -> ControlTarget {
        match self {
            SimTarget::Local(sim) => ControlTarget::Local(sim.control()),
            SimTarget::Staging(staging) => ControlTarget::Staging(StagingControl::new(staging)),
        }
    }

    /// The requests served, for the local-independence and request-count assertions.
    pub fn requests_served(&self) -> u64 {
        match self {
            SimTarget::Local(sim) => sim.requests_served(),
            SimTarget::Staging(staging) => staging.report().requests_served,
        }
    }

    /// The same counter as a handle that outlives the sim (SC-72).
    pub fn request_counter(&self) -> CounterHandle {
        match self {
            SimTarget::Local(sim) => CounterHandle::Local(sim.request_counter()),
            SimTarget::Staging(staging) => CounterHandle::Staging(Box::new(staging.clone())),
        }
    }

    /// The invariants the server checks; a scenario asserts this is empty at the end.
    pub fn check_invariants(&self) -> Vec<Violation> {
        match self {
            SimTarget::Local(sim) => sim.check_invariants(),
            SimTarget::Staging(staging) => staging.report().violations,
        }
    }

    /// The root the gateways are joined to: the sim's loopback root or the staging server.
    pub fn base_url(&self) -> Url {
        match self {
            SimTarget::Local(sim) => sim.base_url(),
            SimTarget::Staging(staging) => staging.base_url.clone(),
        }
    }
}

/// The staging server's test-control plane: `POST /sim/control` takes the same command bodies
/// the sim's endpoint takes, and `GET /sim/report` is the staging-only operator report (the
/// requests served and the SRV invariants over the real ledger; P5).
#[derive(Clone)]
pub struct StagingSim {
    base_url: Url,
    token: SecretToken,
    control_endpoint: Url,
    report_url: Url,
    client: reqwest::Client,
}

impl StagingSim {
    pub fn new(base_url: Url, token: SecretToken) -> StagingSim {
        let control_endpoint = base_url.join("sim/control").expect("a valid staging control path");
        let report_url = base_url.join("sim/report").expect("a valid staging report path");
        let client = staging_client(&base_url);
        StagingSim { base_url, token, control_endpoint, report_url, client }
    }

    /// The operator report. The scenarios' assertions are synchronous, so it runs on its own
    /// thread and runtime instead of blocking the test's runtime.
    fn report(&self) -> StagingReport {
        let url = self.report_url.clone();
        let token = self.token.expose().to_owned();
        let loopback = is_loopback_url(&self.base_url);
        let body = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("build the staging report runtime");
            runtime.block_on(async move {
                let response = staging_client_for(loopback).get(url).bearer_auth(token).send().await.expect("reach the staging operator report");
                assert_eq!(response.status(), reqwest::StatusCode::OK, "the staging operator report answers");
                response.json::<serde_json::Value>().await.expect("the staging operator report is JSON")
            })
        })
        .join()
        .expect("the staging operator report finishes");
        StagingReport::from_json(&body)
    }
}

/// The staging operator report: the requests the server served and the SRV invariants over
/// the real ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagingReport {
    pub requests_served: u64,
    pub violations: Vec<Violation>,
}

impl StagingReport {
    /// Parses the report's JSON. A violation names its invariant with a static id, so the
    /// names are leaked; a report holds at most a handful and this is test code.
    pub fn from_json(value: &serde_json::Value) -> StagingReport {
        let requests_served = value["requests_served"].as_u64().expect("the staging report carries requests_served");
        let violations = value["violations"]
            .as_array()
            .expect("the staging report carries violations")
            .iter()
            .map(|row| {
                let invariant = row["invariant"].as_str().expect("a violation names its invariant");
                let detail = row["detail"].as_str().expect("a violation says what broke");
                Violation::new(Box::leak(invariant.to_owned().into_boxed_str()), detail.to_owned())
            })
            .collect();
        StagingReport { requests_served, violations }
    }
}

/// The request counter, which outlives the sim in SC-72.
pub enum CounterHandle {
    Local(RequestCounter),
    Staging(Box<StagingSim>),
}

impl CounterHandle {
    pub fn served(&self) -> u64 {
        match self {
            CounterHandle::Local(counter) => counter.served(),
            CounterHandle::Staging(staging) => staging.report().requests_served,
        }
    }
}

/// The typed control client for the run's backend.
pub enum ControlTarget {
    Local(Control),
    Staging(StagingControl),
}

/// A command the real services have no equivalent for. The scenarios that use one are
/// fault-based and filtered out of a staging run; a stray call fails loudly instead of
/// pretending staging obeyed it.
fn staging_has_no(what: &str) -> ControlError {
    ControlError::Refused { status: 501, body: format!("the staging server has no {what}; the scenario that needs it must be skipped on staging") }
}

impl ControlTarget {
    pub async fn set_fault(&self, fault: Fault) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.set_fault(fault).await,
            ControlTarget::Staging(_) => Err(staging_has_no("fault control")),
        }
    }

    pub async fn clear_faults(&self) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.clear_faults().await,
            ControlTarget::Staging(_) => Err(staging_has_no("fault control")),
        }
    }

    pub async fn fail_next_webhook_delivery(&self) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.fail_next_webhook_delivery().await,
            ControlTarget::Staging(_) => Err(staging_has_no("fault control")),
        }
    }

    pub async fn always_call_tools(&self, on: bool) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.always_call_tools(on).await,
            ControlTarget::Staging(_) => Err(staging_has_no("a scripted model")),
        }
    }

    pub async fn report_next_generation_cost(&self, micro: i64) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.report_next_generation_cost(micro).await,
            ControlTarget::Staging(_) => Err(staging_has_no("a scripted generation record")),
        }
    }

    pub async fn account_report(&self, account_id: &str) -> Result<serde_json::Value, ControlError> {
        match self {
            ControlTarget::Local(control) => control.account_report(account_id).await,
            ControlTarget::Staging(control) => control.send(&ControlCommand::AccountReport { account_id: account_id.to_owned() }).await,
        }
    }

    pub async fn claim_next_session_owner(&self, account_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.claim_next_session_owner(account_id).await,
            ControlTarget::Staging(_) => Err(staging_has_no("a scripted session reading")),
        }
    }

    pub async fn pay(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.pay(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Pay { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn decline(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.decline(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Decline { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn pay_async(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.pay_async(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::PayAsync { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn async_succeed(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.async_succeed(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::AsyncSucceed { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn async_fail(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.async_fail(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::AsyncFail { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn expire(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.expire(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Expire { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn refund(&self, session_id: &str, amount_cents: i64) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.refund(session_id, amount_cents).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Refund { session_id: session_id.to_owned(), amount_cents }).await,
        }
    }

    pub async fn dispute(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.dispute(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Dispute { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn dispute_lost(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.dispute_lost(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::DisputeLost { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn dispute_won(&self, session_id: &str) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.dispute_won(session_id).await,
            ControlTarget::Staging(control) => control.done(ControlCommand::DisputeWon { session_id: session_id.to_owned() }).await,
        }
    }

    pub async fn reconcile(&self) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.reconcile().await,
            ControlTarget::Staging(control) => control.done(ControlCommand::Reconcile).await,
        }
    }

    /// The identity tokens' lifetimes for the tokens issued afterwards. The scenario suite
    /// uses a short access token to exercise one refresh and retry (SC-51).
    pub async fn set_token_lifetimes(&self, access_secs: i64, refresh_secs: i64) -> Result<(), ControlError> {
        match self {
            ControlTarget::Local(control) => control.set_token_lifetimes(access_secs, refresh_secs).await,
            ControlTarget::Staging(_) => Err(staging_has_no("token lifetime control")),
        }
    }
}

/// The staging test-control client: the sim's command bodies, bearer-authenticated.
pub struct StagingControl {
    endpoint: Url,
    token: SecretToken,
    client: reqwest::Client,
}

impl StagingControl {
    fn new(staging: &StagingSim) -> StagingControl {
        StagingControl { endpoint: staging.control_endpoint.clone(), token: staging.token.clone(), client: staging.client.clone() }
    }

    /// Sends one command and returns its JSON answer (the account report's body; `null` for
    /// a command that answers no content).
    pub async fn send(&self, command: &ControlCommand) -> Result<serde_json::Value, ControlError> {
        let response = self.client.post(self.endpoint.clone()).bearer_auth(self.token.expose()).json(command).send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(ControlError::Refused { status: status.as_u16(), body: response.text().await.unwrap_or_default() });
        }
        let bytes = response.bytes().await?;
        if bytes.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|error| ControlError::InvalidAnswer { detail: format!("the staging control answer is not JSON: {error}") })
    }

    async fn done(&self, command: ControlCommand) -> Result<(), ControlError> {
        self.send(&command).await.map(|_| ())
    }
}

/// The staging test account's session: the token is the bearer the run was given, and the
/// identity service's userinfo names the account its checkouts must credit.
pub async fn staging_session(target: &StagingTarget) -> AccountSession {
    let url = target.base_url.join("id/userinfo").expect("a valid staging userinfo path");
    let response =
        staging_client(&target.base_url).get(url).bearer_auth(target.token.expose()).send().await.expect("reach the staging identity service");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "the staging token is a live session");
    let body: serde_json::Value = response.json().await.expect("the staging userinfo is JSON");
    let account_id = body["sub"].as_str().expect("the staging userinfo names the account").to_owned();
    AccountSession { account_id, token: target.token.clone() }
}

/// The bound on one staging request. A server that accepts a connection and then never answers
/// fails the suite in bounded time instead of hanging it. Ten seconds leaves room for a
/// deployed staging server's ledger report; the suite's own held answers last two seconds and
/// are driven through the app, not this client.
pub const STAGING_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// An HTTP client for the staging server: loopback bypasses the system proxy, as the sim's
/// own clients do; a deployed server may use it.
fn staging_client(base_url: &Url) -> reqwest::Client {
    staging_client_for(is_loopback_url(base_url))
}

fn staging_client_for(loopback: bool) -> reqwest::Client {
    staging_client_with_timeout(loopback, STAGING_REQUEST_TIMEOUT)
}

fn staging_client_with_timeout(loopback: bool, request_timeout: Duration) -> reqwest::Client {
    let builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(request_timeout);
    let builder = if loopback { builder.no_proxy() } else { builder };
    builder.build().expect("build the staging HTTP client")
}

/// The request bound is real: a server that accepts the connection and never answers makes the
/// client fail as a timeout, so an unresponsive staging server cannot hang the suite.
#[tokio::test]
async fn a_staging_request_times_out_when_the_server_never_answers() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind a hanging server");
    let address = listener.local_addr().expect("the hanging server's address");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept the request");
        // Keep the connection open without answering until the client gives up.
        let _open = stream;
        std::future::pending::<()>().await;
    });
    let url = Url::parse(&format!("http://{address}/sim/report")).expect("a valid hanging path");
    let client = staging_client_with_timeout(true, Duration::from_millis(100));
    let started = std::time::Instant::now();

    let error = client.get(url).send().await.expect_err("a held connection is not an answer");

    assert!(error.is_timeout(), "the client enforces its own bound: {error}");
    assert!(started.elapsed() < Duration::from_secs(2), "the test's bound is short in wall time");
    assert!(STAGING_REQUEST_TIMEOUT > Duration::from_secs(2), "the suite's two-second held answers fit inside the staging bound");
    assert!(STAGING_REQUEST_TIMEOUT <= Duration::from_secs(30), "the staging bound stays a bound");
    server.abort();
}

// --- The fixture ---------------------------------------------------------------------------

/// The pieces every scenario needs: a temp directory, a running sim with a signed-in test
/// account, the app's paths and a clock the test moves.
pub struct Fixture {
    pub dir: TempDir,
    pub paths: Paths,
    pub sim: SimTarget,
    pub session: AccountSession,
    pub clock: Arc<FakeClock>,
    pub opener: testing::TestOpener,
}

impl Fixture {
    /// A sim started from `config`, its test account signed in, and `gateways.json` written.
    pub async fn start(tag: &str, config: SimConfig) -> Fixture {
        let fixture = Fixture::bare(tag, config).await;
        write_gateways(&fixture.paths, &fixture.sim);
        fixture
    }

    /// The same, with no `gateways.json`: the "not set up" state. In a staging run no sim is
    /// started; the fixture holds the staging server and the token's session instead.
    pub async fn bare(tag: &str, config: SimConfig) -> Fixture {
        exec_staging_once();
        let dir = TempDir::new(tag);
        let paths = testing::paths_in(&dir.0).expect("the scenario paths");
        let clock = Arc::new(FakeClock::new(1_700_000_000, 0.0));
        let opener = testing::TestOpener::new();
        match target() {
            RunTarget::Sim => {
                let sim = Sim::start(config).await;
                // A long token lifetime so a scenario may move the sim's clock weeks ahead
                // without the access token expiring (the pass scenarios do).
                sim.control().set_token_lifetimes(90 * 24 * 60 * 60, 90 * 24 * 60 * 60).await.expect("set the token lifetimes");
                let session = sign_in(&sim).await;
                Fixture { dir, paths, sim: SimTarget::Local(sim), session, clock, opener }
            }
            RunTarget::Staging(staging) => {
                let session = staging_session(&staging).await;
                Fixture { dir, paths, sim: SimTarget::Staging(StagingSim::new(staging.base_url, staging.token)), session, clock, opener }
            }
        }
    }

    /// The state a scenario drives, with a dead local runtime.
    pub fn state(&self) -> AppState {
        self.state_with_local(DEAD_LOCAL)
    }

    /// The state with an explicit local runtime.
    pub fn state_with_local(&self, local_url: &str) -> AppState {
        app_state(self.paths.clone(), Some(self.session.clone()), local_url, self.clock.clone())
    }
}

/// A unique directory under the system temp dir, removed when the test ends.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("gr-scenario-{tag}-{}-{nanos}-{serial}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create the scenario directory");
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One plan row, at the owner's price for the app's own plan keys.
pub fn plan(key: &str, months: u32, price_cents: i64) -> SimPlan {
    SimPlan { key: key.to_owned(), months, price_cents, currency: "usd".to_owned(), lookup_key: key.to_owned(), active: true }
}

/// One catalogue model with a 100-token output cap and a tool-capable list entry.
pub fn model(public_id: &str, route: SimRoute, prompt_rate: i64, completion_rate: i64) -> SimModel {
    SimModel {
        public_id: public_id.to_owned(),
        display_name: public_id.to_owned(),
        route,
        offered: true,
        allowed_operations: vec!["chat".to_owned()],
        max_output_tokens: 100,
        context_length: 8_192,
        prompt_rate_micro_per_mtok: prompt_rate,
        completion_rate_micro_per_mtok: completion_rate,
        supported_parameters: vec!["tools".to_owned()],
        restricted_regions: Vec::new(),
    }
}

/// The sim the scenarios share: the owner's three plans and four catalogue models.
pub fn sim_config() -> SimConfig {
    SimConfig {
        plans: vec![plan("cloud_pass_1m", 1, 500), plan("cloud_pass_3m", 3, 1_000), plan("cloud_pass_9m", 9, 2_000)],
        catalog: vec![
            model(METERED_MODEL, SimRoute::Metered, 0, 1_000_000),
            model(PASS_MODEL, SimRoute::TimePass, 0, 1_000_000),
            model(CEILING_MODEL, SimRoute::TimePass, 0, 20_000_000),
            model(EXPENSIVE_MODEL, SimRoute::Metered, 0, 100_000_000_000),
        ],
        settings: ServerSettings::default(),
    }
}

/// A loopback HTTP client that never goes through a proxy.
pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("build the scenario HTTP client")
}

/// Signs the sim's one test account in through its identity service with PKCE (S256) and
/// returns the session the app would hold. The verifier is RFC 7636 Appendix B's public test
/// value; it protects nothing here and is not a credential.
pub async fn sign_in(sim: &Sim) -> AccountSession {
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    const REDIRECT: &str = "http://127.0.0.1:45123/callback";
    const STATE: &str = "scenario-state";
    let client = http();
    let mut authorize = sim.base_url().join("id/authorize").expect("a valid authorize path");
    authorize
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", SIM_CLIENT_ID)
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("state", STATE)
        .append_pair("code_challenge", CHALLENGE)
        .append_pair("code_challenge_method", "S256")
        .append_pair("scope", "openid offline_access");
    let response = client.get(authorize).send().await.expect("reach the sim's authorize endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::FOUND, "the sim approves its test account at once");
    let location = response.headers().get("location").and_then(|value| value.to_str().ok()).expect("the redirect location").to_owned();
    assert_eq!(query_value(&location, "state").as_deref(), Some(STATE), "the state is echoed");
    let code = query_value(&location, "code").expect("the redirect carries the code");

    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", REDIRECT),
        ("client_id", SIM_CLIENT_ID),
        ("code_verifier", VERIFIER),
    ]
    .iter()
    .map(|(name, value)| format!("{name}={value}"))
    .collect::<Vec<String>>()
    .join("&");
    let response = client
        .post(sim.base_url().join("id/token").expect("a valid token path"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .expect("reach the sim's token endpoint");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "the code is exchanged");
    let body: serde_json::Value = response.json().await.expect("the token response is JSON");
    let access = body["access_token"].as_str().expect("the token response carries an access token").to_owned();
    AccountSession { account_id: SIM_ACCOUNT_ID.to_owned(), token: SecretToken::new(access).expect("the sim issued a token") }
}

/// One query parameter of a URL, without percent-decoding (the sim's values are plain).
fn query_value(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| value.to_owned())
    })
}

/// Writes `gateways.json` with the target's model and payment URLs, as the person's setup
/// would: the sim's loopback URLs, or the staging server's.
pub fn write_gateways(paths: &Paths, sim: &SimTarget) {
    write_gateways_with_top_up_min(paths, sim, 500);
}

/// The same file with an explicit top-up minimum (SC-23 needs a one-cent top-up).
pub fn write_gateways_with_top_up_min(paths: &Paths, sim: &SimTarget, min_cents: i64) {
    let pay = sim.base_url().join("pay").expect("a valid payments url");
    write_gateways_with(paths, sim, pay.as_str(), min_cents);
}

/// The same file with the payment gateway at another address (SC-61 points it at a dead port
/// and then back at the sim).
pub fn write_gateways_with_payment_base(paths: &Paths, sim: &SimTarget, payment_base: &str) {
    write_gateways_with(paths, sim, payment_base, 500);
}

fn write_gateways_with(paths: &Paths, sim: &SimTarget, payment_base: &str, min_cents: i64) {
    let models = sim.base_url().join("models/v1").expect("a valid models url");
    // The identity service is nested at `/id` on the same server; `join` keeps the trailing
    // slash of the base from doubling the path.
    let identity = sim.base_url().join("id").expect("a valid identity url");
    let text = serde_json::json!({
        "model_gateway": { "base_url": models.as_str(), "contract": "v1" },
        "payment_gateway": {
            "base_url": payment_base,
            "api_version": "2026-11-18.endive",
            "success_url": "https://pay.buddy.app/done",
            "cancel_url": "https://pay.buddy.app/cancelled",
            "currency": "USD",
            "top_up_min_cents": min_cents,
            "top_up_max_cents": 50_000
        },
        "identity": { "issuer": identity.as_str(), "client_id": gateway_sim::SIM_CLIENT_ID }
    });
    std::fs::write(paths.settings_file(), serde_json::to_vec_pretty(&text).expect("the settings are JSON")).expect("write gateways.json");
}

/// Writes a `gateways.json` whose model gateway is `base_url` (a scripted stub, for the
/// client-shape scenarios).
pub fn write_model_gateway(paths: &Paths, base_url: &str) {
    let text = serde_json::json!({ "model_gateway": { "base_url": base_url, "contract": "v1" } });
    std::fs::write(paths.settings_file(), serde_json::to_vec_pretty(&text).expect("the settings are JSON")).expect("write gateways.json");
}

/// The app's state in `paths`, with the local runtime at `local_url` and the test's clock.
pub fn app_state(paths: Paths, session: Option<AccountSession>, local_url: &str, clock: Arc<FakeClock>) -> AppState {
    testing::state_with(paths, session, testing::ai_at(local_url), clock).expect("build the app state")
}

/// The refresh token's home for the identity scenarios: in memory, so no test opens the
/// machine's real credential store (D-015). A scenario reads what it holds to prove the
/// rotation and the sign-out.
#[derive(Default)]
pub struct MemoryStore {
    token: Mutex<Option<String>>,
}

impl MemoryStore {
    pub fn stored(&self) -> Option<String> {
        self.token.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

impl RefreshStore for MemoryStore {
    fn load(&self) -> Option<String> {
        self.stored()
    }

    fn save(&self, token: &str) -> Result<(), String> {
        *self.token.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(token.to_owned());
        Ok(())
    }

    fn delete(&self) {
        *self.token.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
    }
}

/// The app's state with an explicit refresh-token store: the sign-in scenarios drive the
/// real flow without touching the machine's credential store.
pub fn state_with_store(paths: Paths, session: Option<AccountSession>, local_url: &str, clock: Arc<FakeClock>, store: Arc<MemoryStore>) -> AppState {
    testing::state_with_store(paths, session, testing::ai_at(local_url), clock, store).expect("build the app state")
}

/// A dead loopback address, for a state that must never read the local runtime.
pub const DEAD_LOCAL: &str = "http://127.0.0.1:9";

/// The app's events, collected in order for assertions.
#[derive(Clone, Default)]
pub struct Events(Arc<Mutex<Vec<ModelEvent>>>);

impl Events {
    pub fn send(&self, event: ModelEvent) {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner()).push(event);
    }

    pub fn all(&self) -> Vec<ModelEvent> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }

    pub fn deltas(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::Delta { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    pub fn failed(&self) -> Vec<(testing::FailureCode, Option<i64>)> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::Failed { code, required_micro_usd } => Some((code, required_micro_usd)),
                _ => None,
            })
            .collect()
    }

    pub fn finished(&self) -> bool {
        self.all().iter().any(|event| matches!(event, ModelEvent::Finished { .. }))
    }

    pub fn started(&self) -> bool {
        self.all().iter().any(|event| matches!(event, ModelEvent::Started { .. }))
    }

    pub fn tool_uses(&self) -> Vec<String> {
        self.all()
            .into_iter()
            .filter_map(|event| match event {
                ModelEvent::ToolUsed { name } => Some(name),
                _ => None,
            })
            .collect()
    }
}

/// One request round of a turn, as a scenario builds it.
pub fn turn(request_id: &str, route: Route, model: &str, prompt: &str, tools: bool) -> ChatTurn {
    ChatTurn {
        request_id: request_id.to_owned(),
        route,
        model: model.to_owned(),
        messages: vec![ChatMessage {
            role: "user".to_owned(),
            content: prompt.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            images: Vec::new(),
        }],
        tools,
    }
}

/// Runs one turn to its end. A turn that never ends fails the test instead of hanging it.
pub async fn drive(state: &AppState, turn: ChatTurn, events: &Events, cancel: Arc<Notify>) {
    let send = |event| events.send(event);
    tokio::time::timeout(Duration::from_secs(20), testing::run_turn(state, turn, &send, cancel)).await.expect("the turn finishes in time");
}

/// Runs one turn on a task, for the scenarios that hold it open or kill it mid-answer.
pub fn spawn_turn(state: Arc<AppState>, turn: ChatTurn, events: Events, cancel: Arc<Notify>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let send = |event| events.send(event);
        let _ = testing::run_turn(&state, turn, &send, cancel).await;
    })
}

/// Waits until `condition` holds, failing the test after a few seconds instead of hanging.
pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "the condition was not reached in time");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The purchase attempts the app persisted, oldest first (the file's own order).
pub fn persisted_attempts(paths: &Paths) -> Vec<serde_json::Value> {
    match std::fs::read(paths.purchases()) {
        Ok(bytes) => {
            serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|file| file["attempts"].as_array().cloned()).unwrap_or_default()
        }
        Err(_) => Vec::new(),
    }
}

/// Rewrites one persisted attempt's state, as a crash between the request and its answer
/// would leave it. The idempotency key and the attempt id are untouched.
pub fn rewrite_attempt_state(paths: &Paths, id: &str, state: serde_json::Value) {
    let bytes = std::fs::read(paths.purchases()).expect("the purchase record exists");
    let mut file: serde_json::Value = serde_json::from_slice(&bytes).expect("the purchase record is JSON");
    let attempts = file["attempts"].as_array_mut().expect("the record holds attempts");
    let attempt = attempts.iter_mut().find(|attempt| attempt["id"] == id).expect("the attempt is persisted");
    attempt["state"] = state;
    std::fs::write(paths.purchases(), serde_json::to_vec_pretty(&file).expect("the record is JSON")).expect("write the purchase record");
}

/// The usage records the app wrote, newest first.
pub fn records(state: &AppState) -> Vec<testing::UsageRecord> {
    state.usage.as_ref().expect("a usage store").recent(50, None, None).expect("read the usage records")
}

/// One purchase attempt as the interface receives it, including its state tag.
pub async fn start_purchase(state: &AppState, opener: &dyn Opener, purchase: Purchase) -> serde_json::Value {
    serde_json::to_value(testing::start_purchase(state, opener, purchase).await.expect("the purchase starts")).expect("an attempt view")
}

/// The attempt id of a view, as the interface receives it.
pub fn attempt_id(view: &serde_json::Value) -> String {
    view["id"].as_str().expect("the attempt id").to_owned()
}

/// The checkout session id of a view that has one.
pub fn session_id(view: &serde_json::Value) -> String {
    view["session_id"].as_str().expect("the checkout session id").to_owned()
}

/// Starts a purchase, lets the person pay on the hosted page, and reads the confirmation.
pub async fn buy(state: &AppState, sim: &SimTarget, opener: &dyn Opener, purchase: Purchase) -> (String, String) {
    let started = start_purchase(state, opener, purchase).await;
    let attempt = attempt_id(&started);
    let session = session_id(&started);
    sim.control().pay(&session).await.expect("the person pays");
    let confirmed = testing::advance_purchase(state, opener, &attempt, false).await.expect("the paid attempt is read");
    assert_eq!(serde_json::to_value(&confirmed).expect("a view")["state"], "confirmed", "the payment confirmed the attempt");
    (attempt, session)
}

/// Tops the account up and lets the balance reach the app's entitlement view.
pub async fn top_up(state: &AppState, sim: &SimTarget, opener: &dyn Opener, cents: i64) -> (String, String) {
    let bought = buy(state, sim, opener, Purchase::TopUp { amount_cents: cents }).await;
    state.account.refresh_entitlements(state).await;
    bought
}

/// Buys a pass and reports its server-side end from the entitlement view.
pub async fn buy_pass(state: &AppState, sim: &SimTarget, opener: &dyn Opener, plan_key: &str) -> i64 {
    buy(state, sim, opener, Purchase::TimePass { plan: plan_key.to_owned() }).await;
    state.account.refresh_entitlements(state).await;
    expires_at(state)
}

/// The active pass's server-side end, from the last fetched entitlements.
pub fn expires_at(state: &AppState) -> i64 {
    match state.account.entitlements().time_pass {
        testing::TimePassState::Active { expires_at } => expires_at,
        other => panic!("the pass is not active: {other:?}"),
    }
}

/// Every invariant the server checks; a scenario asserts this is empty at the end. In a
/// staging run it is the staging operator endpoint's report over the real ledger.
pub fn assert_clean(sim: &SimTarget) {
    let violations = sim.check_invariants();
    assert!(violations.is_empty(), "the server reports invariant violations: {violations:?}");
}

// --- The sim's own arithmetic, for asserting what it charged -------------------------------

/// One component's cost in integer micro-dollars: `ceil(tokens * rate / 1e6)`.
pub fn token_micro(tokens: u64, rate_micro_per_mtok: i64) -> i64 {
    if tokens == 0 || rate_micro_per_mtok <= 0 {
        return 0;
    }
    i64::try_from((i128::from(tokens) * i128::from(rate_micro_per_mtok) + 999_999) / 1_000_000).unwrap_or(i64::MAX)
}

/// The design's per-request price: `ceil(cost / (1 - margin))`.
pub fn price_micro(cost_micro: i64, margin_bp: u16) -> i64 {
    if cost_micro <= 0 {
        return 0;
    }
    let denominator = 10_000i128 - i128::from(margin_bp.min(9_999));
    i64::try_from((i128::from(cost_micro) * 10_000 + denominator - 1) / denominator).unwrap_or(i64::MAX)
}

/// The request body's length as the app's gateway driver sends it for a one-message turn
/// without tools. The sim's reservation estimate reads this length.
pub fn plain_body_len(model: &str, prompt: &str) -> usize {
    let body = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": APP_MAX_TOKENS,
        "stream": true,
    });
    serde_json::to_string(&body).expect("the body is JSON").len()
}

/// The maximum upstream cost the sim estimates for a plain turn (3 bytes per token, the
/// model's cap).
pub fn estimate_micro(model: &SimModel, prompt: &str) -> i64 {
    let tokens = (plain_body_len(&model.public_id, prompt) as u64).div_ceil(3);
    let cap = u64::from(APP_MAX_TOKENS).min(model.max_output_tokens);
    token_micro(tokens, model.prompt_rate_micro_per_mtok).saturating_add(token_micro(cap, model.completion_rate_micro_per_mtok))
}

/// The upstream cost of the answer the sim actually generates for a plain turn: 4 completion
/// tokens, and a prompt counted at 4 bytes per token.
pub fn actual_cost_micro(model: &SimModel, prompt: &str) -> i64 {
    let tokens = (plain_body_len(&model.public_id, prompt) as u64).div_ceil(4);
    token_micro(tokens, model.prompt_rate_micro_per_mtok).saturating_add(token_micro(4, model.completion_rate_micro_per_mtok))
}

/// Adds calendar months in UTC, clamped to the target month's last day, as the sim's pass
/// arithmetic does (OQ-3).
pub fn add_months(unix: i64, months: u32) -> i64 {
    let days = unix.div_euclid(86_400);
    let seconds = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let total = year * 12 + (month - 1) + i64::from(months);
    let new_year = total.div_euclid(12);
    let new_month = total.rem_euclid(12) + 1;
    let new_day = day.min(days_in_month(new_year, new_month));
    days_from_civil(new_year, new_month, new_day) * 86_400 + seconds
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 30,
    }
}

/// A local runtime stub answering one chat with the two-line NDJSON the local route reads.
pub fn local_chat_reply() -> Reply {
    Reply::stream(
        "application/x-ndjson",
        &["{\"message\":{\"role\":\"assistant\",\"content\":\"woof\"},\"done\":false}\n\
           {\"message\":{\"role\":\"assistant\",\"content\":\"!\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":5,\"eval_count\":3}\n"],
    )
}

/// A local runtime stub that lists one installed model.
pub fn local_tags_reply() -> Reply {
    Reply::json(200, LOCAL_TAGS)
}

/// An answer that parses as both a time-pass read and a credit read, for a scripted gateway
/// that answers the app's post-answer entitlement refresh.
pub fn refresh_reply() -> Reply {
    Reply::json(200, r#"{"data":{"active":false,"server_time":1700000000,"total_credits":20.0,"total_usage":0.0}}"#)
}

/// Starts a stub local runtime with the replies in order.
pub async fn local_runtime(replies: Vec<Reply>) -> Stub {
    Stub::start(replies).await
}
