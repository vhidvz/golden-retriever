//! The typed control client and the HTTP endpoint that receives its commands.
//!
//! Scenarios change the sim only through `POST /sim/control`: they never edit its state from
//! inside. Later tasks add their own commands (processor page actions, token lifetimes,
//! reconciliation) to [`ControlCommand`].

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::state::{Fault, SimState};

/// One command sent to the sim's control endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlCommand {
    Fault {
        fault: Fault,
    },
    ClearFaults,
    /// Fail the next chat answer after its reservation and before its first frame, so the
    /// hold is released and nothing is charged (the design's step 12 pre-stream failure).
    FailNextAnswer,
}

/// A typed client for `POST /sim/control`.
#[derive(Clone, Debug)]
pub struct Control {
    endpoint: Url,
    client: reqwest::Client,
}

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("the sim control endpoint could not be reached: {0}")]
    Unreachable(#[from] reqwest::Error),
    #[error("the sim refused the control command with status {status}: {body}")]
    Refused { status: u16, body: String },
}

impl Control {
    pub(crate) fn new(endpoint: Url) -> Control {
        Control { endpoint, client: loopback_client() }
    }

    pub async fn send(&self, command: ControlCommand) -> Result<(), ControlError> {
        let response = self.client.post(self.endpoint.clone()).json(&command).send().await?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            let body = response.text().await.unwrap_or_default();
            Err(ControlError::Refused { status: status.as_u16(), body })
        }
    }

    pub async fn set_fault(&self, fault: Fault) -> Result<(), ControlError> {
        self.send(ControlCommand::Fault { fault }).await
    }

    pub async fn clear_faults(&self) -> Result<(), ControlError> {
        self.send(ControlCommand::ClearFaults).await
    }

    /// Arms the next answer's pre-stream upstream failure.
    pub async fn fail_next_answer(&self) -> Result<(), ControlError> {
        self.send(ControlCommand::FailNextAnswer).await
    }
}

/// The client the sim's own calls use. The sim listens on loopback by construction, so neither
/// an OS proxy nor `HTTP_PROXY`/`ALL_PROXY` may see its traffic; a system proxy cannot reach
/// the test's ephemeral port and would make every scenario fail on a proxied machine.
pub(crate) fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).build().expect("build the sim's loopback HTTP client")
}

pub(crate) async fn handle(State(state): State<Arc<SimState>>, Json(command): Json<ControlCommand>) -> StatusCode {
    match command {
        ControlCommand::Fault { fault } => state.add_fault(fault),
        ControlCommand::ClearFaults => state.clear_faults(),
        ControlCommand::FailNextAnswer => state.fail_next_answer(),
    }
    StatusCode::NO_CONTENT
}
