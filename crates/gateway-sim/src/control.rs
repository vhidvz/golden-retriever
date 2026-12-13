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
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::payments::{reconcile, run_control, sign_webhooks_with};
use crate::processor::ProcessorAction;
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
    /// Answer the next webhook delivery with 500, as a receiver outage would (SC-07).
    FailNextWebhookDelivery,
    /// Make the next answer's generation record report this charge in micro-dollars, while
    /// the stream and the settlement keep the real amount (SC-28).
    ReportNextGenerationCost {
        micro: i64,
    },
    /// Make every answer that is offered tools ask for one, even after a tool result, as a
    /// model that never stops calling tools would (SC-43), until turned off.
    AlwaysCallTools {
        on: bool,
    },
    /// Report an account's sessions, purchases and idempotency keys, for the scenarios that
    /// assert one session was created under one key (SC-01, SC-61).
    AccountReport {
        account_id: String,
    },
    /// Make the next session reading report this account as its `client_reference_id`, though
    /// the processor's own row keeps the true owner (SC-15).
    ClaimNextSessionOwner {
        account_id: String,
    },
    /// The person pays on the hosted checkout page (an immediate method).
    Pay {
        session_id: String,
    },
    /// The first card is declined; the checkout stays open.
    Decline {
        session_id: String,
    },
    /// The person pays with a delayed method; the checkout completes unpaid.
    PayAsync {
        session_id: String,
    },
    /// The delayed payment settles.
    AsyncSucceed {
        session_id: String,
    },
    /// The delayed payment fails.
    AsyncFail {
        session_id: String,
    },
    /// The checkout lapses unpaid.
    Expire {
        session_id: String,
    },
    /// A refund of an amount in cents, partial or full.
    Refund {
        session_id: String,
        amount_cents: i64,
    },
    /// The processor reports a dispute on the payment.
    Dispute {
        session_id: String,
    },
    /// The dispute's funds are withdrawn.
    DisputeLost {
        session_id: String,
    },
    /// The dispute is won and the withdrawal reinstated.
    DisputeWon {
        session_id: String,
    },
    /// Run the server's reconciliation: deliver held webhooks, settle open usages and
    /// fulfil paid sessions the webhooks missed.
    Reconcile,
    /// Choose the secret the processor signs its webhooks with, to exercise a rotation.
    SignWebhooksWith {
        secret: String,
    },
    /// Set the identity tokens' lifetimes in seconds, for the tokens issued afterwards. A
    /// scenario uses a short access token to exercise one refresh and retry (SC-51).
    SetTokenLifetimes {
        access_secs: i64,
        refresh_secs: i64,
    },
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
    /// The endpoint answered with a success status but a body that is not the command's JSON
    /// answer: an endpoint or contract fault, not a network one.
    #[error("the sim's control answer is not the expected JSON: {detail}")]
    InvalidAnswer { detail: String },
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

    /// Arms the next webhook delivery to be answered 500.
    pub async fn fail_next_webhook_delivery(&self) -> Result<(), ControlError> {
        self.send(ControlCommand::FailNextWebhookDelivery).await
    }

    /// Makes the next answer's generation record report this charge, in micro-dollars.
    pub async fn report_next_generation_cost(&self, micro: i64) -> Result<(), ControlError> {
        self.send(ControlCommand::ReportNextGenerationCost { micro }).await
    }

    /// Makes every tool-offered answer ask for a tool call, even after a tool result.
    pub async fn always_call_tools(&self, on: bool) -> Result<(), ControlError> {
        self.send(ControlCommand::AlwaysCallTools { on }).await
    }

    /// An account's sessions, purchases and idempotency keys, as the sim's books hold them.
    pub async fn account_report(&self, account_id: &str) -> Result<serde_json::Value, ControlError> {
        let response =
            self.client.post(self.endpoint.clone()).json(&ControlCommand::AccountReport { account_id: account_id.to_owned() }).send().await?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ControlError::Refused { status: status.as_u16(), body });
        }
        let bytes = response.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|error| ControlError::InvalidAnswer { detail: error.to_string() })
    }

    /// Makes the next session reading report another account as its owner.
    pub async fn claim_next_session_owner(&self, account_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::ClaimNextSessionOwner { account_id: account_id.to_owned() }).await
    }

    /// The person pays on the hosted page; the signed event is delivered before this returns.
    pub async fn pay(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::Pay { session_id: session_id.to_owned() }).await
    }

    /// The first card is declined; the checkout stays open for another attempt.
    pub async fn decline(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::Decline { session_id: session_id.to_owned() }).await
    }

    /// The person pays with a delayed method; the checkout completes unpaid.
    pub async fn pay_async(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::PayAsync { session_id: session_id.to_owned() }).await
    }

    /// The delayed payment settles.
    pub async fn async_succeed(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::AsyncSucceed { session_id: session_id.to_owned() }).await
    }

    /// The delayed payment fails.
    pub async fn async_fail(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::AsyncFail { session_id: session_id.to_owned() }).await
    }

    /// The checkout lapses unpaid.
    pub async fn expire(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::Expire { session_id: session_id.to_owned() }).await
    }

    /// Refunds an amount in cents, partial or full.
    pub async fn refund(&self, session_id: &str, amount_cents: i64) -> Result<(), ControlError> {
        self.send(ControlCommand::Refund { session_id: session_id.to_owned(), amount_cents }).await
    }

    /// The processor reports a dispute; opening changes nothing financially.
    pub async fn dispute(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::Dispute { session_id: session_id.to_owned() }).await
    }

    /// The dispute is lost; its funds are withdrawn.
    pub async fn dispute_lost(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::DisputeLost { session_id: session_id.to_owned() }).await
    }

    /// The dispute is won; the withdrawal is reinstated.
    pub async fn dispute_won(&self, session_id: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::DisputeWon { session_id: session_id.to_owned() }).await
    }

    /// Runs the server's reconciliation.
    pub async fn reconcile(&self) -> Result<(), ControlError> {
        self.send(ControlCommand::Reconcile).await
    }

    /// Chooses the secret the processor signs its webhooks with (a rotation).
    pub async fn sign_webhooks_with(&self, secret: &str) -> Result<(), ControlError> {
        self.send(ControlCommand::SignWebhooksWith { secret: secret.to_owned() }).await
    }

    /// Sets the identity access and refresh token lifetimes, in seconds, for tokens issued
    /// afterwards.
    pub async fn set_token_lifetimes(&self, access_secs: i64, refresh_secs: i64) -> Result<(), ControlError> {
        self.send(ControlCommand::SetTokenLifetimes { access_secs, refresh_secs }).await
    }
}

/// The client the sim's own calls use. The sim listens on loopback by construction, so neither
/// an OS proxy nor `HTTP_PROXY`/`ALL_PROXY` may see its traffic; a system proxy cannot reach
/// the test's ephemeral port and would make every scenario fail on a proxied machine.
pub(crate) fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).build().expect("build the sim's loopback HTTP client")
}

pub(crate) async fn handle(State(state): State<Arc<SimState>>, Json(command): Json<ControlCommand>) -> Response {
    match command {
        ControlCommand::Fault { fault } => state.add_fault(fault),
        ControlCommand::ClearFaults => state.clear_faults(),
        ControlCommand::FailNextAnswer => state.fail_next_answer(),
        ControlCommand::FailNextWebhookDelivery => state.fail_next_webhook_delivery(),
        ControlCommand::ReportNextGenerationCost { micro } => {
            if micro < 0 {
                return StatusCode::BAD_REQUEST.into_response();
            }
            state.set_next_reported_generation_cost(micro);
        }
        ControlCommand::AlwaysCallTools { on } => state.set_always_call_tools(on),
        ControlCommand::AccountReport { account_id } => {
            return Json(json!({"data": state.account_report(&account_id)})).into_response();
        }
        ControlCommand::ClaimNextSessionOwner { account_id } => state.claim_next_session_owner(account_id),
        ControlCommand::Pay { session_id } => return control_status(run_control(&state, ProcessorAction::Pay(session_id)).await),
        ControlCommand::Decline { session_id } => return control_status(run_control(&state, ProcessorAction::Decline(session_id)).await),
        ControlCommand::PayAsync { session_id } => return control_status(run_control(&state, ProcessorAction::PayAsync(session_id)).await),
        ControlCommand::AsyncSucceed { session_id } => return control_status(run_control(&state, ProcessorAction::AsyncSucceed(session_id)).await),
        ControlCommand::AsyncFail { session_id } => return control_status(run_control(&state, ProcessorAction::AsyncFail(session_id)).await),
        ControlCommand::Expire { session_id } => return control_status(run_control(&state, ProcessorAction::Expire(session_id)).await),
        ControlCommand::Refund { session_id, amount_cents } => {
            return control_status(run_control(&state, ProcessorAction::Refund { session_id, amount_cents }).await);
        }
        ControlCommand::Dispute { session_id } => return control_status(run_control(&state, ProcessorAction::Dispute(session_id)).await),
        ControlCommand::DisputeLost { session_id } => return control_status(run_control(&state, ProcessorAction::DisputeLost(session_id)).await),
        ControlCommand::DisputeWon { session_id } => return control_status(run_control(&state, ProcessorAction::DisputeWon(session_id)).await),
        ControlCommand::Reconcile => reconcile(&state).await,
        ControlCommand::SignWebhooksWith { secret } => sign_webhooks_with(&state, secret),
        ControlCommand::SetTokenLifetimes { access_secs, refresh_secs } => {
            if access_secs < 0 || refresh_secs < 0 {
                return StatusCode::BAD_REQUEST.into_response();
            }
            state.set_token_lifetimes(access_secs, refresh_secs);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

fn control_status(result: Result<(), StatusCode>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(status) => status.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A control endpoint that answers 200 with a body that is not JSON is a protocol fault:
    /// reported as unreachable, it would send a reader looking at the network instead.
    #[tokio::test]
    async fn an_unreadable_success_answer_is_a_protocol_error_not_an_unreachable_one() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind a fake control endpoint");
        let address = listener.local_addr().expect("the fake endpoint's address");
        let app = axum::Router::new().route("/sim/control", axum::routing::post(|| async { "not json" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve the fake endpoint") });
        let endpoint = Url::parse(&format!("http://{address}/sim/control")).expect("a valid fake control url");

        let error = Control::new(endpoint).account_report("acct").await.expect_err("a body that is not JSON is an error");

        assert!(matches!(error, ControlError::InvalidAnswer { .. }), "a protocol error, not an unreachable endpoint: {error:?}");
        server.abort();
    }
}
