//! Against the real local runtime on this computer. Ignored by default, since CI has none:
//!
//! ```text
//! cargo test -p buddy-ai --test live_local -- --ignored --nocapture
//! ```
//!
//! `BUDDY_LIVE_MODEL` picks the model; otherwise the first truly local one is used (cloud
//! models the runtime lists are skipped: they are not free and not on the local route).

use buddy_ai::{LocalRuntime, ModelEvent, local::DEFAULT_URL};
use gateway_models::ChatMessage;

#[tokio::test]
#[ignore = "needs a running local runtime with at least one local model"]
async fn a_real_local_runtime_lists_and_answers() {
    let runtime = LocalRuntime::new(DEFAULT_URL).unwrap();
    let version = runtime.version().await.expect("the local runtime is running");
    let models = runtime.models().await.unwrap();
    let chosen = match std::env::var("BUDDY_LIVE_MODEL") {
        Ok(name) => name,
        Err(_) => models.iter().find(|m| !m.remote).expect("at least one local (not cloud) model").name.clone(),
    };
    println!("runtime {version}; {} models, {} cloud; asking {chosen}", models.len(), models.iter().filter(|m| m.remote).count());

    let mut text = String::new();
    let mut usage = None;
    let mut finished = None;
    let messages = [ChatMessage {
        role: "user".into(),
        content: "Answer with one word: what sound does a dog make?".into(),
        tool_calls: Vec::new(),
        tool_call_id: None,

        images: Vec::new(),
    }];
    runtime
        .chat_stream(&chosen, &messages, |event| match event {
            ModelEvent::Delta { text: t } => text.push_str(&t),
            ModelEvent::Usage { prompt_tokens, completion_tokens, cost_micro_usd, .. } => {
                usage = Some((prompt_tokens, completion_tokens, cost_micro_usd))
            }
            ModelEvent::Finished { reason } => finished = Some(reason),
            _ => {}
        })
        .await
        .expect("an answer");
    println!("answer: {text:?}; usage {usage:?}; finished {finished:?}");
    assert!(finished.is_some(), "the stream reached its final line");
    let (prompt_tokens, _, cost) = usage.expect("the final line carries token counts");
    assert!(prompt_tokens > 0);
    assert_eq!(cost, None, "the local route never has a cost");
}
