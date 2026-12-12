//! SC-40 to SC-44: the tool loop, against the sim and the stub local runtime.

use crate::support::{self, Fixture, assert_clean};
use gateway_sim::Fault;
use golden_retriever_lib::testing;
use http_stub::{Reply, Stub};
use std::sync::Arc;

fn cancel() -> Arc<tokio::sync::Notify> {
    Arc::new(tokio::sync::Notify::new())
}

/// Runs one metered tool-enabled turn and returns its events.
async fn run_tools(state: &testing::AppState, model: &str, request_id: &str) -> support::Events {
    let events = support::Events::default();
    support::drive(state, support::turn(request_id, testing::Route::Metered, model, "hi", true), &events, cancel()).await;
    events
}

/// One chat round that asks for a tool, in the base protocol's SSE shape.
fn tool_round(name: &str, arguments: &str) -> Reply {
    let chunk = serde_json::json!({
        "id": "gen-tool",
        "choices": [{"delta": {"tool_calls": [{
            "index": 0,
            "id": "call_1",
            "type": "function",
            "function": {"name": name, "arguments": arguments},
        }]}}],
    });
    let finish = serde_json::json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]});
    let usage = serde_json::json!({"choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 2, "cost": 0.000005}});
    let body = format!("data: {chunk}\n\ndata: {finish}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
    Reply::stream("text/event-stream", &[body.as_str()])
}

/// One chat round with a plain answer.
fn text_round() -> Reply {
    Reply::stream(
        "text/event-stream",
        &["data: {\"choices\":[{\"delta\":{\"content\":\"He is fine.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"],
    )
}

// SC-40: one whole tool call in one chunk runs once; the tool result goes back and the final
// answer streams, leaving two usage records.
#[tokio::test]
async fn sc_40_a_remote_tool_call_runs_once_and_the_answer_follows() {
    let fixture = Fixture::start("sc40", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;

    let before = fixture.sim.requests_served();
    let events = run_tools(&state, support::METERED_MODEL, "sc40").await;
    assert_eq!(events.tool_uses(), ["buddy_state"], "the tool ran once");
    assert!(events.finished(), "{:?}", events.all());
    assert!(!events.deltas().is_empty(), "the final answer streamed");
    assert_eq!(fixture.sim.requests_served() - before, 4, "two chat rounds plus the turn's balance refresh");

    let records = support::records(&state);
    assert_eq!(records.len(), 2, "two usage records, one per round");
    assert_eq!(records.iter().filter(|record| record.round == 0).count(), 1);
    assert_eq!(records.iter().filter(|record| record.round == 1).count(), 1);
    assert!(records.iter().all(|record| record.request_state == testing::RequestState::Completed));
    assert_clean(&fixture.sim);
}

// SC-41: the tool call's arguments arrive split over five chunks; they are joined and the call
// runs once, then the answer follows.
#[tokio::test]
async fn sc_41_a_fragmented_tool_call_is_reassembled() {
    let fixture = Fixture::start("sc41", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().set_fault(Fault::FragmentToolCalls(5)).await.expect("fragment the arguments");

    let events = run_tools(&state, support::METERED_MODEL, "sc41").await;
    assert_eq!(events.tool_uses(), ["buddy_state"], "the fragments joined into one valid call");
    assert!(events.finished(), "{:?}", events.all());
    let records = support::records(&state);
    assert_eq!(records.len(), 2, "the fragmented round and the answer round");
    assert!(records.iter().all(|record| record.request_state == testing::RequestState::Completed));
    assert_clean(&fixture.sim);
}

// SC-42: a local runtime's tool call carries no id and its arguments as an object; the app
// synthesizes `local-1` and `local-2`, runs both, and sends the results back by tool name.
#[tokio::test]
async fn sc_42_a_local_tool_call_gets_a_synthesized_id() {
    let fixture = Fixture::start("sc42", support::sim_config()).await;
    let tool_calls = "{\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[\
        {\"function\":{\"name\":\"buddy_state\",\"arguments\":{}}},\
        {\"function\":{\"name\":\"buddy_state\",\"arguments\":{}}}]},\"done\":false}\n\
        {\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"tool_calls\",\"prompt_eval_count\":4,\"eval_count\":2}\n";
    let runtime = Stub::start(vec![
        Reply::json(200, r#"{"capabilities":["tools"]}"#),
        Reply::stream("application/x-ndjson", &[tool_calls]),
        Reply::stream(
            "application/x-ndjson",
            &["{\"message\":{\"role\":\"assistant\",\"content\":\"He is fine.\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":9,\"eval_count\":3}\n"],
        ),
    ])
    .await;
    let state = fixture.state_with_local(&runtime.base);

    let events = support::Events::default();
    support::drive(&state, support::turn("sc42", testing::Route::Local, "gemma4:e4b", "hi", true), &events, cancel()).await;
    assert_eq!(events.tool_uses(), ["buddy_state", "buddy_state"], "both calls ran");
    assert!(events.finished(), "{:?}", events.all());

    let requests = runtime.requests();
    assert_eq!(requests.len(), 3, "capabilities, the tool round and the answer round");
    let second = requests[2].body_text();
    let body: serde_json::Value = serde_json::from_str(&second).expect("the second request body");
    let messages = body["messages"].as_array().expect("the conversation");
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant" && message.get("tool_calls").is_some())
        .expect("the assistant message keeps its calls");
    let names: Vec<&str> = assistant["tool_calls"].as_array().unwrap().iter().filter_map(|call| call["function"]["name"].as_str()).collect();
    assert_eq!(names, ["buddy_state", "buddy_state"], "both calls go back to the runtime in the local shape");
    let results: Vec<&serde_json::Value> = messages.iter().filter(|message| message["role"] == "tool").collect();
    assert_eq!(results.len(), 2, "one result per call; the two synthesized ids kept them apart");
    assert!(results.iter().all(|message| message["tool_name"] == "buddy_state"), "the results carry the tool name, not an id");
    assert_eq!(events.deltas(), ["He is fine."], "the final answer streams");
    assert_clean(&fixture.sim);
}

// SC-43: the model never stops calling tools; after four tool rounds the request forbids
// tools, the person sees an answer, and there are at most five usage records.
#[tokio::test]
async fn sc_43_the_last_round_forbids_tools_and_answers() {
    let fixture = Fixture::start("sc43", support::sim_config()).await;
    let state = fixture.state();
    support::top_up(&state, &fixture.sim, &fixture.opener, 500).await;
    fixture.sim.control().always_call_tools(true).await.expect("a model that never stops calling tools");

    let before = fixture.sim.requests_served();
    let events = run_tools(&state, support::METERED_MODEL, "sc43").await;
    assert_eq!(events.tool_uses().len(), 4, "four tool rounds ran");
    assert!(events.finished(), "the person sees an answer: {:?}", events.all());
    assert!(!events.deltas().is_empty(), "the answer streamed");
    assert_eq!(fixture.sim.requests_served() - before, 7, "four tool rounds, the answer round and the balance refresh");

    let records = support::records(&state);
    assert_eq!(records.len(), 5, "at most five usage records");
    let mut rounds: Vec<u32> = records.iter().map(|record| record.round).collect();
    rounds.sort_unstable();
    assert_eq!(rounds, [0, 1, 2, 3, 4], "one record per round, the last one without tools");
    assert!(records.iter().all(|record| record.request_state == testing::RequestState::Completed));
    assert_clean(&fixture.sim);
}

// SC-44: bad tool calls become error results sent back to the model, never a crash. The
// handler timeout, the oversized result and stop-during-a-tool cases are P1 unit tests: the
// app's one tool answers instantly with a small result, so they cannot be produced here.
#[tokio::test]
async fn sc_44_bad_tool_calls_become_error_results() {
    let fixture = Fixture::start("sc44", support::sim_config()).await;
    // Each turn is two chat rounds plus the two entitlement reads the turn's end triggers.
    let runtime = Stub::start(vec![
        tool_round("not_a_tool", "{}"),
        text_round(),
        support::refresh_reply(),
        support::refresh_reply(),
        tool_round("buddy_state", "{"),
        text_round(),
        support::refresh_reply(),
        support::refresh_reply(),
    ])
    .await;
    support::write_model_gateway(&fixture.paths, &runtime.base);
    let state = fixture.state();

    let events = support::Events::default();
    support::drive(&state, support::turn("sc44-unknown", testing::Route::Metered, support::METERED_MODEL, "hi", true), &events, cancel()).await;
    assert!(events.finished(), "an unknown tool does not crash the turn: {:?}", events.all());
    assert!(events.tool_uses().is_empty(), "no handler ran");

    let events = support::Events::default();
    support::drive(&state, support::turn("sc44-invalid", testing::Route::Metered, support::METERED_MODEL, "hi", true), &events, cancel()).await;
    assert!(events.finished(), "invalid arguments do not crash the turn: {:?}", events.all());
    assert!(events.tool_uses().is_empty());

    let requests = runtime.requests();
    assert_eq!(requests.len(), 8, "two chat rounds and two entitlement reads per turn");
    let unknown = requests[1].body_text();
    assert!(unknown.contains("\"role\":\"tool\"") && unknown.contains("unknown_tool"), "the unknown call's error returned to the model: {unknown}");
    let invalid = requests[5].body_text();
    assert!(
        invalid.contains("\"role\":\"tool\"") && invalid.contains("invalid_arguments"),
        "the bad arguments' error returned to the model: {invalid}"
    );
    assert_clean(&fixture.sim);
}
