//! The typed control client and the HTTP endpoint that receives its commands.
//!
//! Scenarios change the sim only through `POST /sim/control`: they never edit its state from
//! inside. Later tasks add their own commands (processor page actions, token lifetimes,
//! reconciliation) to [`ControlCommand`].

use std::sync::Arc;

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
    Fault { fault: Fault },
    ClearFaults,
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
        Control { endpoint, client: reqwest::Client::new() }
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
}

pub(crate) async fn handle(State(state): State<Arc<SimState>>, Json(command): Json<ControlCommand>) -> StatusCode {
    match command {
        ControlCommand::Fault { fault } => state.add_fault(fault),
        ControlCommand::ClearFaults => state.clear_faults(),
    }
    StatusCode::NO_CONTENT
}
