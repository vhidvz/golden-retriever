//! The client against a scripted gateway on a loopback socket.

use gateway_models::{
    AccessClass, ActivityKind, Allowance, ChatEvent, ChatMessage, ChatRequest, ErrorKind, FinishReason, FunctionCall, ModelGateway,
    ModelGatewayConfig, ToolCall,
};
use http_stub::{Reply, Stub};
use std::time::Duration;

fn gateway(stub: &Stub, token: Option<&str>) -> ModelGateway {
    let mut cfg = ModelGatewayConfig::new(&format!("{}/api/v1", stub.base), "v1", token.map(str::to_owned)).unwrap();
    cfg.stream_idle_timeout = Duration::from_millis(400);
    ModelGateway::new(cfg).unwrap()
}

fn hello() -> ChatRequest {
    ChatRequest {
        model: "vendor/model".into(),
        messages: vec![ChatMessage {
            role: "user".into(), content: "سلام".into(), tool_calls: Vec::new(), tool_call_id: None, images: Vec::new()
        }],
        max_tokens: Some(64),
        temperature: None,
        tools: None,
        tool_choice: None,
    }
}

fn collect(events: &mut Vec<ChatEvent>) -> impl FnMut(ChatEvent) + '_ {
    move |e| events.push(e)
}

#[tokio::test]
async fn lists_models_anonymously_and_authenticated() {
    let body = r#"{"data":[{"id":"a/one","access":"time_pass"},{"id":"b/two"}]}"#;
    let stub = Stub::start(vec![Reply::json(200, body), Reply::json(200, body)]).await;
    let models = gateway(&stub, None).list_models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].access, AccessClass::TimePass);
    assert_eq!(models[1].access, AccessClass::Metered);
    gateway(&stub, Some("tok")).list_models().await.unwrap();
    let reqs = stub.requests();
    assert_eq!(reqs[0].path, "/api/v1/models");
    assert_eq!(reqs[0].header("authorization"), None);
    assert_eq!(reqs[1].header("authorization"), Some("Bearer tok"));
}

#[tokio::test]
async fn streams_deltas_usage_and_ends_on_done() {
    // Keep-alive comments, a chunk split across network writes, and the accounting frame.
    let chunks = [
        ": OPENROUTER PROCESSING\n\n",
        "data: {\"id\":\"gen-from-body\",\"model\":\"vendor/served\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Wo\"}}]}\n\ndata: {\"choices\":[{\"del",
        "ta\":{\"content\":\"of!\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2,\"total_tokens\":11,\"cost\":0.000123}}\n\n",
        "data: [DONE]\n\n",
    ];
    let reply = Reply::stream("text/event-stream", &chunks).header("X-Generation-Id", "gen-abc123");
    let stub = Stub::start(vec![reply]).await;
    let mut events = Vec::new();
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), collect(&mut events)).await.unwrap();

    assert_eq!(events[0], ChatEvent::Started { generation_id: Some("gen-abc123".into()) });
    let text: String = events.iter().filter_map(|e| if let ChatEvent::Delta { text } = e { Some(text.as_str()) } else { None }).collect();
    assert_eq!(text, "Woof!");
    assert_eq!(outcome.generation_id.as_deref(), Some("gen-abc123"), "the header id wins over a body id");
    assert_eq!(outcome.served_model.as_deref(), Some("vendor/served"));
    assert_eq!(
        events[1],
        ChatEvent::Identified { generation_id: Some("gen-abc123".into()), model: Some("vendor/served".into()) },
        "identification reports the effective generation id and the served model"
    );
    assert_eq!(events.iter().filter(|e| matches!(e, ChatEvent::Identified { .. })).count(), 1);
    assert_eq!(outcome.finish_reason, Some(FinishReason::Stop));
    let usage = outcome.usage.expect("usage frame");
    assert_eq!((usage.prompt_tokens, usage.completion_tokens, usage.cost), (9, 2, Some(0.000123)));

    let req = &stub.requests()[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/api/v1/chat/completions");
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
    let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["model"], "vendor/model");
    assert_eq!(body["messages"][0]["content"], "سلام");
}

#[tokio::test]
async fn a_mid_stream_error_frame_is_an_error_after_the_partial_answer() {
    let chunks = [
        "data: {\"choices\":[{\"delta\":{\"content\":\"Half\"}}]}\n\n",
        "data: {\"error\":{\"code\":502,\"message\":\"Provider disconnected unexpectedly\"},\"choices\":[{\"delta\":{},\"finish_reason\":\"error\"}]}\n\n",
    ];
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks)]).await;
    let mut events = Vec::new();
    let err = gateway(&stub, Some("tok")).chat_stream(&hello(), collect(&mut events)).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(events.contains(&ChatEvent::Delta { text: "Half".into() }), "the partial answer was delivered");
}

#[tokio::test]
async fn a_stream_cut_before_done_is_interrupted_with_unknown_cost() {
    let chunks = ["data: {\"choices\":[{\"delta\":{\"content\":\"Wo\"}}]}\n\n"];
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &chunks)]).await;
    let err = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Interrupted);
}

#[tokio::test]
async fn silence_longer_than_the_idle_limit_times_out() {
    let chunks = ["data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n", "data: [DONE]\n\n"];
    let reply = Reply::stream("text/event-stream", &chunks).paused(Duration::from_millis(1500));
    let stub = Stub::start(vec![reply]).await;
    let err = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Timeout);
}

#[tokio::test]
async fn refusals_before_the_stream_map_to_actionable_kinds() {
    let stub = Stub::start(vec![
        Reply::json(402, r#"{"error":{"code":402,"message":"needs a pass","metadata":{"reason":"time_pass_inactive"}}}"#),
        Reply::json(402, r#"{"error":{"code":402,"message":"Insufficient credits"}}"#),
        Reply::json(429, r#"{"error":{"code":429,"message":"slow down"}}"#).header("Retry-After", "7"),
        Reply::json(401, r#"{"error":{"code":401,"message":"Invalid API key"}}"#),
        Reply::json(503, "<html>bad gateway</html>"),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));
    let kinds =
        [ErrorKind::TimePassInactive, ErrorKind::InsufficientCredits, ErrorKind::RateLimited, ErrorKind::Unauthorized, ErrorKind::Unavailable];
    for expected in kinds {
        let err = gw.chat_stream(&hello(), |_| {}).await.unwrap_err();
        assert_eq!(err.kind, expected, "{err}");
        if expected == ErrorKind::RateLimited {
            assert_eq!(err.retry_after, Some(Duration::from_secs(7)));
        }
    }
}

#[tokio::test]
async fn the_allowance_refusal_maps_to_its_own_code() {
    // Both pass refusals carry a stray required amount here: it must never survive, because
    // only a credit refusal may name an amount (Minor 1).
    let stub = Stub::start(vec![
        Reply::json(
            402,
            r#"{"error":{"code":402,"message":"time pass allowance used up","metadata":{"reason":"time_pass_allowance_exhausted","required_micro_usd":999999}}}"#,
        ),
        Reply::json(
            402,
            r#"{"error":{"code":402,"message":"needs a pass","metadata":{"reason":"time_pass_inactive","required_micro_usd":999999}}}"#,
        ),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));
    let allowance = gw.chat_stream(&hello(), |_| {}).await.unwrap_err();
    assert_eq!(allowance.kind, ErrorKind::AllowanceExhausted);
    assert_eq!(allowance.required_micro_usd, None, "a pass allowance refusal never carries a credit amount");
    let inactive = gw.chat_stream(&hello(), |_| {}).await.unwrap_err();
    assert_eq!(inactive.kind, ErrorKind::TimePassInactive);
    assert_eq!(inactive.required_micro_usd, None, "a stray amount on a pass refusal is ignored");
}

#[tokio::test]
async fn insufficient_credits_carries_the_required_amount() {
    // SC-22: the refusal carries the reservation that did not fit, in integer micro-dollars.
    let stub = Stub::start(vec![Reply::json(
        402,
        r#"{"error":{"code":402,"message":"Insufficient credits","metadata":{"reason":"insufficient_credits","required_micro_usd":12340001}}}"#,
    )])
    .await;
    let err = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::InsufficientCredits);
    assert_eq!(err.required_micro_usd, Some(12_340_001));
}

#[tokio::test]
async fn without_a_credential_nothing_is_sent() {
    let stub = Stub::start(vec![]).await;
    let gw = gateway(&stub, None);
    assert_eq!(gw.chat_stream(&hello(), |_| {}).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(gw.credits().await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert_eq!(gw.time_pass().await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert!(stub.requests().is_empty());
}

#[tokio::test]
async fn credits_time_pass_and_an_error_hidden_in_a_200() {
    let stub = Stub::start(vec![
        Reply::json(200, r#"{"data":{"total_credits":20.0,"total_usage":3.25}}"#),
        Reply::json(
            200,
            r#"{"data":{"active":true,"expires_at":1800000000,"server_time":1790000000,
                "allowance":{"limit_micro_usd":2000000,"used_micro_usd":500000,"resets_at":1802592000}}}"#,
        ),
        Reply::json(200, r#"{"error":{"code":401,"message":"expired"}}"#),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));
    let credits = gw.credits().await.unwrap();
    assert_eq!((credits.total_credits, credits.total_usage), (20.0, 3.25));
    let pass = gw.time_pass().await.unwrap();
    assert!(pass.active);
    assert_eq!(pass.expires_at, Some(1_800_000_000));
    assert_eq!(pass.allowance, Some(Allowance { limit_micro_usd: 2_000_000, used_micro_usd: 500_000, resets_at: 1_802_592_000 }));
    assert_eq!(gw.credits().await.unwrap_err().kind, ErrorKind::Unauthorized);
    assert_eq!(stub.requests()[1].path, "/api/v1/access/time-pass");
}

#[tokio::test]
async fn an_unreachable_gateway_is_reported_as_such() {
    // Bind and drop: the port is closed.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = ModelGatewayConfig::new(&format!("http://127.0.0.1:{port}/v1"), "v1", None).unwrap();
    let err = ModelGateway::new(cfg).unwrap().list_models().await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unreachable);
}

/// One SSE body string from `data:` payloads, each ending with the blank line that dispatches it.
fn sse(events: &[&str]) -> String {
    events.iter().map(|event| format!("data: {event}\n\n")).collect()
}

#[tokio::test]
async fn tool_calls_whole_in_one_chunk_are_returned() {
    let stream = sse(&[
        r#"{"id":"gen-1","model":"vendor/model","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"buddy_state","arguments":"{\"q\":\"x\"}"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10,"cost":0.0002}}"#,
        "[DONE]",
    ]);
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &[stream.as_str()])]).await;
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap();

    assert_eq!(outcome.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(
        outcome.tool_calls,
        vec![ToolCall {
            id: "call_abc".into(),
            r#type: "function".into(),
            function: FunctionCall { name: "buddy_state".into(), arguments: r#"{"q":"x"}"#.into() },
        }]
    );
}

#[tokio::test]
async fn tool_call_arguments_split_across_chunks_are_joined() {
    let stream = sse(&[
        r#"{"id":"gen-2","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_split","type":"function","function":{"name":"buddy_state","arguments":"{"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"query\":"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"woof\","}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"limit\":"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"3}"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &[stream.as_str()])]).await;
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap();

    assert_eq!(outcome.tool_calls.len(), 1, "five fragments, one call");
    let call = &outcome.tool_calls[0];
    assert_eq!(call.id, "call_split");
    assert_eq!(call.function.name, "buddy_state");
    assert_eq!(call.function.arguments, r#"{"query":"woof","limit":3}"#);
}

#[tokio::test]
async fn parallel_calls_interleaved_by_index_stay_apart() {
    // Index 1 starts first, so the result's index order is not arrival order.
    let stream = sse(&[
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"b_tool","arguments":"{\"b\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"a_tool","arguments":"{\"a\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"1}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"2}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &[stream.as_str()])]).await;
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap();

    let calls: Vec<_> = outcome.tool_calls.iter().map(|c| (c.id.as_str(), c.function.name.as_str(), c.function.arguments.as_str())).collect();
    assert_eq!(calls, vec![("call_a", "a_tool", r#"{"a":2}"#), ("call_b", "b_tool", r#"{"b":1}"#)], "in index order");
}

#[tokio::test]
async fn a_fragment_without_index_takes_the_next_position() {
    let stream = sse(&[
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"a_tool","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_b","type":"function","function":{"name":"b_tool","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &[stream.as_str()])]).await;
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap();

    let ids: Vec<_> = outcome.tool_calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["call_a", "call_b"]);
}

#[tokio::test]
async fn tool_call_streams_survive_any_split() {
    let stream = sse(&[
        r#"{"id":"gen-split","choices":[{"delta":{"content":"On it.","tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"buddy_state","arguments":"{\"q\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let expected = vec![ToolCall {
        id: "call_a".into(),
        r#type: "function".into(),
        function: FunctionCall { name: "buddy_state".into(), arguments: r#"{"q":"x"}"#.into() },
    }];
    for cut in 1..stream.len() {
        let reply = Reply::stream("text/event-stream", &[&stream[..cut], &stream[cut..]]);
        let stub = Stub::start(vec![reply]).await;
        let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), |_| {}).await.unwrap();
        assert_eq!(outcome.tool_calls, expected, "cut at byte {cut}");
    }
}

#[tokio::test]
async fn the_served_model_and_body_id_are_reported_when_the_header_is_missing() {
    let stream = sse(&[
        r#"{"id":"gen-body","model":"vendor/fallback","choices":[{"delta":{"content":"Hi"}}]}"#,
        r#"{"id":"gen-body","model":"vendor/fallback","choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"model":""}"#,
        "[DONE]",
    ]);
    let stub = Stub::start(vec![Reply::stream("text/event-stream", &[stream.as_str()])]).await;
    let mut events = Vec::new();
    let outcome = gateway(&stub, Some("tok")).chat_stream(&hello(), collect(&mut events)).await.unwrap();

    assert_eq!(events[0], ChatEvent::Started { generation_id: None });
    assert_eq!(events[1], ChatEvent::Identified { generation_id: Some("gen-body".into()), model: Some("vendor/fallback".into()) });
    assert_eq!(events.iter().filter(|e| matches!(e, ChatEvent::Identified { .. })).count(), 1, "identified once");
    assert_eq!(outcome.generation_id.as_deref(), Some("gen-body"));
    assert_eq!(outcome.served_model.as_deref(), Some("vendor/fallback"), "an empty model never replaces the last non-empty one");
}

#[tokio::test]
async fn generation_lookup_reads_the_record_and_404_is_none() {
    let record = r#"{"data":{"id":"gen-a","model":"vendor/model","total_cost":0.0015,"tokens_prompt":10,"tokens_completion":25,"native_tokens_reasoning":5,"native_tokens_cached":3,"cancelled":false,"finish_reason":"stop"}}"#;
    let stub = Stub::start(vec![Reply::json(200, record), Reply::json(404, r#"{"error":{"code":404,"message":"Resource not found"}}"#)]).await;
    let gw = gateway(&stub, Some("tok"));

    let generation = gw.generation("gen-a/b&c").await.unwrap().expect("a record");
    assert_eq!(generation.id, "gen-a");
    assert_eq!(generation.model.as_deref(), Some("vendor/model"));
    assert_eq!(generation.total_cost, Some(0.0015));
    assert_eq!(generation.tokens_prompt, Some(10));
    assert_eq!(generation.tokens_completion, Some(25));
    assert_eq!(generation.native_tokens_reasoning, Some(5));
    assert_eq!(generation.native_tokens_cached, Some(3));
    assert_eq!(generation.cancelled, Some(false));
    assert_eq!(generation.finish_reason.as_deref(), Some("stop"));

    assert_eq!(gw.generation("gen-missing").await.unwrap(), None);

    let req = &stub.requests()[0];
    assert_eq!(req.method, "GET");
    assert_eq!(req.path, "/api/v1/generation?id=gen-a%2Fb%26c", "the opaque id is URL-encoded");
    assert_eq!(req.header("authorization"), Some("Bearer tok"));
}

#[tokio::test]
async fn generation_lookup_failures_map_to_errors() {
    let stub = Stub::start(vec![
        Reply::json(401, r#"{"error":{"code":401,"message":"Invalid API key"}}"#),
        Reply::json(500, r#"{"error":{"code":500,"message":"boom"}}"#),
        Reply::json(200, r#"{"data":{"id":"gen-cut","model":"vendor/model"}}"#).truncated(),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));

    assert_eq!(gw.generation("gen-1").await.unwrap_err().kind, ErrorKind::Unauthorized);
    assert_eq!(gw.generation("gen-2").await.unwrap_err().kind, ErrorKind::Unavailable);
    let cut = gw.generation("gen-3").await.unwrap_err();
    assert_eq!(cut.kind, ErrorKind::Interrupted, "a cut body is an error, not None");
}

#[tokio::test]
async fn activity_pages_follow_the_cursor() {
    // Newest first, signed integer micro-dollars, a route and a cause where the server has
    // one, and a cursor for the older page. The client keeps the server's order untouched.
    let first_page = r#"{"data":[
        {"id":"act-1","at":1799000000,"kind":"usage_day","amount_micro_usd":-1500000,"route":"metered","cause":"usage_42"},
        {"id":"act-2","at":1798900000,"kind":"top_up","amount_micro_usd":5000000}
    ],"next_cursor":"cur-2"}"#;
    let second_page = r#"{"data":[
        {"id":"act-3","at":1798800000,"kind":"pass_purchase","amount_micro_usd":-900000,"route":"time_pass"}
    ],"next_cursor":null}"#;
    let stub = Stub::start(vec![Reply::json(200, first_page), Reply::json(200, second_page)]).await;
    let gw = gateway(&stub, Some("tok"));

    let first = gw.activity(None, 2).await.unwrap();
    assert_eq!(first.data.len(), 2);
    assert_eq!(first.data[0].id, "act-1", "newest first, as the server sent it");
    assert_eq!(first.data[0].kind, ActivityKind::UsageDay);
    assert_eq!(first.data[0].amount_micro_usd, -1_500_000, "the sign is kept");
    assert_eq!(first.data[0].route.as_deref(), Some("metered"));
    assert_eq!(first.data[0].cause.as_deref(), Some("usage_42"));
    assert_eq!(first.data[1].route, None, "a missing route is absent, not an empty string");
    assert_eq!(first.next_cursor.as_deref(), Some("cur-2"));

    let second = gw.activity(Some("cur-2"), 2).await.unwrap();
    assert_eq!(second.data.len(), 1);
    assert_eq!(second.data[0].id, "act-3");
    assert_eq!(second.next_cursor, None, "no cursor means the end of the list");

    let reqs = stub.requests();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/api/v1/activity?limit=2");
    assert_eq!(reqs[0].header("authorization"), Some("Bearer tok"));
    assert_eq!(reqs[1].path, "/api/v1/activity?limit=2&cursor=cur-2", "the query carries the cursor and the limit");
}

#[tokio::test]
async fn unknown_kinds_are_kept_as_other() {
    let body = r#"{"data":[
        {"id":"act-1","at":3,"kind":"brand_new_kind","amount_micro_usd":10,"an_extra_field":true},
        {"id":"act-2","at":2,"kind":"refund","amount_micro_usd":-20},
        {"id":"act-3","at":1,"kind":"top_up","amount_micro_usd":30}
    ],"next_cursor":""}"#;
    let stub = Stub::start(vec![Reply::json(200, body)]).await;
    let page = gateway(&stub, Some("tok")).activity(None, 50).await.unwrap();

    assert_eq!(page.data.len(), 3, "an unknown kind is kept, never dropped");
    assert_eq!(page.data[0].kind, ActivityKind::Other);
    assert_eq!(page.data[1].kind, ActivityKind::Refund);
    assert_eq!(page.data[2].kind, ActivityKind::TopUp);
    assert_eq!(page.data[1].amount_micro_usd, -20);
    assert_eq!(page.next_cursor, None, "an empty cursor is the end of the list");
}

#[tokio::test]
async fn activity_failures_are_errors_never_an_empty_page() {
    // Every failure is an error the app turns into "unknown". None of them may parse as an
    // empty list, which would read "no activity" to the person.
    let stub = Stub::start(vec![
        Reply::json(401, r#"{"error":{"code":401,"message":"expired"}}"#),
        Reply::json(200, r#"{"error":{"code":503,"message":"down"}}"#),
        Reply::json(200, r#"{"data":[{"id":"act-1","at":1,"kind":"top_up","amount_micro_usd":100"#).truncated(),
    ])
    .await;
    let gw = gateway(&stub, Some("tok"));
    assert_eq!(gw.activity(None, 20).await.unwrap_err().kind, ErrorKind::Unauthorized);
    assert_eq!(gw.activity(None, 20).await.unwrap_err().kind, ErrorKind::Unavailable);
    assert_eq!(gw.activity(None, 20).await.unwrap_err().kind, ErrorKind::Interrupted);

    // Without a credential nothing is sent.
    let quiet = Stub::start(vec![]).await;
    assert_eq!(gateway(&quiet, None).activity(None, 20).await.unwrap_err().kind, ErrorKind::NotSignedIn);
    assert!(quiet.requests().is_empty());
}
