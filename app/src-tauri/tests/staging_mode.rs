//! The staging mode's own checks (T3.7): the environment-selected target, the skip list, the
//! summary and the staging test-control plane's wire shape. None of these needs a live
//! staging server.

#[path = "scenarios/support.rs"]
mod support;

use gateway_sim::{Fault, Violation};
use golden_retriever_lib::testing::{self, SecretToken};
use http_stub::{Reply, Stub};
use support::{
    ALL_SCENARIOS, FAULT_SCENARIOS, RunTarget, SimTarget, StagingReport, StagingSim, StagingSummary, StagingTarget, TargetError, select_target,
    skip_arguments, staging_session, utc_date, write_gateways,
};
use url::Url;

/// The scenario files, read at compile time so the skip list is checked against the source
/// rather than against itself.
const SCENARIO_FILES: &[(&str, &str)] = &[
    ("main.rs", include_str!("scenarios/main.rs")),
    ("purchases.rs", include_str!("scenarios/purchases.rs")),
    ("usage.rs", include_str!("scenarios/usage.rs")),
    ("pass.rs", include_str!("scenarios/pass.rs")),
    ("tools.rs", include_str!("scenarios/tools.rs")),
    ("outages.rs", include_str!("scenarios/outages.rs")),
    ("local.rs", include_str!("scenarios/local.rs")),
    ("identity.rs", include_str!("scenarios/identity.rs")),
];

/// Every `#[tokio::test]` in `source`, as its name and the source of its body.
fn scenario_tests(source: &str) -> Vec<(String, String)> {
    let mut tests = Vec::new();
    let mut rest = source;
    while let Some(attribute) = rest.find("#[tokio::test]") {
        let after = &rest[attribute + "#[tokio::test]".len()..];
        let Some(signature) = after.find("async fn ") else { break };
        let after_signature = &after[signature + "async fn ".len()..];
        let Some(paren) = after_signature.find('(') else { break };
        let name = after_signature[..paren].trim().to_owned();
        let next = after_signature.find("#[tokio::test]").unwrap_or(after_signature.len());
        tests.push((name, after_signature[..next].to_owned()));
        rest = &after_signature[next..];
    }
    tests
}

fn staging_target_for_test() -> StagingTarget {
    match select_target(Some("https://staging.buddy.app"), Some("staging-token")).expect("the pair selects staging") {
        RunTarget::Staging(target) => target,
        RunTarget::Sim => panic!("the pair must select staging"),
    }
}

#[test]
fn the_staging_target_is_selected_only_by_the_pair() {
    assert_eq!(select_target(None, None), Ok(RunTarget::Sim), "no variables is the in-process sim");
    let target = staging_target_for_test();
    assert_eq!(target.base_url.as_str(), "https://staging.buddy.app/", "the base url is a root");
    assert_eq!(target.token.expose(), "staging-token", "the token is the session");
}

#[test]
fn a_half_configured_staging_run_is_an_error_not_a_sim_run() {
    assert_eq!(select_target(None, Some("staging-token")), Err(TargetError::TokenWithoutBaseUrl));
    assert_eq!(select_target(Some("https://staging.buddy.app"), None), Err(TargetError::MissingToken));
}

#[test]
fn an_empty_staging_value_is_not_a_target() {
    assert_eq!(select_target(Some("   "), Some("staging-token")), Err(TargetError::EmptyBaseUrl));
    assert_eq!(select_target(Some("https://staging.buddy.app"), Some("  ")), Err(TargetError::EmptyToken));
    assert_eq!(select_target(None, Some("")), Err(TargetError::EmptyToken));
}

#[test]
fn a_placeholder_or_insecure_staging_url_is_not_a_target() {
    for text in [
        "https://example.com",
        "https://gateway.example.org",
        "https://staging.test",
        "http://staging.buddy.app",
        "not-a-url",
        "ftp://staging.buddy.app",
        "https://user:pass@staging.buddy.app",
        "https://staging.buddy.app/?query=1",
    ] {
        assert_eq!(select_target(Some(text), Some("staging-token")), Err(TargetError::InvalidBaseUrl), "{text} is not a target");
    }
    for text in ["https://staging.buddy.app", "https://staging.buddy.app/api", "http://127.0.0.1:8080", "http://localhost:8080"] {
        assert!(select_target(Some(text), Some("staging-token")).is_ok(), "{text} is a target");
    }
    let prefixed = match select_target(Some("https://staging.buddy.app/api"), Some("staging-token")).expect("a path prefix") {
        RunTarget::Staging(target) => target,
        RunTarget::Sim => panic!("a prefixed https url selects staging"),
    };
    assert_eq!(prefixed.base_url.as_str(), "https://staging.buddy.app/api/", "the prefix keeps its slash");
}

#[test]
fn the_run_date_is_the_utc_day() {
    assert_eq!(utc_date(0), "1970-01-01");
    assert_eq!(utc_date(1_700_000_000), "2023-11-14");
    assert_eq!(utc_date(1_709_164_800), "2024-02-29", "a leap day");
}

#[test]
fn the_skip_list_is_exactly_the_fault_scenarios() {
    let mut all = Vec::new();
    let mut faults = Vec::new();
    for (file, source) in SCENARIO_FILES {
        let tests = scenario_tests(source);
        assert!(!tests.is_empty(), "{file} holds scenarios");
        for (name, body) in tests {
            if body.contains("set_fault(") {
                faults.push(name.clone());
            }
            all.push(name);
        }
    }
    all.sort();
    faults.sort();
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let faults: Vec<&str> = faults.iter().map(String::as_str).collect();
    assert_eq!(ALL_SCENARIOS, all.as_slice(), "every scenario is named once");
    assert_eq!(FAULT_SCENARIOS, faults.as_slice(), "the staging skip list is exactly the scenarios that inject a Fault");
}

#[test]
fn a_staging_run_reports_its_target_date_and_skips() {
    let summary = StagingSummary::new(&staging_target_for_test(), "2026-12-13".to_owned());
    assert_eq!(summary.skipped, FAULT_SCENARIOS.to_vec(), "every fault scenario is skipped");
    assert_eq!(summary.executed.len() + summary.skipped.len(), ALL_SCENARIOS.len(), "every scenario is either executed or skipped");
    for skipped in &summary.skipped {
        assert!(!summary.executed.contains(skipped), "{skipped} is skipped, so it is not counted as executed or passed");
    }
    let text = summary.text();
    assert!(text.contains("https://staging.buddy.app/"), "the summary names the base url: {text}");
    assert!(text.contains("2026-12-13 (UTC)"), "the summary names the date: {text}");
    assert!(text.contains("not counted as passed"), "the summary says the skips are not passes: {text}");
    for skipped in &summary.skipped {
        assert!(text.contains(skipped), "the skip list names {skipped}: {text}");
    }
}

#[test]
fn the_skip_arguments_filter_every_fault_scenario_by_name() {
    let arguments = skip_arguments();
    assert_eq!(arguments.len(), FAULT_SCENARIOS.len() * 2, "one --skip flag per fault scenario");
    for (index, name) in FAULT_SCENARIOS.iter().enumerate() {
        assert_eq!(arguments[index * 2], "--skip");
        assert_eq!(&arguments[index * 2 + 1], name);
    }
}

#[tokio::test]
async fn the_staging_session_comes_from_the_token_and_userinfo() {
    let stub = Stub::start(vec![Reply::json(200, r#"{"sub":"account-staging-7","name":"scenario"}"#)]).await;
    let target = StagingTarget {
        base_url: Url::parse(&format!("{}/", stub.base)).expect("the stub url"),
        token: SecretToken::new("staging-token").expect("a token"),
    };
    let session = staging_session(&target).await;
    assert_eq!(session.account_id, "account-staging-7", "the account comes from the userinfo subject");
    assert_eq!(session.token.expose(), "staging-token");
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("GET", "/id/userinfo"));
    assert_eq!(requests[0].header("authorization"), Some("Bearer staging-token"));
}

#[tokio::test]
async fn the_staging_control_client_sends_its_command_with_the_token() {
    let stub = Stub::start(vec![Reply::json(204, "")]).await;
    let sim = SimTarget::Staging(StagingSim::new(
        Url::parse(&format!("{}/", stub.base)).expect("the stub url"),
        SecretToken::new("staging-token").expect("a token"),
    ));
    sim.control().pay("cs_1").await.expect("the command is delivered");
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("POST", "/sim/control"));
    assert_eq!(requests[0].header("authorization"), Some("Bearer staging-token"));
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("the command is JSON");
    assert_eq!(body, serde_json::json!({"command": "pay", "session_id": "cs_1"}));
}

#[tokio::test]
async fn a_fault_command_is_refused_without_reaching_staging() {
    let stub = Stub::start(vec![]).await;
    let sim = SimTarget::Staging(StagingSim::new(
        Url::parse(&format!("{}/", stub.base)).expect("the stub url"),
        SecretToken::new("staging-token").expect("a token"),
    ));
    let error = sim.control().set_fault(Fault::ClockOffset(60)).await.expect_err("the staging server has no fault control");
    assert!(error.to_string().contains("staging"), "{error} names the staging boundary");
    assert!(stub.requests().is_empty(), "nothing was sent to staging");
}

#[test]
fn the_staging_operator_report_carries_counts_and_violations() {
    let report = StagingReport::from_json(&serde_json::json!({
        "requests_served": 7,
        "violations": [{"invariant": "SRV-4", "detail": "event evt_1 was recorded twice"}]
    }));
    assert_eq!(report.requests_served, 7);
    assert_eq!(report.violations, [Violation::new("SRV-4", "event evt_1 was recorded twice")]);
}

#[test]
fn staging_gateways_point_at_the_staging_base() {
    let dir = support::TempDir::new("staging-gateways");
    let paths = testing::paths_in(&dir.0).expect("the scenario paths");
    let sim = SimTarget::Staging(StagingSim::new(staging_target_for_test().base_url, SecretToken::new("staging-token").expect("a token")));
    write_gateways(&paths, &sim);
    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(paths.settings_file()).expect("the settings file")).expect("the settings are JSON");
    assert_eq!(file["model_gateway"]["base_url"], "https://staging.buddy.app/models/v1");
    assert_eq!(file["payment_gateway"]["base_url"], "https://staging.buddy.app/pay");
    assert_eq!(file["identity"]["issuer"], "https://staging.buddy.app/id", "the sign-in service joins the base without doubling its slash");
    assert_eq!(file["identity"]["client_id"], gateway_sim::SIM_CLIENT_ID);
}
