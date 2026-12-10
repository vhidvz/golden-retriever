//! The scenario seam: the app driven end to end with no Tauri handle and no window (D-020).
//!
//! Every scenario in this directory builds its `AppState` through [`testing`], points the local
//! runtime at a stub, and moves time by hand. This first test proves that seam exists: the
//! state is built from folders and clients alone, its clock is the test's own, and the local
//! model list comes from a scripted runtime, all without a window or a Tauri application.

use golden_retriever_lib::testing::{self, FakeClock};
use http_stub::{Reply, Stub};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// A unique directory under the system temp dir, removed when the test ends.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> TempDir {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("gr-scenario-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `GET /api/tags` as the local runtime answers it: one installed model and one cloud entry.
const LOCAL_TAGS: &str = r#"{"models":[
    {"name":"llama3.2:3b","size":2019393189,
     "details":{"family":"llama","parameter_size":"3.2B","quantization_level":"Q4_K_M"}},
    {"name":"gpt-oss:120b-cloud","size":0,"remote_host":"cloud.example"}
]}"#;

#[tokio::test]
async fn the_app_runs_without_tauri() {
    let runtime = Stub::start(vec![Reply::json(200, LOCAL_TAGS)]).await;
    let dir = TempDir::new();
    let clock = Arc::new(FakeClock::new(1_700_000_000, 0.0));

    // No Tauri handle exists in this test: the state is built from folders, the stub runtime
    // and the test's clock (D-020).
    let state = testing::state_with(testing::paths_in(&dir.0).unwrap(), None, testing::ai_at(&runtime.base), clock.clone()).unwrap();

    let models = state.ai.local.models().await.unwrap();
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
