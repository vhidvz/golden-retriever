//! A test-only, in-process simulator of the shared server's gateways.
//!
//! The sim is the mock the scenario suite runs against (D-020): it speaks the model and
//! payment gateway contracts and the identity service, keeps its own wallet ledger, and
//! injects faults through `POST /sim/control`. It never ships, holds no real secret and
//! shares no code with the real services.
//!
//! The route implementations are added on top of this core. It mounts their prefixes
//! (`/id`, `/models/v1`, `/pay`), serves the control endpoint, and owns the state, the
//! ledger and the invariant checker.

mod control;
mod identity;
mod ledger;
mod models;
mod payments;
mod processor;
mod state;
mod upstream;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::post;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

pub use control::{Control, ControlCommand, ControlError};
pub use identity::{SIM_ACCOUNT_ID, SIM_BUDDY_ID, SIM_CLIENT_ID};
pub use ledger::{CauseType, EntryKind, JournalEntry, JournalLine, Ledger, LedgerError, Posting, Violation, Wallet, WalletStatus, WalletTransaction};
pub use state::{Fault, RequestCounter, Route, ServerSettings, SimConfig, SimModel, SimPlan};

use crate::state::SimState;

/// A running sim. Dropping it stops the server.
pub struct Sim {
    base_url: Url,
    control: Control,
    state: Arc<SimState>,
    server: JoinHandle<()>,
}

impl Sim {
    /// Starts the sim on a free loopback port.
    pub async fn start(config: SimConfig) -> Sim {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the sim to a free loopback port");
        let address = listener.local_addr().expect("read the sim's loopback address");
        let base_url = Url::parse(&format!("http://{address}")).expect("the sim's base url is valid");
        let state = Arc::new(SimState::new(config, base_url.clone()));
        let router = router(Arc::clone(&state));
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve the sim");
        });
        let endpoint = Url::parse(&format!("http://{address}/sim/control")).expect("the sim's control url is valid");
        Sim { base_url, control: Control::new(endpoint), state, server }
    }

    /// The sim's root. Identity is nested at `/id`, models at `/models/v1`, payments at `/pay`.
    pub fn base_url(&self) -> Url {
        self.base_url.clone()
    }

    pub fn control(&self) -> Control {
        self.control.clone()
    }

    /// The number of HTTP requests the sim has answered, control requests included.
    pub fn requests_served(&self) -> u64 {
        self.state.requests_served()
    }

    /// The same counter as a handle that outlives the `Sim` (SC-72).
    pub fn request_counter(&self) -> RequestCounter {
        RequestCounter::new(Arc::clone(&self.state))
    }

    /// The state the route implementations and the crate's unit tests share. Not part of the
    /// public surface: a scenario drives the sim over HTTP. The later route tasks call it.
    #[allow(dead_code)]
    pub(crate) fn state(&self) -> &Arc<SimState> {
        &self.state
    }

    /// Every invariant the sim can check. A scenario asserts this is empty. The checker covers
    /// SRV-1 to SRV-6, SRV-8, SRV-10, SRV-11 and SRV-25, plus the identity code and
    /// token-family invariants. Of the rest, SRV-7 (route-switch independence) is scenario-only
    /// (SC-65 and SC-66), SRV-9 (no upstream key, rate or margin leaves the server) has no check
    /// here, and SRV-12 to SRV-24 are not checked here; some are asserted by their scenarios.
    pub fn check_invariants(&self) -> Vec<Violation> {
        self.state.check_invariants()
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        // A connection already being served is a detached task; tell every stream to close its
        // body, then stop accepting new ones.
        self.state.begin_shutdown();
        self.server.abort();
    }
}

fn router(state: Arc<SimState>) -> Router {
    Router::new()
        .route("/sim/control", post(control::handle))
        // The route prefixes are mounted here so the implementations nest their routers
        // instead of changing this one. Identity, the model gateway and payments serve their
        // own routes.
        .nest("/id", identity::router())
        .nest("/models/v1", models::router())
        .nest("/pay", payments::router())
        .fallback(not_implemented)
        .layer(middleware::from_fn_with_state(Arc::clone(&state), count_request))
        .with_state(state)
}

async fn count_request(State(state): State<Arc<SimState>>, request: Request, next: Next) -> Response {
    state.request_served();
    next.run(request).await
}

async fn not_implemented() -> StatusCode {
    StatusCode::NOT_FOUND
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_control_endpoint_stores_faults_and_counts_requests() {
        let sim = Sim::start(SimConfig::default()).await;
        assert_eq!(sim.base_url().path(), "/");
        let before = sim.requests_served();

        sim.control().set_fault(Fault::ClockOffset(60)).await.expect("set the clock fault");
        assert_eq!(sim.requests_served(), before + 1, "the control request is counted");
        assert_eq!(sim.state.faults(), vec![Fault::ClockOffset(60)], "the fault is stored");

        sim.control().clear_faults().await.expect("clear the faults");
        assert!(sim.state.faults().is_empty(), "clearing removes every fault");
        assert_eq!(sim.requests_served(), before + 2);
        assert!(sim.check_invariants().is_empty());
    }

    #[tokio::test]
    async fn the_request_counter_outlives_the_sim() {
        let sim = Sim::start(SimConfig::default()).await;
        let counter = sim.request_counter();
        sim.control().set_fault(Fault::ClockOffset(1)).await.expect("one control request");
        let served = counter.served();
        assert_eq!(served, sim.requests_served(), "the handle reads the same counter");
        drop(sim);
        assert_eq!(counter.served(), served, "the handle still reports after the sim is gone");
    }

    #[tokio::test]
    async fn the_route_prefixes_are_mounted_and_each_answers_its_own_task() {
        let sim = Sim::start(SimConfig::default()).await;
        let http = control::loopback_client();
        let before = sim.requests_served();
        let identity =
            http.get(sim.base_url().join("id/.well-known/openid-configuration").expect("a valid sim path")).send().await.expect("reach the sim");
        assert_eq!(identity.status(), reqwest::StatusCode::OK, "identity serves its discovery document");
        let payments = http.get(sim.base_url().join("pay/v1/prices").expect("a valid sim path")).send().await.expect("reach the sim");
        assert_eq!(payments.status(), reqwest::StatusCode::UNAUTHORIZED, "the price list needs the account's credential");
        let models = http.get(sim.base_url().join("models/v1/models").expect("a valid sim path")).send().await.expect("reach the sim");
        assert_eq!(models.status(), reqwest::StatusCode::OK, "the model list is served and may be read anonymously");
        assert_eq!(sim.requests_served(), before + 3, "every request is counted, not only the control endpoint");
        assert!(sim.check_invariants().is_empty());
    }
}
