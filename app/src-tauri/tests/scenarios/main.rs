//! The scenario suite: the app driven end to end against the in-process sim (D-020).
//!
//! Each file owns its SC- ids (verification.md): `purchases` SC-01 to SC-17, `usage` SC-20 to
//! SC-29, `pass` SC-30 to SC-34, `tools` SC-40 to SC-44, `identity` SC-50 to SC-53 and SC-62,
//! `outages` SC-60, SC-61 and SC-63 to SC-66, `local` SC-70 to SC-72. `support` is the one
//! place the sim, the stub local runtime, `gateways.json` and the app's `AppState` are set up.
//!
//! Every scenario that runs against the sim asserts `check_invariants()` is empty. SC-72 is
//! the one exception to "at the end": it stops the mock mid-answer, so it asserts clean just
//! before the drop; a dropped sim can no longer report.

mod identity;
mod local;
mod outages;
mod pass;
mod purchases;
mod support;
mod tools;
mod usage;

use golden_retriever_lib::testing;
use http_stub::{Reply, Stub};
use std::sync::Arc;

/// The T3.1 seam proof: the state is built from folders, clients and a clock alone, with no
/// Tauri handle and no window anywhere.
#[tokio::test]
async fn the_app_runs_without_tauri() {
    let runtime = Stub::start(vec![Reply::json(
        200,
        r#"{"models":[
            {"name":"llama3.2:3b","size":2019393189,
             "details":{"family":"llama","parameter_size":"3.2B","quantization_level":"Q4_K_M"}},
            {"name":"gpt-oss:120b-cloud","size":0,"remote_host":"cloud.example"}
        ]}"#,
    )])
    .await;
    let dir = support::TempDir::new("seam");
    let clock = Arc::new(testing::FakeClock::new(1_700_000_000, 0.0));

    let state = testing::state_with(testing::paths_in(&dir.0).unwrap(), None, testing::ai_at(&runtime.base), clock.clone()).unwrap();

    let models = state.ai.local().models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].name, "llama3.2:3b");
    assert!(!models[0].remote, "an installed model is local and free");
    assert_eq!(models[0].family.as_deref(), Some("llama"));
    assert!(models[1].remote, "a listed cloud model is not on the free route");
    let requests = runtime.requests();
    assert_eq!(requests.len(), 1, "the list came from the stub runtime");
    assert_eq!((requests[0].method.as_str(), requests[0].path.as_str()), ("GET", "/api/tags"));

    // The app's clock is the test's clock: nothing here waits on real elapsed time.
    assert_eq!(state.now_unix(), 1_700_000_000);
    assert_eq!(state.mono(), 0.0);
    clock.advance(42.0);
    assert_eq!(state.now_unix(), 1_700_000_042, "the wall clock follows the fake clock");
    assert_eq!(state.mono(), 42.0, "monotonic time follows the fake clock");
}
