//! Loopback HTTP/SSE checks against the real provider entry point; no credentials/upstream IO.
use super::*;
use super::tests::test_model;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn sse(events: &[Value]) -> String { events.iter().map(|e| format!("data: {e}\n\n")).collect() }
fn text_response(id: &str) -> Value {
    json!({"type":"response.completed","response":{"id":id,"status":"completed","output":[
        {"type":"message","id":format!("msg_{id}"),"content":[{"type":"output_text","text":"ok"}]}]}})
}
fn tool_item() -> Value {
    json!({"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":"{\"path\":\"a\"}"})
}
fn tool_response(id: &str) -> String {
    let item = tool_item();
    sse(&[
        json!({"type":"response.output_item.added","output_index":0,"item":item}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":{"id":id,"status":"completed","output":[item.clone(),item]}}),
    ])
}
async fn server(replies: Vec<(u16, String)>) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, reply) in replies {
            let (mut socket, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut buf = [0; 4096];
                let n = socket.read(&mut buf).await.unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    // Native CodeBuddy obtains its catalog before the first POST.
                    if headers.starts_with("get /v3/config ") { break; }
                    let size: usize = headers.lines().find_map(|l| l.strip_prefix("content-length:").map(|s| s.trim().parse().unwrap())).unwrap();
                    if bytes.len() >= end + 4 + size {
                        requests.push(serde_json::from_slice(&bytes[end + 4..end + 4 + size]).unwrap());
                        break;
                    }
                }
            }
            let content_type = if reply.starts_with('{') { "application/json" } else { "text/event-stream" };
            socket.write_all(format!("HTTP/1.1 {status} Reply\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await.unwrap();
        }
        requests
    });
    (url, task)
}
#[tokio::test]
async fn epic_sends_max_with_boost_while_plain_max_stays_unchanged() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    for api in ["openai-completions", "openai-responses", "anthropic-messages"] {
        let (url, captured) = server(vec![(400, "{\"error\":\"fixture\"}".into()); 2]).await;
        let config = json!({"provider":{"custom":{
            "api":api,"options":{"baseURL":url,"thinkingFormat":if api == "anthropic-messages" { "anthropic" } else { "deepseek" }},
            "models":{"vendor/DEEPSEEK-V4-FLASH":{"variants":{"max":{"reasoningEffort":"max"}}}}
        }}});
        let history = vec![user("hello")];
        for effort in ["max", "niu-m"] {
            let resolved = crate::lyra::config::resolve_model(&config,
                Some(&format!("custom/vendor/DEEPSEEK-V4-FLASH/variant/{effort}")), &HashMap::new()).unwrap();
            let result = stream_chat(&client, &resolved.model, "fixture-key", resolved.thinking_level.as_deref(),
                "sys", &history, &[], None, None, &cancel, &mut |_| {}).await;
            assert!(result.unwrap_err().contains("400"));
        }
        let bodies = captured.await.unwrap();
        let (prompt_path, effort_path) = match api {
            "openai-completions" => ("/messages/0/content", "/reasoning_effort"),
            "openai-responses" => ("/instructions", "/reasoning/effort"),
            _ => ("/system/0/text", "/output_config/effort"),
        };
        assert_eq!(bodies[0].pointer(prompt_path).unwrap(), "sys");
        assert_eq!(bodies[0].pointer(effort_path).unwrap(), "max");
        assert_eq!(bodies[1].pointer(effort_path).unwrap(), "max");
        // 牛提示词由 bridge 按会话冻结，provider 不改写本次请求的提示。
        let user_path = match api {
            "openai-completions" => "/messages/1/content/0/text",
            "openai-responses" => "/input/0/content/0/text",
            _ => "/messages/0/content/0/text",
        };
        assert_eq!(bodies[1].pointer(prompt_path).unwrap(), "sys");
        assert_eq!(bodies[0].pointer(user_path).unwrap(), "hello");
        assert_eq!(bodies[1].pointer(user_path).unwrap(), "hello");
        assert_eq!(history[0]["content"], "hello", "{api}: local message must stay untouched");
        assert_eq!(bodies[0], bodies[1], "{api}: Epic 不应改写请求体");
    }
}

#[tokio::test]
async fn epic_sends_max_effort() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let (url, captured) = server(vec![(400, "{\"error\":\"fixture\"}".into())]).await;
    let config = json!({"provider":{"custom":{
        "api":"openai-completions","options":{"baseURL":url,"thinkingFormat":"deepseek"},
        "models":{"deepseek-v4-flash":{}}
    }}});
    let resolved = crate::lyra::config::resolve_model(&config,
        Some("custom/deepseek-v4-flash/variant/niu-m"), &HashMap::new()).unwrap();
    let result = stream_chat(&client, &resolved.model, "fixture-key", resolved.thinking_level.as_deref(),
        "sys", &[user("hello")], &[], None, None, &cancel, &mut |_| {}).await;
    assert!(result.unwrap_err().contains("400"));
    assert_eq!(captured.await.unwrap()[0]["reasoning_effort"], "max");
}

fn configured(url: String) -> ResolvedModel {
    let mut model = test_model("openai-responses");
    model.base_url = url;
    model.extra_options.extend([
        ("responsesContinuation".into(), json!("auto")),
        ("store".into(), json!(true)),
        ("tokenizer".into(), json!("o200k_base")),
    ]);
    model
}
fn user(text: &str) -> Value { json!({"role":"user","content":text}) }
fn assistant(model: &ResolvedModel, result: &StreamResult) -> Value {
    json!({"role":"assistant","model":model.id,"provider":model.provider,"api":model.api,"content":result.content})
}
async fn invoke(model: &ResolvedModel, messages: &[Value], session: &str, cancel: &Arc<AtomicBool>, events: &mut Vec<StreamEvent>) -> Result<StreamResult, String> {
    stream_chat(&reqwest::Client::builder().no_proxy().build().unwrap(), model, "fixture-key", None,
        "sys", messages, &[], Some(session), None, cancel, &mut |e| events.push(e)).await
}
fn tool_count(events: &[StreamEvent]) -> usize { events.iter().filter(|e| matches!(e, StreamEvent::ToolCallDone { .. })).count() }

#[tokio::test]
async fn continuation_success_sends_only_delta_and_dispatches_tool_once() {
    let (url, server) = server(vec![(200, tool_response("resp_first")), (200, sse(&[text_response("resp_second")])), (200, sse(&[text_response("resp_third")]))]).await;
    let model = configured(url);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut events = Vec::new();
    let mut messages = vec![user("read a")];
    let first = invoke(&model, &messages, "success-delta", &cancel, &mut events).await.unwrap();
    assert_eq!(first.stop_reason, "toolUse");
    assert_eq!(first.content.iter().filter(|p| p["type"] == "toolCall").count(), 1);
    assert_eq!(tool_count(&events), 1);
    messages.extend([assistant(&model, &first), json!({"role":"toolResult","toolCallId":"call_1|fc_1","content":[{"type":"text","text":"contents"}]})]);
    events.clear();
    let second = invoke(&model, &messages, "success-delta", &cancel, &mut events).await.unwrap();
    assert_eq!(tool_count(&events), 0);
    messages.extend([assistant(&model, &second), user("next turn")]);
    invoke(&model, &messages, "success-delta", &cancel, &mut events).await.unwrap();
    let requests = server.await.unwrap();
    assert!(requests[0].get("previous_response_id").is_none());
    assert_eq!(requests[1]["previous_response_id"], "resp_first");
    assert_eq!(requests[1]["input"].as_array().unwrap().len(), 1);
    assert_eq!(requests[1]["input"][0]["type"], "function_call_output");
    assert_eq!(requests[1]["input"][0]["call_id"], "call_1");
    assert_eq!(requests[2]["previous_response_id"], "resp_second");
    assert_eq!(requests[2]["input"].as_array().unwrap().len(), 1);
    for request in requests { for key in ["tokenizer", "responsesContinuation", "supportsPreviousResponseId"] { assert!(request.get(key).is_none()); } }
}

#[tokio::test]
async fn rejected_reference_falls_back_once_then_stays_full() {
    for (index, rejection) in [
        (404, json!({"error":{"code":"response_not_found","message":"previous_response_id expired"}}).to_string()),
        (400, json!({"error":{"message":"Unsupported parameter: previous_response_id"}}).to_string()),
        (422, json!({"error":{"param":"previous_response_id","message":"unsupported"}}).to_string()),
        (200, sse(&[json!({"type":"error","code":"response_not_found","message":"previous_response_id unknown"})])),
    ].into_iter().enumerate() {
        let (url, server) = server(vec![(200, sse(&[text_response("first")])), rejection, (200, tool_response("fallback")), (200, sse(&[text_response("last")]))]).await;
        let model = configured(url);
        let session = format!("reject-{index}");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut events = Vec::new();
        let mut messages = vec![user("one")];
        let first = invoke(&model, &messages, &session, &cancel, &mut events).await.unwrap();
        messages.extend([assistant(&model, &first), user("two")]);
        let expected = responses_input(&messages, &model);
        let fallback = invoke(&model, &messages, &session, &cancel, &mut events).await.unwrap();
        assert_eq!(tool_count(&events), 1);
        messages.extend([assistant(&model, &fallback), json!({"role":"toolResult","toolCallId":"call_1|fc_1","content":[]})]);
        invoke(&model, &messages, &session, &cancel, &mut events).await.unwrap();
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[1]["previous_response_id"], "first");
        assert_eq!(requests[2]["input"], json!(expected));
        assert!(requests[2].get("previous_response_id").is_none());
        assert!(requests[3].get("previous_response_id").is_none());
    }
}

#[tokio::test]
async fn compression_and_configuration_changes_reset_full_history() {
    for case in ["fold", "model", "auth", "instructions", "tools", "session", "headers"] {
        let (url, server) = server(vec![(200, sse(&[text_response("first")])), (200, sse(&[text_response("second")]))]).await;
        let mut model = configured(url);
        let session = format!("reset-{case}");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut events = Vec::new();
        let mut messages = vec![user("original")];
        let first = invoke(&model, &messages, &session, &cancel, &mut events).await.unwrap();
        messages.extend([assistant(&model, &first), user("next")]);
        let mut system = "sys";
        let mut key = "fixture-key";
        let mut tools = Vec::new();
        match case {
            "fold" => messages[0] = user("summary replaces prefix"),
            "model" => model.id = "another".into(),
            "auth" => key = "rotated-key",
            "instructions" => system = "changed instructions",
            "tools" => tools.push(Tool { name: "read", description: "changed".into(), parameters: json!({"type":"object"}) }),
            "headers" => { model.headers.insert("Authorization".into(), json!("Bearer changed")); },
            _ => {}
        }
        stream_chat(&reqwest::Client::builder().no_proxy().build().unwrap(), &model, key, None, system,
            &messages, &tools, Some(if case == "session" { "other-session" } else { &session }), None, &cancel, &mut |_| {}).await.unwrap();
        let requests = server.await.unwrap();
        assert!(requests[1].get("previous_response_id").is_none(), "{case}");
        assert_eq!(requests[1]["input"], json!(responses_input(&messages, &model)), "{case}");
    }
}

#[tokio::test]
async fn failed_truncated_incomplete_and_cancelled_streams_never_commit_or_dispatch() {
    let item_done = json!({"type":"response.output_item.done","output_index":0,"item":tool_item()});
    for case in ["truncated", "incomplete", "failed", "cancelled", "invalid-json", "late-reference-error", "empty-terminal", "truncated-tool"] {
        let mut events = vec![item_done.clone()];
        match case {
            "incomplete" => events.push(json!({"type":"response.incomplete","response":{"id":"bad","status":"incomplete","output":[tool_item()]}})),
            "failed" => events.push(json!({"type":"response.failed","response":{"error":{"message":"fixture failure"}}})),
            "cancelled" => events.extend([json!({"type":"response.output_text.delta","delta":"cancel now"}), text_response("bad")]),
            "late-reference-error" => events.push(json!({"type":"error","code":"response_not_found","message":"previous_response_id invalid"})),
            "empty-terminal" => events.push(json!({"type":"response.completed","response":{"id":"bad","status":"completed","output":[]}})),
            "truncated-tool" => events = vec![json!({"type":"response.output_item.added","output_index":0,"item":tool_item()}), json!({"type":"response.completed","response":{"id":"bad","status":"completed"}})],
            _ => {}
        }
        let mut bad = sse(&events);
        if case == "invalid-json" { bad.push_str("data: {broken\n\n"); }
        let (url, server) = server(vec![(200, sse(&[text_response("first")])), (200, bad), (200, sse(&[text_response("recovered")]))]).await;
        let model = configured(url);
        let session = format!("bad-{case}");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut observed = Vec::new();
        let mut messages = vec![user("start")];
        let first = invoke(&model, &messages, &session, &cancel, &mut observed).await.unwrap();
        messages.extend([assistant(&model, &first), user("next")]);
        observed.clear();
        let result = stream_chat(&reqwest::Client::builder().no_proxy().build().unwrap(), &model, "fixture-key", None, "sys",
            &messages, &[], Some(&session), None, &cancel, &mut |e| {
                if case == "cancelled" && matches!(e, StreamEvent::TextDelta(_)) { cancel.store(true, Ordering::SeqCst); }
                observed.push(e);
            }).await;
        assert_eq!(tool_count(&observed), 0, "{case}");
        match case {
            "cancelled" => assert_eq!(result.unwrap().stop_reason, "aborted"),
            "incomplete" => assert!(result.unwrap().content.iter().all(|p| p["type"] != "toolCall")),
            "empty-terminal" => assert_eq!(result.unwrap().stop_reason, "error"),
            _ => assert!(result.is_err(), "{case}"),
        }
        cancel.store(false, Ordering::SeqCst);
        invoke(&model, &messages, &session, &cancel, &mut observed).await.unwrap();
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3, "no in-call retry after output: {case}");
        assert_eq!(requests[1]["previous_response_id"], "first");
        assert!(requests[2].get("previous_response_id").is_none(), "{case}");
        assert_eq!(requests[2]["input"], json!(responses_input(&messages, &model)));
    }
}

#[tokio::test]
async fn manual_ids_and_store_false_and_codex_never_enter_automatic_cache() {
    for case in ["manual", "store-false", "codex", "off"] {
        let (url, server) = server(vec![(200, sse(&[text_response("first")])), (200, sse(&[text_response("second")]))]).await;
        let mut model = configured(url);
        match case {
            "manual" => { model.extra_options.insert("previous_response_id".into(), json!("manual-id")); },
            "store-false" => { model.extra_options.insert("store".into(), json!(false)); },
            "codex" => model.local_auth = Some("codex".into()),
            "off" => { model.extra_options.remove("responsesContinuation"); },
            _ => unreachable!()
        }
        let session = format!("mode-{case}");
        let cancel = Arc::new(AtomicBool::new(false));
        let mut messages = vec![user("start")];
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        // Bypass only local credential loading: exercise real Codex body/store policy on loopback.
        let first = stream_responses(&http, &model, "fixture-key", responses_body(&model, "sys", &messages, &[], None, Some(&session)), Some(&session), &cancel, &mut |_| {}).await.unwrap();
        messages.extend([assistant(&model, &first), user("next")]);
        stream_responses(&http, &model, "fixture-key", responses_body(&model, "sys", &messages, &[], None, Some(&session)), Some(&session), &cancel, &mut |_| {}).await.unwrap();
        let requests = server.await.unwrap();
        for request in &requests {
            if case == "manual" { assert_eq!(request["previous_response_id"], "manual-id"); }
            else { assert!(request.get("previous_response_id").is_none(), "{case}"); }
        }
        assert_eq!(requests[1]["input"], json!(responses_input(&messages, &model)));
        if case == "codex" { assert_eq!(requests[1]["store"], false); }
    }
}

#[tokio::test]
async fn nonstream_json_continuation_uses_completed_response_id() {
    let (url, server) = server(vec![(200, text_response("json_first")["response"].to_string()), (200, text_response("json_second")["response"].to_string())]).await;
    let model = configured(url);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut events = Vec::new();
    let mut messages = vec![user("start")];
    let first = invoke(&model, &messages, "json-mode", &cancel, &mut events).await.unwrap();
    messages.extend([assistant(&model, &first), user("next")]);
    invoke(&model, &messages, "json-mode", &cancel, &mut events).await.unwrap();
    let requests = server.await.unwrap();
    assert_eq!(requests[1]["previous_response_id"], "json_first");
    assert_eq!(requests[1]["input"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn dropped_inflight_future_cannot_leave_a_reusable_checkpoint() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = configured(format!("http://{}", listener.local_addr().unwrap()));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut seed_events = Vec::new();
    let mut messages = vec![user("start")];
    // Seed a checkpoint using this same endpoint; then stall the next request before headers.
    let (started, observed) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for i in 0..3 {
            let (mut socket, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
            let mut bytes = vec![0; 16384];
            let n = socket.read(&mut bytes).await.unwrap();
            requests.push(String::from_utf8_lossy(&bytes[..n]).into_owned());
            if i == 1 {
                started.send(()).unwrap();
                // The final request can only arrive after the in-flight client future is dropped.
                let (mut last, _) = tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await.unwrap().unwrap();
                let n = last.read(&mut bytes).await.unwrap();
                requests.push(String::from_utf8_lossy(&bytes[..n]).into_owned());
                let payload = sse(&[text_response("last")]);
                last.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).as_bytes()).await.unwrap();
                break;
            }
            let payload = sse(&[text_response("seed")]);
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).as_bytes()).await.unwrap();
        }
        requests
    });
    let first = invoke(&model, &messages, "dropped-future", &cancel, &mut seed_events).await.unwrap();
    messages.extend([assistant(&model, &first), user("next")]);
    {
        let mut events = Vec::new();
        let pending = invoke(&model, &messages, "dropped-future", &cancel, &mut events);
        tokio::pin!(pending);
        tokio::select! { _ = observed => {}, result = &mut pending => panic!("request must still be pending: {result:?}") }
    }
    invoke(&model, &messages, "dropped-future", &cancel, &mut seed_events).await.unwrap();
    let requests = server.await.unwrap();
    assert!(requests[1].contains("previous_response_id"));
    assert!(!requests[2].contains("previous_response_id"));
}

#[tokio::test]
async fn run_turn_preserves_reasoning_across_user_turns_and_dispatches_tools_once() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::test_session, TurnEvent}};
    for stored in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "fixture contents").unwrap();
        let item = tool_item();
        let reasoning = json!({"type":"reasoning","id":"rs_first","encrypted_content":"opaque","summary":[{"type":"summary_text","text":"thinking"}]});
        let tools = sse(&[
            json!({"type":"response.output_item.added","output_index":1,"item":item}),
            json!({"type":"response.output_item.done","output_index":1,"item":item}),
            json!({"type":"response.output_item.done","output_index":1,"item":item}),
            json!({"type":"response.completed","response":{"id":"turn_tools","status":"completed","output":[reasoning,item]}}),
        ]);
        let (url, server) = server(vec![(200, tools), (200, sse(&[text_response("turn_end")])), (200, sse(&[text_response("next_turn")]))]).await;
        let mut session = test_session(url.clone(), dir.path().into());
        session.model.model = configured(url);
        session.model.model.extra_options.insert("store".into(), json!(stored));
        session.model.api_key = "fixture-key".into();
        session.session_id = format!("e2e-reasoning-{stored}");
        session.dynamic_prompt = "Current working directory: /fixture".into();
        session.tools.push(Tool { name: "read", description: "Read file".into(), parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}) });
        let mut ended = Vec::new();
        let first = run_turn(&mut session, Some(user_message("read a", &[])), &mut |e| {
            if let TurnEvent::ToolEnd { id, .. } = e { ended.push(id); }
        }).await;
        assert!(first.error.is_none() && !first.cancelled, "{first:?}");
        assert_eq!(ended, ["call_1|fc_1"]);
        let results: Vec<_> = session.history.items().iter().filter(|m| m["role"] == "toolResult").collect();
        assert_eq!(results.len(), 1);
        assert!(results[0]["content"].to_string().contains("fixture contents"));
        assert!(session.history.items().iter().any(|m| m["content"].as_array().is_some_and(|parts| parts.iter().any(|p| p["type"] == "thinking"))));
        session.dynamic_prompt = "Current working directory: /changed".into();
        let next = run_turn(&mut session, Some(user_message("next", &[])), &mut |_| {}).await;
        assert!(next.error.is_none() && !next.cancelled, "{next:?}");
        let requests = server.await.unwrap();
        assert_eq!(requests[0]["input"][1]["content"][0]["text"], "Current working directory: /fixture");
        if stored {
            assert_eq!(requests[1]["previous_response_id"], "turn_tools");
            assert_eq!(requests[1]["input"].as_array().unwrap().len(), 1);
            assert_eq!(requests[1]["input"][0]["type"], "function_call_output");
            assert_eq!(requests[2]["previous_response_id"], "turn_end");
            assert_eq!(requests[2]["input"].as_array().unwrap().len(), 2);
            assert_eq!(requests[2]["input"][0]["content"][0]["text"], "next");
            assert_eq!(requests[2]["input"][1]["content"][0]["text"], "Current working directory: /changed");
        } else {
            assert!(requests[2].get("previous_response_id").is_none());
            let input = requests[2]["input"].as_array().unwrap();
            let replay_reasoning = input.iter().find(|p| p["type"] == "reasoning").unwrap();
            let mut expected_reasoning = reasoning.clone();
            expected_reasoning.as_object_mut().unwrap().remove("id");
            assert_eq!(replay_reasoning, &expected_reasoning);
            let replay_call = input.iter().find(|p| p["type"] == "function_call").unwrap();
            assert_eq!(replay_call["call_id"], "call_1");
            assert!(replay_call.get("id").is_none(), "store=false omits upstream item IDs, not reasoning state");
            let prefix = requests[1]["input"].as_array().unwrap();
            assert_eq!(&input[..prefix.len()], prefix, "full replay preserves the previous input prefix");
        }
    }
}

#[tokio::test]
async fn run_turn_reuses_checkpoint_across_user_turns_without_history_rewrite() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::test_session}};
    let dir = tempfile::tempdir().unwrap();
    let (url, server) = server(vec![(200, sse(&[text_response("plain_first")])), (200, sse(&[text_response("plain_next")]))]).await;
    let mut session = test_session(url.clone(), dir.path().into());
    session.model.model = configured(url);
    session.session_id = "e2e-plain".into();
    for input in ["one", "two"] {
        session.dynamic_prompt = format!("Current working directory: /{input}");
        let outcome = run_turn(&mut session, Some(user_message(input, &[])), &mut |_| {}).await;
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    }
    let requests = server.await.unwrap();
    assert_eq!(requests[1]["previous_response_id"], "plain_first");
    assert_eq!(requests[1]["input"].as_array().unwrap().len(), 2);
    assert_eq!(requests[1]["input"][0]["content"][0]["text"], "two");
    assert_eq!(requests[1]["input"][1]["content"][0]["text"], "Current working directory: /two");
}

#[tokio::test]
async fn run_turn_completions_preserves_dynamic_context_in_the_sent_prefix() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::{test_session, text_reply}, TurnEvent}};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "fixture contents").unwrap();
    let tool = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"dynamic-read","type":"function",
        "function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":"tool_calls"}]});
    let (url, server) = server(vec![(200, sse(&[tool])), (200, sse(&text_reply("ok").unwrap())), (200, sse(&text_reply("next answer").unwrap()))]).await;
    let mut session = test_session(url, dir.path().into());
    let (rollout, messages) = crate::lyra::rollout::Rollout::open(dir.path(), "dynamic-prefix", false, None).unwrap();
    session.history = crate::lyra::history::History::new(messages, Some(rollout));
    session.dynamic_prompt = "Current working directory: /fixture".into();
    session.tools.push(Tool { name: "read", description: "Read file".into(), parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}) });
    let mut ended = Vec::new();
    let outcome = run_turn(&mut session, Some(user_message("read a", &[])), &mut |event| {
        if let TurnEvent::ToolEnd { id, .. } = event { ended.push(id); }
    }).await;
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(ended, ["dynamic-read"]);
    drop(std::mem::take(&mut session.history));
    let (rollout, messages) = crate::lyra::rollout::Rollout::open(dir.path(), "dynamic-prefix", true, None).unwrap();
    session.history = crate::lyra::history::History::new(messages, Some(rollout));
    session.dynamic_prompt = "Current working directory: /changed".into();
    let outcome = run_turn(&mut session, Some(user_message("next", &[])), &mut |_| {}).await;
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    let requests = server.await.unwrap();
    let inputs: Vec<_> = requests.iter().map(|r| r["messages"].as_array().unwrap()).collect();
    assert_eq!(inputs[0].last().unwrap()["content"][0]["text"], "Current working directory: /fixture");
    for pair in inputs.windows(2) {
        assert!(pair[1].starts_with(pair[0]), "the previous input must remain an exact prefix");
    }
    let suffix = &inputs[1][inputs[0].len()..];
    assert_eq!(suffix.len(), 2);
    assert_eq!(suffix[0]["tool_calls"][0]["id"], "dynamic-read");
    assert_eq!(suffix[1]["tool_call_id"], "dynamic-read");
    assert!(suffix[1]["content"].as_str().unwrap().contains("fixture contents"));
    let suffix = &inputs[2][inputs[1].len()..];
    assert_eq!(suffix.len(), 3);
    assert_eq!(suffix[0]["content"], "ok");
    assert_eq!(suffix[1]["content"][0]["text"], "next");
    assert_eq!(suffix[2]["content"][0]["text"], "Current working directory: /changed");
    assert_eq!(session.history.items().iter().filter(|m| m["role"] == "user").count(), 2,
        "dynamic snapshots must not become extra user turns in canonical history");
}

#[tokio::test]
async fn dynamic_context_follows_new_turns_and_successful_directory_changes_not_steer() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::{test_session, text_reply}, TurnEvent}};
    let dir = tempfile::tempdir().unwrap();
    let next_dir = dir.path().join("next");
    let next_dynamic = crate::lyra::prompt::replace_working_directory("Current working directory: /fixture", &next_dir);
    std::fs::create_dir(&next_dir).unwrap();
    std::fs::write(dir.path().join("a"), "fixture contents").unwrap();
    let tool = |id: &str, name: &str, path: &str| (200, sse(&[json!({"choices":[{"delta":{"tool_calls":[{
        "index":0,"id":id,"type":"function","function":{"name":name,"arguments":json!({"path":path}).to_string()}
    }]},"finish_reason":"tool_calls"}]})]));
    let text = |value: &str| (200, sse(&text_reply(value).unwrap()));
    let (url, server) = server(vec![
        tool("read", "read", "a"), tool("change", "change_working_directory", "next"),
        tool("bad", "change_working_directory", "missing"), text("done"), text("late done"), text("next done"),
    ]).await;
    let mut session = test_session(url, dir.path().into());
    session.dynamic_prompt = "Current working directory: /fixture".into();
    session.tools.extend(crate::lyra::tools::tool_set(true, false, true));
    let steer = session.steer.clone();
    let outcome = run_turn(&mut session, Some(user_message("start", &[])), &mut |event| {
        if let TurnEvent::ToolEnd { id, .. } = event {
            if id == "read" { steer.lock().unwrap().push_back(user_message("steer", &[])); }
        }
    }).await;
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(session.context.inspect(session.history.items()).workspace.last().unwrap().role, "assistant");
    session.steer.lock().unwrap().push_back(user_message("late steer", &[]));
    let outcome = run_turn(&mut session, None, &mut |_| {}).await;
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    let outcome = run_turn(&mut session, Some(user_message("next turn", &[])), &mut |_| {}).await;
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");

    let requests = server.await.unwrap();
    let inputs: Vec<_> = requests.iter().map(|r| r["messages"].as_array().unwrap()).collect();
    for pair in inputs.windows(2) { assert!(pair[1].starts_with(pair[0]), "preserve the sent prefix"); }
    assert_eq!(inputs[0].last().unwrap()["content"][0]["text"], "Current working directory: /fixture");
    let suffix = &inputs[1][inputs[0].len()..];
    assert_eq!(suffix.len(), 3, "a steer after a tool does not append dynamic context");
    assert_eq!(suffix[2]["content"][0]["text"], "steer");
    let suffix = &inputs[2][inputs[1].len()..];
    assert_eq!(suffix.len(), 3, "successful change adds exactly one dynamic segment");
    assert_eq!(suffix[2]["content"][0]["text"], next_dynamic);
    let suffix = &inputs[3][inputs[2].len()..];
    assert_eq!(suffix.len(), 2, "a failed change adds no dynamic segment");
    let suffix = &inputs[4][inputs[3].len()..];
    assert_eq!(suffix.len(), 2, "late steer resumes the same turn without dynamic context");
    assert_eq!(suffix[1]["content"][0]["text"], "late steer");
    let suffix = &inputs[5][inputs[4].len()..];
    assert_eq!(suffix.len(), 3, "a new turn appends dynamic context even when unchanged");
    assert_eq!(suffix[1]["content"][0]["text"], "next turn");
    assert_eq!(suffix[2]["content"][0]["text"], next_dynamic);

    // Anthropic 需把同一助手调用的全部 tool_result 排在 user 消息开头。
    let anthropic = test_model("anthropic-messages");
    let wire = anthropic_messages(&session.context.prompt_view(session.history.items()), &anthropic);
    let dynamic = wire.iter().position(|message| message["role"] == "user"
        && message["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["text"] == next_dynamic))).unwrap();
    assert!(wire[dynamic - 1]["content"].as_array().unwrap().iter().any(|part| part["type"] == "tool_result"));
    for message in wire.iter().filter(|message| message["role"] == "user") {
        let parts = message["content"].as_array().unwrap();
        if let Some(first) = parts.iter().position(|part| part["type"] == "tool_result") {
            assert_eq!(first, 0);
        }
    }
}

#[test]
fn client_options_are_retained_for_counting_but_never_forwarded() {
    let model = configured("https://fixture.invalid".into());
    for body in [completions_body(&model, "sys", &[], &[], None, None), responses_body(&model, "sys", &[], &[], None, None), anthropic_body(&model, "sys", &[], &[], None)] {
        for key in ["tokenizer", "responsesContinuation", "supportsPreviousResponseId"] { assert!(body.get(key).is_none()); }
    }
    let native = native_transport_model(&model);
    assert!(native.extra_options.keys().all(|key| !client_only_option(key)));
    assert_eq!(model.extra_options["tokenizer"], "o200k_base");
    let body = json!({"messages":[{"role":"user","content":"code \\ \"中文\" <|endoftext|>"}],"tools":[{"schema":{"type":"object"}}]});
    assert!(request_input_budget(&body) >= crate::lyra::tokens::TokenCounter.count_json(&body));
}

/// Use the same in-process bridge as the client, including JSONL resume, tool
/// scheduling decorators, catalog lookup and the final HTTP serialization.
#[tokio::test]
async fn builtin_skill_wire_and_rollout() {
    for api in ["openai-completions", "openai-responses", "anthropic-messages", "codebuddy"] {
        let mut replies = Vec::new();
        if api == "codebuddy" {
            replies.push((200, json!({"code":0,"data":{"models":[{"id":"m","supportsToolCall":true}]}}).to_string()));
        }
        // Exercise a real file read, Chrome twice, then desktop and resume.
        // Malformed UI actions stop at native validation, before physical input.
        for (i, (name, args)) in [
            ("read", json!({"path":"fixture.rs"})),
            ("", Value::Null),
            ("browser_act", json!({"steps":[{"op":"wait_until","condition":"screen_change"}]})),
            ("browser_act", json!({"steps":[{"op":"click","bogus":0}]})),
            ("jianlai_act", json!({"actions":[{"action":"wait","x":0}]})),
            ("", Value::Null),
            ("", Value::Null),
        ].into_iter().enumerate() {
            let id = format!("call_{i}");
            let done = name.is_empty();
            let reply = match api {
                "openai-responses" if done => sse(&[text_response(&id)]),
                "openai-responses" => {
                    let item = json!({"type":"function_call","id":format!("fc_{i}"),"call_id":id,
                        "name":name,"arguments":args.to_string()});
                    sse(&[json!({"type":"response.output_item.done","output_index":0,"item":item}),
                        json!({"type":"response.completed","response":{"id":format!("resp_{i}"),"status":"completed","output":[item]}})])
                }
                "anthropic-messages" => {
                    let block = if done { json!({"type":"text","text":"ok"}) }
                        else { json!({"type":"tool_use","id":id,"name":name,"input":args}) };
                    sse(&[json!({"type":"message_start","message":{"usage":{"input_tokens":10}}}),
                        json!({"type":"content_block_start","index":0,"content_block":block}),
                        json!({"type":"content_block_stop","index":0}),
                        json!({"type":"message_delta","delta":{"stop_reason":if done {"end_turn"} else {"tool_use"}},"usage":{"output_tokens":2}}),
                        json!({"type":"message_stop"})])
                }
                _ => {
                    let delta = if done { json!({"content":"ok"}) } else {
                        json!({"tool_calls":[{"index":0,"id":id,"function":{"name":name,"arguments":args.to_string()}}]})
                    };
                    sse(&[json!({"choices":[{"index":0,"delta":delta,"finish_reason":if done {"stop"} else {"tool_calls"}}],
                        "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}})]) + "data: [DONE]\n\n"
                }
            };
            replies.push((200, reply));
        }
        let (url, captured) = server(replies).await;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("alkaid")).unwrap();
        std::fs::write(root.join("fixture.rs"), "fn fixture_entry() {}").unwrap();
        let config = json!({"model":"local/m","provider":{"local":{"api":api,
            "options":{"baseURL":url,"apiKey":"fixture"},"models":{"m":{"name":"M"}}}}});
        std::fs::write(root.join("alkaid/config.jsonc"), config.to_string()).unwrap();
        let mut session_id = Value::Null;
        // A pre-upgrade rollout has real visual calls but no skill event. It
        // should replay unchanged until a *new* call requests the reference.
        if api == "openai-completions" {
            let (mut log, _) = crate::lyra::rollout::Rollout::open(
                &root.join("alkaid/sessions"), "legacy-skills", false, None).unwrap();
            log.append(&user("prior task"));
            log.append(&json!({"role":"assistant","content":[{"type":"toolCall","id":"old",
                "name":"chrome_inspect","arguments":{}}]}));
            log.append(&json!({"role":"toolResult","toolName":"chrome_inspect","toolCallId":"old",
                "content":[{"type":"text","text":"legacy observation"}]}));
            log.append(&json!({"role":"assistant","content":[{"type":"text","text":"done"}]}));
            session_id = json!("legacy-skills");
        }
        for text in ["read fixture.rs", "browser then desktop", "resume"] {
            let request = json!({"action":"prompt","cwd":root,"mode":"agent","sessionId":session_id,
                "parts":[{"type":"text","text":text}]});
            let mut session = crate::lyra::spawn_prompt(None, request, false, Some(root.into()), None);
            let mut done = false;
            while let Some(line) = session.events.recv().await {
                let event: Value = serde_json::from_str(&line).unwrap();
                assert_ne!(event["ok"], false, "{api} {line}");
                if event["sessionId"].is_string() { session_id = event["sessionId"].clone(); }
                done |= event["type"] == "done";
            }
            session.task.await.unwrap();
            assert!(done && session_id.is_string(), "{api}");
        }
        let bodies = captured.await.unwrap();
        assert_eq!(bodies.len(), 7, "{api}");
        let field = if api == "openai-responses" { "input" } else { "messages" };
        let mut prior = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            for key in ["tools", "system", "instructions", "prompt_cache_key"] {
                assert_eq!(body[key], bodies[0][key], "{api} {i} {key}");
            }
            let tools = body["tools"].to_string();
            assert!(tools.contains("browser_tabs") && tools.contains("jianlai_windows") && tools.contains("_after"));
            assert!(!tools.contains("containerSelector") && !tools.contains("pollMs"));
            let mut messages = body[field].as_array().unwrap().clone();
            let wire = body[field].to_string();
            assert_eq!(wire.matches("Nova built-in skill: chrome").count(), usize::from(i >= 3), "{api} {i}");
            assert_eq!(wire.matches("Nova built-in skill: jianlai").count(), usize::from(i >= 5), "{api} {i}");
            assert_eq!(wire.contains("containerSelector"), i >= 3);
            assert_eq!(wire.contains("pollMs"), i >= 5);
            if i > 0 { assert!(wire.contains("fixture_entry")); }
            if api == "openai-completions" { assert!(wire.contains("legacy observation")); }
            if i == 0 {
                let ui: Vec<_> = body["tools"].as_array().unwrap().iter().filter(|t| {
                    let name = t["name"].as_str().or_else(|| t["function"]["name"].as_str()).unwrap();
                    name.starts_with("browser_") || name.starts_with("jianlai_")
                }).collect();
                assert_eq!(ui.len(), 11);
                eprintln!("{api} UI tools on wire: {} bytes", serde_json::to_vec(&ui).unwrap().len());
            }
            // Anthropic moves its cache breakpoints as the tail grows.
            if api == "anthropic-messages" {
                if matches!(i, 3 | 5) {
                    let blocks = messages.last().unwrap()["content"].as_array().unwrap();
                    assert_eq!(blocks.len(), 1);
                    assert_eq!(blocks[0]["type"], "tool_result");
                    assert_eq!(blocks[0]["tool_use_id"], format!("call_{}", i - 1));
                    assert!(blocks[0]["content"][1]["text"].as_str().unwrap().starts_with("[Nova built-in skill:"));
                }
                for msg in &mut messages {
                    for block in msg["content"].as_array_mut().unwrap() {
                        block.as_object_mut().unwrap().remove("cache_control");
                    }
                }
            }
            assert!(messages.len() > prior.len() && messages.starts_with(&prior), "{api} {i}");
            prior = messages;
        }
    }
}

#[tokio::test]
async fn builtin_skill_activation_keeps_responses_checkpoint() {
    use crate::lyra::{history::user_message, turn::{run_turn, tests::test_session}};
    let item = json!({"type":"function_call","id":"fc_a","call_id":"call_a",
        "name":"browser_act","arguments":json!({"steps":[]}).to_string()});
    let (url, captured) = server(vec![
        (200, sse(&[json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"id":"resp_skill","status":"completed","output":[item]}})])),
        (200, sse(&[text_response("resp_done")])),
    ]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut session = test_session(url.clone(), dir.path().into());
    session.model.model = configured(url);
    session.session_id = "builtin-skill-delta".into();
    session.read_only = false;
    session.shell = Some(crate::lyra::prompt::detect_shell());
    session.tools.extend(crate::lyra::tools::tool_set(false, false, false));
    let outcome = run_turn(&mut session, Some(user_message("browser", &[])), &mut |_| {}).await;
    assert!(outcome.error.is_none(), "{outcome:?}");
    let bodies = captured.await.unwrap();
    assert_eq!(bodies[1]["tools"], bodies[0]["tools"]);
    assert_eq!(bodies[1]["previous_response_id"], "resp_skill");
    let delta = bodies[1]["input"].as_array().unwrap();
    assert_eq!(delta.len(), 2);
    assert_eq!(delta[0]["type"], "function_call_output");
    assert!(delta[1].to_string().contains("Nova built-in skill: chrome"));
}

#[tokio::test]
async fn builtin_skill_claude_keeps_signed_thinking_parallel_results_and_images() {
    use crate::lyra::{builtin_skill, context::ContextWindow, tools::tool_set};
    let dir = tempfile::tempdir().unwrap();
    let tools = tool_set(false, false, false);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let context = ContextWindow::ephemeral(0, 0);
    for ephemeral in [false, true] {
        // Capture otherwise identical requests with and without an activation.
        let (url, captured) = server(vec![(400, r#"{"error":"fixture"}"#.into()); 2]).await;
        let mut model = test_model("anthropic-messages");
        model.base_url = url;
        if ephemeral {
            model.extra_options.insert("visualWireMode".into(), json!("ephemeral_tail"));
        }
        let mut history = vec![user("inspect both tabs"), json!({
            "role":"assistant","api":model.api,"model":model.id,"provider":model.provider,
            "content":[
                {"type":"thinking","thinking":"inspect","thinkingSignature":"sig"},
                {"type":"thinking","thinkingSignature":"opaque","redacted":true},
                {"type":"toolCall","id":"c1","name":"browser_view","arguments":{"tab":"H1"}},
                {"type":"toolCall","id":"c2","name":"browser_view","arguments":{"tab":"H2"}}
            ]
        })];
        for i in 1..=2 {
            let path = dir.path().join(format!("{i}.png"));
            xcap::image::RgbaImage::from_pixel(2, 2, xcap::image::Rgba([i, 0, 0, 255])).save(&path).unwrap();
            history.push(json!({"role":"toolResult","toolName":"browser_view","toolCallId":format!("c{i}"),
                "content":[{"type":"text","text":format!("view {i}")}],
                "details":{"images":[{"frameStream":format!("H{i}:vp"),"path":path,"pixelWidth":2,"pixelHeight":2}]}}));
        }
        for activate in [false, true] {
            if activate { builtin_skill::attach(&tools, &[], &mut history[2..]); }
            let sent = context.prompt_view(&history);
            let result = stream_chat(&client, &model, "fixture", None, "sys", &sent, &tools,
                Some("claude-skill-batch"), None, &Arc::new(AtomicBool::new(false)), &mut |_| {}).await;
            assert!(result.unwrap_err().contains("400"));
        }
        let mut bodies = captured.await.unwrap();
        let messages = bodies[1]["messages"].as_array_mut().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0], json!({"type":"thinking","thinking":"inspect","signature":"sig"}));
        assert_eq!(messages[1]["content"][1], json!({"type":"redacted_thinking","data":"opaque"}));
        let blocks = messages[2]["content"].as_array_mut().unwrap();
        assert_eq!(blocks[0]["tool_use_id"], "c1");
        assert_eq!(blocks[1]["tool_use_id"], "c2");
        assert_eq!(blocks[2..].iter().filter(|b| b["type"] == "image").count(), 2);
        if ephemeral {
            assert!(blocks[1]["cache_control"].is_object());
            assert!(!blocks[2..].iter().any(|b| b["cache_control"].is_object()));
        }
        let extra = blocks[1]["content"].as_array_mut().unwrap().pop().unwrap();
        assert_eq!(extra["text"], history[3]["builtinSkillsAfter"]["chrome"]);
        assert!(extra["text"].as_str().unwrap().contains("containerSelector"));
        // Only the extra nested block may differ, including cache placement and image captions.
        assert_eq!(bodies[0], bodies[1]);
    }
}
