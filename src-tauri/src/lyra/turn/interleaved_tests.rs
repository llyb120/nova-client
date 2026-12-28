use super::{run_turn, tests::test_session, user_message, TurnEvent};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(12);

async fn fixture() -> (TcpListener, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    (listener, url)
}

async fn request(listener: &TcpListener) -> (TcpStream, Value) {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let count = stream.read(&mut chunk).await.unwrap();
        assert_ne!(count, 0, "incomplete request headers");
        request.extend_from_slice(&chunk[..count]);
        if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let len = String::from_utf8_lossy(&request[..header_end])
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|n| n.trim().parse::<usize>().ok())
        })
        .expect("serialized chat request length");
    while request.len() < header_end + len {
        let count = stream.read(&mut chunk).await.unwrap();
        assert_ne!(count, 0, "incomplete request body");
        request.extend_from_slice(&chunk[..count]);
    }
    let body = serde_json::from_slice(&request[header_end..header_end + len]).unwrap();
    (stream, body)
}

fn marker_from(request: &Value) -> &str {
    let marker = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|message| {
            if let Some(text) = message["content"].as_str() {
                return marker_in_text(text);
            }
            message["content"]
                .as_array()?
                .iter()
                .find_map(|part| marker_in_text(part["text"].as_str()?))
        });
    marker.expect("request-specific marker framing hint")
}

fn marker_in_text(text: &str) -> Option<&str> {
    let offset = text.find("@nova/")?;
    let rest = &text[offset + "@nova/".len()..];
    let key = rest.split_once(':')?.0;
    uuid::Uuid::parse_str(key).ok()?;
    Some(&text[offset..offset + "@nova/".len() + key.len() + 1])
}

fn frame(prefix: &str, seq: u64, name: &str, arguments: Value) -> String {
    format!(
        "{prefix}{}\n",
        json!({"seq":seq, "name":name, "arguments":arguments})
    )
}

fn reason(reasoning: &str) -> Value {
    json!({"choices":[{"index":0,"delta":{"reasoning_content":reasoning},"finish_reason":null}]})
}

fn final_reply(text: &str) -> Value {
    json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":23,"completion_tokens":4,"total_tokens":27}})
}

async fn stream(socket: &mut TcpStream, events: &[Value], close: bool) {
    let mut body: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    let size = if close {
        body.push_str("data: [DONE]\n\n");
        body.len()
    } else {
        // Intentionally keep A open without [DONE]; the real next request can
        // arrive only if the turn's dispatcher cuts this stream while it waits.
        body.len() + 20_000
    };
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}").as_bytes())
        .await.unwrap();
}

fn session(url: String, cwd: &Path, enabled: bool) -> super::Session {
    let mut s = test_session(url, cwd.to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.interleaved_tools_enabled = enabled;
    s.model.model.reasoning = true;
    s.tools
        .extend(crate::lyra::tools::tool_set(false, true, false));
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.read_only = false;
    s
}

fn tool_messages(body: &Value) -> Vec<&Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .collect()
}

#[tokio::test]
async fn held_sse_accepts_chunked_reads_and_approved_write_then_restarts_one_chain() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("first.txt"), "first fixture").unwrap();
    std::fs::write(dir.path().join("second.txt"), "second fixture").unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    s.history.record(user_message("existing context", &[]));
    let server = async {
        let (mut a, first) = request(&listener).await;
        let prefix = marker_from(&first);
        let read = frame(prefix, 1, "read", json!({"path":"first.txt"}));
        let write = frame(
            prefix,
            2,
            "write",
            json!({"path":"made.txt","content":"approved"}),
        );
        stream(
            &mut a,
            &[
                reason("reasoning unrelated to any tool\n"),
                reason(&read[..5]),
                reason(&format!("{}{}", &read[5..], write)),
            ],
            false,
        )
        .await;
        let (mut b, next) = request(&listener).await;
        let results = tool_messages(&next);
        assert_eq!(results.len(), 2);
        assert!(results[0]["content"].to_string().contains("first fixture"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("made.txt")).unwrap(),
            "approved"
        );
        assert_eq!(next["tools"], first["tools"]);
        let old = first["messages"].as_array().unwrap();
        let new = next["messages"].as_array().unwrap();
        assert_eq!(
            &new[..old.len()],
            &old[..],
            "exact previously sent message prefix"
        );
        assert!(!next.to_string().contains("reasoning unrelated to any tool"));
        // Exercise a second independent rollover rather than a second model lane.
        let prefix = marker_from(&next);
        stream(
            &mut b,
            &[reason(&frame(
                prefix,
                3,
                "read",
                json!({"path":"second.txt"}),
            ))],
            false,
        )
        .await;
        let (mut c, last) = request(&listener).await;
        let results = tool_messages(&last);
        assert_eq!(results.len(), 3);
        assert!(results[2]["content"].to_string().contains("second fixture"));
        assert_eq!(last["tools"], first["tools"]);
        stream(&mut c, &[final_reply("done")], true).await;
        drop((a, b));
    };
    let mut ended = Vec::new();
    let mut approvals = 0;
    let mut delayed_reply: Option<tokio::sync::oneshot::Sender<String>> = None;
    let mut sink = |event| match event {
        TurnEvent::PermissionRequest {
            metadata, reply, ..
        } => {
            assert_eq!(metadata["interleavedOneShot"], true);
            assert_eq!(metadata["tool"], "write");
            assert_eq!(
                metadata["arguments"],
                json!({"path":"made.txt","content":"approved"})
            );
            assert!(
                !dir.path().join("made.txt").exists(),
                "write occurred before consent"
            );
            approvals += 1;
            if ended.is_empty() {
                // The preceding read must finish even though we have not
                // approved the subsequent write and the original SSE is open.
                delayed_reply = Some(reply);
            } else {
                reply.send("once".into()).unwrap();
            }
        }
        TurnEvent::ToolEnd { outcome, .. } => {
            assert_eq!(outcome["isError"], false, "{outcome}");
            if ended.is_empty() {
                assert_eq!(outcome["toolName"], "read");
                if let Some(reply) = delayed_reply.take() {
                    reply.send("once".into()).unwrap();
                }
            }
            ended.push(outcome["toolName"].as_str().unwrap().to_owned());
        }
        _ => {}
    };
    timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .map(|((), outcome)| {
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    })
    .expect("tools and rollover must finish while old SSE remains open");
    assert_eq!(ended.len(), 3);
    assert_eq!(ended[2], "read");
    assert_eq!(
        ended[..2]
            .iter()
            .filter(|name| name.as_str() == "write")
            .count(),
        1
    );
    assert_eq!(
        ended[..2]
            .iter()
            .filter(|name| name.as_str() == "read")
            .count(),
        1
    );
    assert_eq!(approvals, 1);
    assert_eq!(
        s.history
            .items()
            .iter()
            .filter(|m| m["role"] == "toolResult")
            .count(),
        3
    );
}

#[tokio::test]
async fn rejects_marker_write_without_effect_or_extra_approval() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let server = async {
        let (mut a, first) = request(&listener).await;
        let line = frame(
            marker_from(&first),
            1,
            "write",
            json!({"path":"forbidden.txt","content":"NO"}),
        );
        // A replay of the exact frame cannot result in a second attempt.
        stream(&mut a, &[reason(&format!("{line}{line}"))], false).await;
        assert!(
            timeout(Duration::from_millis(450), listener.accept())
                .await
                .is_err(),
            "a denied marked operation must not re-prompt the model or retry"
        );
        assert!(!dir.path().join("forbidden.txt").exists());
        drop(a);
    };
    let mut approvals = 0;
    let mut executed = 0;
    let mut sink = |event| match event {
        TurnEvent::PermissionRequest {
            metadata, reply, ..
        } => {
            assert_eq!(metadata["interleavedOneShot"], true);
            approvals += 1;
            reply.send("reject".into()).unwrap();
        }
        TurnEvent::ToolStart { .. } => executed += 1,
        _ => {}
    };
    let ((), outcome) = timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .expect("denied request must not leave the turn hanging");
    assert!(outcome.error.is_some() && !outcome.cancelled, "{outcome:?}");
    assert_eq!((approvals, executed), (1, 0));
    assert!(!dir.path().join("forbidden.txt").exists());
}

#[tokio::test]
async fn off_ignores_even_valid_frames_and_same_tools_and_old_wire_prefix_remain_when_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut captures = Vec::new();
    for enabled in [false, true] {
        let (listener, url) = fixture().await;
        let mut s = session(url, dir.path(), enabled);
        s.history.record(user_message("previous question", &[]));
        s.history.record(
            json!({"role":"assistant","content":[{"type":"text","text":"previous answer"}]}),
        );
        let server = async {
            let (mut socket, body) = request(&listener).await;
            let other = "@nova/64ce180c-e5ff-43e7-a72d-7c7451ad7aff:";
            let wrong = frame(
                other,
                1,
                "write",
                json!({"path":"never.txt","content":"NO"}),
            );
            let actual = marker_from_if_enabled(&body, enabled).unwrap_or(other);
            let possible = frame(
                actual,
                1,
                "write",
                json!({"path":"never.txt","content":"NO"}),
            );
            stream(
                &mut socket,
                &[
                    reason(&format!("inline {possible}")),
                    reason(&format!("\x60\x60\x60json\n{possible}\x60\x60\x60\n")),
                    reason(&frame(actual, 1, "unavailable_tool", json!({}))),
                    reason(&wrong),
                    reason(possible.trim_end()), // no newline: incomplete request
                    final_reply("plain finish"),
                ],
                true,
            )
            .await;
            body
        };
        let mut sink = |event| match event {
            TurnEvent::ToolStart { .. } | TurnEvent::PermissionRequest { .. } => {
                panic!("ordinary or invalid marker must not invoke tools")
            }
            _ => {}
        };
        let (body, outcome) = timeout(DEADLINE, async {
            tokio::join!(
                server,
                run_turn(
                    &mut s,
                    Some(user_message("current question", &[])),
                    &mut sink
                )
            )
        })
        .await
        .unwrap();
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        captures.push(body);
        assert!(!dir.path().join("never.txt").exists());
    }
    assert_eq!(captures[0]["tools"], captures[1]["tools"]);
    let old = captures[0]["messages"].as_array().unwrap();
    let new = captures[1]["messages"].as_array().unwrap();
    assert_eq!(&old[..], &new[..old.len()]);
    assert_eq!(old[0]["content"], "sys");
}

fn marker_from_if_enabled(body: &Value, enabled: bool) -> Option<&str> {
    if enabled {
        Some(marker_from(body))
    } else {
        assert!(!body.to_string().contains("@nova/"));
        None
    }
}

#[tokio::test]
async fn reissued_native_write_does_not_repeat_a_completed_marker() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("echo.txt");
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let destination_for_server = &destination;
    let server = async {
        let (mut a, first) = request(&listener).await;
        let arguments = json!({"path":"echo.txt","content":"first write"});
        // Interleave a native echo after the marker inside the same network
        // delivery, and then deliberately reissue it in the next response.
        let echo = json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"echo1","type":"function","function":{"name":"write","arguments":arguments.to_string()}}
        ]},"finish_reason":null}]});
        let native_done = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
        stream(
            &mut a,
            &[
                reason(&frame(marker_from(&first), 1, "write", arguments)),
                echo.clone(),
            ],
            false,
        )
        .await;
        let (mut b, next) = request(&listener).await;
        assert_eq!(tool_messages(&next).len(), 1);
        assert_eq!(
            std::fs::read_to_string(destination_for_server).unwrap(),
            "first write"
        );
        std::fs::write(destination_for_server, "sentinel against second write").unwrap();
        stream(&mut b, &[echo, native_done], true).await;
        // Implementations may fail closed or supply the model with a receipt
        // about its rejected replay. Neither path may execute the second write.
        if let Ok((mut c, _)) = timeout(Duration::from_millis(900), request(&listener)).await {
            stream(&mut c, &[final_reply("finished")], true).await;
        }
        drop(a);
    };
    let mut approvals = 0;
    let mut writes = 0;
    let mut sink = |event| match event {
        TurnEvent::PermissionRequest { reply, .. } => {
            approvals += 1;
            reply.send("once".into()).unwrap();
        }
        TurnEvent::ToolEnd { outcome, .. }
            if outcome["toolName"] == "write" && outcome["isError"] == false =>
        {
            writes += 1
        }
        _ => {}
    };
    let ((), outcome) = timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .expect("the model must not loop on a duplicate write");
    assert!(!outcome.cancelled, "{outcome:?}");
    assert_eq!((approvals, writes), (1, 1));
    assert_eq!(
        std::fs::read_to_string(destination).unwrap(),
        "sentinel against second write"
    );
}

#[tokio::test]
async fn eos_before_approval_waits_for_the_existing_ticket_then_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let (ticket_tx, ticket_rx) = tokio::sync::oneshot::channel();
    let mut ticket_tx = Some(ticket_tx);
    let mut sink = |event| {
        if let TurnEvent::PermissionRequest { reply, .. } = event {
            ticket_tx
                .take()
                .expect("only one permission request")
                .send(reply)
                .unwrap();
        }
    };
    let server = async {
        let (mut a, first) = request(&listener).await;
        let write = frame(
            marker_from(&first),
            1,
            "write",
            json!({"path":"late.txt","content":"approved after EOS"}),
        );
        stream(&mut a, &[reason(&write), final_reply("old ending")], true).await;
        drop(a);
        let approval = ticket_rx.await.unwrap();
        assert!(
            timeout(Duration::from_millis(80), listener.accept())
                .await
                .is_err(),
            "the old EOS must not cause a second model request while a ticket is unanswered"
        );
        assert!(!dir.path().join("late.txt").exists());
        approval.send("once".into()).unwrap();
        let (mut b, next) = request(&listener).await;
        assert_eq!(tool_messages(&next).len(), 1);
        assert!(!next.to_string().contains("old ending"));
        stream(&mut b, &[final_reply("after approval")], true).await;
    };
    let ((), outcome) = timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .expect("pending approval should outlive EOS, then resume");
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("late.txt")).unwrap(),
        "approved after EOS"
    );
}

#[tokio::test]
async fn cancelled_ticket_clears_the_permission_and_late_reply_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let cancel = s.cancelled.clone();
    let (ticket_tx, ticket_rx) = tokio::sync::oneshot::channel();
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    let mut ticket_tx = Some(ticket_tx);
    let mut closed_tx = Some(closed_tx);
    let mut sink = |event| match event {
        TurnEvent::PermissionRequest { id, reply, .. } => {
            ticket_tx
                .take()
                .expect("only one permission request")
                .send((id, reply))
                .unwrap();
        }
        TurnEvent::PermissionResolved { id } => {
            closed_tx
                .take()
                .expect("only one cleanup for this request")
                .send(id)
                .unwrap();
        }
        TurnEvent::ToolStart { .. } => panic!("cancelled ticket must not execute"),
        _ => {}
    };
    let server = async {
        let (mut a, first) = request(&listener).await;
        let write = frame(
            marker_from(&first),
            1,
            "write",
            json!({"path":"cancelled.txt","content":"NO"}),
        );
        stream(&mut a, &[reason(&write)], false).await;
        let (id, approval) = ticket_rx.await.unwrap();
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(closed_rx.await.unwrap(), id);
        assert!(
            approval.send("once".into()).is_err(),
            "late reply must not reopen ticket"
        );
        assert!(!dir.path().join("cancelled.txt").exists());
        drop(a);
    };
    let ((), outcome) = timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .expect("cancelled request must clean up its visible permission");
    assert!(outcome.cancelled, "{outcome:?}");
    assert!(!dir.path().join("cancelled.txt").exists());
}

#[tokio::test]
async fn one_stream_admits_at_most_eight_frames_and_ignores_oversized_records() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let server = async {
        let (mut a, first) = request(&listener).await;
        let prefix = marker_from(&first);
        let notes: String = (0..2048).map(|n| format!("{n:04x} ")).collect();
        let oversized = frame(
            prefix,
            1,
            "write",
            json!({"path":"oversized.txt","content":notes}),
        );
        let mut wire = oversized;
        for n in 1..=9 {
            let name = format!("number-{n}.txt");
            std::fs::write(dir.path().join(&name), format!("fixture no. {n}")).unwrap();
            wire.push_str(&frame(prefix, n, "read", json!({"path":name})));
        }
        stream(&mut a, &[reason(&wire)], false).await;
        let (mut b, next) = request(&listener).await;
        let receipts = tool_messages(&next);
        assert_eq!(receipts.len(), 8);
        for (n, item) in receipts.iter().enumerate() {
            assert!(item["content"]
                .to_string()
                .contains(&format!("fixture no. {}", n + 1)));
        }
        assert!(!dir.path().join("oversized.txt").exists());
        stream(&mut b, &[final_reply("finished")], true).await;
        drop(a);
    };
    let mut granted = 0;
    let mut sink = |event| {
        if let TurnEvent::PermissionRequest { reply, .. } = event {
            granted += 1;
            let _ = reply.send("reject".into());
        }
    };
    let ((), outcome) = timeout(DEADLINE, async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("go", &[])), &mut sink)
        )
    })
    .await
    .expect("bounded batches must progress");
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(granted, 0);
}

fn native_call(name: &str, args: Value) -> Value {
    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"native-1","type":"function",
        "function":{"name":name,"arguments":args.to_string()}}]},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":20,"completion_tokens":8,"total_tokens":28}})
}

#[tokio::test]
async fn ordinary_native_calls_reuse_chunked_path_predictions_in_either_scheduler() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/a.rs"),
            "first_hidden\nexpected_line\nthird_hidden\n",
        )
        .unwrap();
        let (listener, url) = fixture().await;
        let mut s = session(url, dir.path(), true);
        s.model.model.requires_reasoning_content = true;
        s.ctf_enabled = ctf;
        if ctf {
            crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
        }
        let server = async {
            let (mut a, first) = request(&listener).await;
            let args = if ctf {
                json!({"path":"src/a.rs","ranges":[[2,2]]})
            } else {
                json!({"path":"src/a.rs","offset":2,"limit":1})
            };
            stream(
                &mut a,
                &[
                    reason("See src/"),
                    reason("a.rs and src/a.rs now.\n"),
                    native_call("read", args),
                ],
                true,
            )
            .await;
            let (mut b, next) = request(&listener).await;
            let tools = tool_messages(&next);
            assert_eq!(tools.len(), 1);
            let output = tools[0]["content"].to_string();
            assert!(
                output.contains("expected_line")
                    && !output.contains("first_hidden")
                    && !output.contains("third_hidden"),
                "{output}"
            );
            assert!(next["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["reasoning_content"] == "See src/a.rs and src/a.rs now.\n"));
            assert_eq!(first["tools"], next["tools"]);
            stream(&mut b, &[final_reply("done")], true).await;
        };
        let mut stats = Value::Null;
        let mut sink = |event| {
            if let TurnEvent::Interleaved(report) = event {
                stats = report;
            }
        };
        let (_, result) = timeout(DEADLINE, async {
            tokio::join!(
                server,
                run_turn(&mut s, Some(user_message("check", &[])), &mut sink)
            )
        })
        .await
        .unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(stats["predictions"], 1);
        assert_eq!(stats["hits"], 1);
        assert_eq!(stats["native"], 1);
        assert_eq!(stats["frames"], 0);
    }
}

#[tokio::test]
async fn prediction_cannot_execute_or_reuse_an_outdated_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("src")).unwrap();
    let path = root.join("src/old.rs");
    std::fs::write(&path, "stale").unwrap();
    let mut paths = super::predict::Paths::default();
    let meter = super::overlap::Meter::default();
    paths.observe("outside /foo/secret.rs ../secret.rs .env src/../x.rs C:\\foo\\secret.rs https://x/private.rs src/old.rs:42 ",root,&meter);
    for bad in [
        "/foo/secret.rs",
        "../secret.rs",
        "src/../x.rs",
        "foo/secret.rs",
        "x/private.rs",
        ".env",
    ] {
        assert!(paths.take(&json!({"path":bad})).is_none());
    }
    let job = paths.take(&json!({"path":"src/old.rs"})).unwrap();
    timeout(DEADLINE, async {
        while !job.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&path, "changed since prediction").unwrap();
    assert!(
        super::predict::reuse(job, root, &json!({"path":"src/old.rs"}), false)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn bash_completion_interrupts_only_uncommitted_thinking_and_delivers_once() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let command = if cfg!(windows) {
        "while (!(Test-Path ready.flag)) { Start-Sleep -Milliseconds 50 }; Write-Output 'diagnostic-42'; exit 1"
    } else {
        "while [ ! -f ready.flag ]; do sleep 0.05; done; echo diagnostic-42; exit 1"
    };
    let server = async {
        let (mut a, _) = request(&listener).await;
        stream(
            &mut a,
            &[native_call("bash", json!({"command":command,"timeout":12}))],
            true,
        )
        .await;
        let (mut b, second) = request(&listener).await;
        assert!(tool_messages(&second)[0]["content"]
            .to_string()
            .contains("job_id="));
        stream(&mut b, &[reason("uncommitted-segment\n")], false).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        std::fs::write(dir.path().join("ready.flag"), "ok").unwrap();
        // Holding B open rules out delivery at normal end of generation.
        let (mut c, next) = request(&listener).await;
        let old = second["messages"].as_array().unwrap();
        let all = next["messages"].as_array().unwrap();
        assert_eq!(&all[..old.len()], old);
        assert!(!next.to_string().contains("uncommitted-segment"));
        assert_eq!(tool_messages(&next).len(), 1);
        assert_eq!(all.len(), old.len() + 1);
        let report = all.last().unwrap().to_string();
        assert!(
            report.contains("diagnostic-42") && report.contains("后台命令交付"),
            "{report}"
        );
        stream(&mut c, &[final_reply("done")], true).await;
    };
    let mut stats = Value::Null;
    let mut sink = |event| {
        if let TurnEvent::Interleaved(report) = event {
            stats = report;
        }
    };
    let (_, result) = timeout(Duration::from_secs(20), async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("build", &[])), &mut sink)
        )
    })
    .await
    .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(stats["resumes"], 1);
    assert_eq!(stats["background"], 1);
    assert!(stats["discardedTokensEstimate"].as_u64().unwrap() > 0);
    assert!(stats["overlapMs"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn slow_polaris_delivers_after_ack_without_cutting_off_an_answer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("entry.rs"),
        "pub fn polaris_same_entry() -> i32 { 42 }\n",
    )
    .unwrap();
    let (listener, url) = fixture().await;
    let mut s = session(url, dir.path(), true);
    let server = async {
        let (mut a, _) = request(&listener).await;
        stream(&mut a,&[native_call("polaris",json!({"task":"分析同模型 polaris_same_entry 实现与调用","keywords":["polaris_same_entry"],"files":["entry.rs"]}))],true).await;
        let (mut selector, query) = request(&listener).await;
        assert!(query["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("你是 Polaris"));
        let (mut b, second) = request(&listener).await;
        assert!(tool_messages(&second)[0]["content"]
            .to_string()
            .contains("正在检索"));
        let draft =
            json!({"choices":[{"index":0,"delta":{"content":"working"},"finish_reason":null}]});
        stream(&mut b, &[draft], false).await;
        tokio::time::sleep(Duration::from_millis(90)).await;
        stream(
            &mut selector,
            &[final_reply(
                r#"{"select":[{"file":"entry.rs","symbols":["polaris_same_entry"]}],"done":true}"#,
            )],
            true,
        )
        .await;
        assert!(
            timeout(Duration::from_millis(420), listener.accept())
                .await
                .is_err(),
            "a visible answer must not be cut off"
        );
        let tail = format!("data: {}\n\ndata: [DONE]\n\n", final_reply("..."));
        b.write_all(tail.as_bytes()).await.unwrap();
        let (mut c, next) = request(&listener).await;
        assert_eq!(tool_messages(&next).len(), 1);
        let history = next["messages"].to_string();
        assert!(
            history.contains("working...")
                && history.contains("后台 Polaris 交付")
                && history.contains("-> i32 { 42 }"),
            "{history}"
        );
        stream(&mut c, &[final_reply("done")], true).await;
    };
    let mut stats = Value::Null;
    let mut sink = |event| {
        if let TurnEvent::Interleaved(report) = event {
            stats = report;
        }
    };
    let (_, result) = timeout(Duration::from_secs(20), async {
        tokio::join!(
            server,
            run_turn(&mut s, Some(user_message("inspect", &[])), &mut sink)
        )
    })
    .await
    .unwrap();
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(stats["resumes"], 0);
    assert_eq!(stats["background"], 1);
}

#[test]
fn restart_budget_limits_frequent_or_expensive_interruptions() {
    let meter = super::overlap::Meter::default();
    assert!(!meter.may_resume(300, false, 2));
    assert!(meter.may_resume(300, false, 1));
    meter.latency(Duration::from_secs(4));
    assert!(!meter.may_resume(300, false, 1));
    assert!(meter.may_resume(300, true, 1));
    meter.interrupted(1000);
    meter.interrupted(1000);
    assert!(!meter.may_resume(49, true, 1));
    meter.interrupted(1);
    assert!(!meter.may_resume(1, true, 1));
}

#[test]
fn search_receipts_cannot_satisfy_dependencies_or_authorize_writes() {
    use super::background::Jobs;
    let lookup = (
        "p".to_owned(),
        "polaris".to_owned(),
        json!({"query":"test"}),
    );
    for (name, args, allowed) in [
        ("read", json!({"path":"src/file.rs"}), true),
        ("read", json!({"_after":["p"]}), false),
        ("read", json!({"_final_if":"ok"}), false),
        ("write", json!({}), false),
        ("polaris", json!({}), false),
    ] {
        assert_eq!(
            Jobs::independent(&[lookup.clone(), ("q".into(), name.into(), args)]),
            allowed
        );
    }
}

// Native provider deltas are allowed to interleave slots. Starting B is not
// proof that the earlier A has finished sending its arguments. Use real
// loopback SSE and the normal turn executor, never a fabricated tool result.
#[tokio::test]
async fn native_speculative_reads_wait_for_complete_interleaved_arguments() {
    for interleaved in [false, true] {
        for ctf in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("a.txt"), "actual-A-unique-content").unwrap();
            std::fs::write(dir.path().join("b.txt"), "actual-B-unique-content").unwrap();
            let (listener, url) = fixture().await;
            let mut s = test_session(url, dir.path().to_owned());
            s.session_id = uuid::Uuid::new_v4().to_string();
            s.model.model.reasoning = true;
            s.interleaved_tools_enabled = interleaved;
            s.ctf_enabled = ctf;
            s.tools.extend(crate::lyra::tools::tool_set(true, false, false));
            if ctf {
                crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
            }
            assert!(s.read_only);
            let server = async {
                let (mut first_socket, first) = request(&listener).await;
                stream(
                    &mut first_socket,
                    &[
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[
                            {"index":0,"id":"slot-a","type":"function","function":{"name":"read","arguments":"{\"path\":"}}
                        ]},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[
                            {"index":1,"id":"slot-b","type":"function","function":{"name":"read","arguments":"{\"path\":\"b.txt\"}"}}
                        ]},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[
                            {"index":0,"function":{"arguments":"\"a.txt\"}"}}
                        ]},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],
                            "usage":{"prompt_tokens":23,"completion_tokens":9,"total_tokens":32}}),
                    ],
                    true,
                )
                .await;
                let (mut next_socket, next) = request(&listener).await;
                let results = tool_messages(&next);
                assert_eq!(results.len(), 2, "exactly one formal receipt per native call");
                for (id, expected, forbidden) in [
                    ("slot-a", "actual-A-unique-content", "actual-B-unique-content"),
                    ("slot-b", "actual-B-unique-content", "actual-A-unique-content"),
                ] {
                    let matched: Vec<_> = results.iter().filter(|m| m["tool_call_id"] == id).collect();
                    assert_eq!(matched.len(), 1, "{id}: {results:?}");
                    let text = matched[0]["content"].to_string();
                    assert!(text.contains(expected) && !text.contains(forbidden), "{id}: {text}");
                    assert!(!text.contains("missing path") && !text.contains("__invalidJson"), "{text}");
                }
                assert_eq!(first["tools"], next["tools"], "the fast path must not rewrite tool definitions");
                let initial = first["messages"].as_array().unwrap();
                let replay = next["messages"].as_array().unwrap();
                assert_eq!(&replay[..initial.len()], &initial[..], "initial system and message cache prefix changed");
                stream(&mut next_socket, &[final_reply("done")], true).await;
            };
            let mut starts = Vec::new();
            let mut ends = Vec::new();
            let mut stats = Value::Null;
            let mut sink = |event| match event {
                TurnEvent::ToolStart { id, name, args } => {
                    assert_eq!(name, "read");
                    assert_eq!(args["path"], if id == "slot-a" { "a.txt" } else { "b.txt" });
                    starts.push(id);
                }
                TurnEvent::ToolEnd { id, outcome } => {
                    assert_eq!(outcome["isError"], false, "{id}: {outcome}");
                    ends.push(id);
                }
                TurnEvent::Interleaved(report) => stats = report,
                TurnEvent::PermissionRequest { .. } => panic!("ordinary read required an unexpected permission"),
                _ => {}
            };
            let (_, result) = timeout(DEADLINE, async {
                tokio::join!(
                    server,
                    run_turn(&mut s, Some(user_message("Read a.txt and b.txt.", &[])), &mut sink)
                )
            }).await.expect("two native reads must complete without a corrective model round");
            drop(sink);
            assert!(result.error.is_none() && !result.cancelled, "{result:?}");
            starts.sort();
            ends.sort();
            assert_eq!(starts, vec!["slot-a".to_owned(), "slot-b".to_owned()]);
            assert_eq!(ends, vec!["slot-a".to_owned(), "slot-b".to_owned()]);
            if interleaved {
                assert!(stats["native"].as_u64().is_some_and(|n| (1..=2).contains(&n)), "at least the complete independent read should reuse prefetch: {stats}");
            }
        }
    }
}

async fn native_read_pool(s: &super::Session, id: &str, args: Value) -> super::SpeculativePool {
    let mut pool = super::SpeculativePool::default();
    let mut paths = super::predict::Paths::default();
    let mut start = super::early::starter(s, s.http(), true, None);
    start(id.to_owned(), "read".to_owned(), args, &mut pool, &mut paths);
    pool
}

async fn wait_for_native_read(pool: &super::SpeculativePool, id: &str) {
    timeout(DEADLINE, async {
        loop {
            if pool.runs.get(id).is_some_and(|run| run.handle.is_finished()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("the actual prefetch read should finish");
}

#[tokio::test]
async fn native_speculative_reads_reconcile_canonical_final_calls() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "original-A-fixture-content").unwrap();
        std::fs::write(dir.path().join("b.txt"), "canonical-B-fixture-content").unwrap();
        let mut s = test_session("http://127.0.0.1:1/v1".to_owned(), dir.path().to_owned());
        s.tools.extend(crate::lyra::tools::tool_set(true, false, false));
        s.ctf_enabled = ctf;
        if ctf {
            crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
        }
        let a = json!({"path":"a.txt"});
        let b = json!({"path":"b.txt"});

        // This is a real early read from the ordinary (unmetered) scheduler,
        // followed by its separately provided canonical final call. No
        // impossible mutation of an already closed append-only JSON chunk.
        let mut stale = native_read_pool(&s, "same", a.clone()).await;
        wait_for_native_read(&stale, "same").await;
        let final_call = vec![("same".to_owned(), "read".to_owned(), b.clone())];
        stale.reconcile(&final_call);
        assert!(!stale.runs.contains_key("same"), "a completed A read cannot satisfy final B arguments");
        let (receipts, paused) =
            super::run_test_scheduler(&mut s, &final_call, &mut stale, &mut |_| {}, None).await;
        assert!(paused.is_none());
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["isError"], false, "{receipts:?}");
        assert!(receipts[0]["content"].to_string().contains("canonical-B-fixture-content"));
        assert!(!receipts[0]["content"].to_string().contains("original-A-fixture-content"));

        let mut reuse = native_read_pool(&s, "reuse", json!({"path":"a.txt","offset":1})).await;
        wait_for_native_read(&reuse, "reuse").await;
        let equivalent: Value = serde_json::from_str(r#"{"offset":1,"path":"a.txt"}"#).unwrap();
        let exact = vec![("reuse".to_owned(), "read".to_owned(), equivalent)];
        reuse.reconcile(&exact);
        assert!(reuse.runs.contains_key("reuse"), "equivalent complete arguments should be reused");
        let (receipts, paused) =
            super::run_test_scheduler(&mut s, &exact, &mut reuse, &mut |_| {}, None).await;
        assert!(paused.is_none());
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0]["content"].to_string().contains("original-A-fixture-content"));
        assert!(!reuse.runs.contains_key("reuse"));

        for canonical in [
            vec![("reject".to_owned(), "browser_view".to_owned(), json!({"screenshot":false}))],
            vec![("reject".to_owned(), "read".to_owned(), a.clone()), ("reject".to_owned(), "read".to_owned(), b.clone())],
            vec![("reject".to_owned(), "read".to_owned(), json!({"path":"a.txt","_after":[1]}))],
            vec![("reject".to_owned(), "read".to_owned(), json!({"path":"a.txt","confirm":true}))],
        ] {
            let mut pool = native_read_pool(&s, "reject", a.clone()).await;
            wait_for_native_read(&pool, "reject").await;
            pool.reconcile(&canonical);
            assert!(!pool.runs.contains_key("reject"), "must not reuse changed/ambiguous/dependent final call: {canonical:?}");
        }

        // If final arguments acquire a dependency, dispatch through the actual
        // dependency scheduler rather than using a prior incomplete result.
        let mut dependent = native_read_pool(&s, "dependent", a.clone()).await;
        wait_for_native_read(&dependent, "dependent").await;
        let chain = vec![
            ("first".to_owned(), "read".to_owned(), a.clone()),
            ("dependent".to_owned(), "read".to_owned(), json!({"path":"b.txt","_after":[1]})),
        ];
        dependent.reconcile(&chain);
        assert!(!dependent.runs.contains_key("dependent"));
        let mut finished = Vec::new();
        let (receipts, paused) = super::run_test_scheduler(
            &mut s, &chain, &mut dependent,
            &mut |event| if let TurnEvent::ToolEnd { id, .. } = event { finished.push(id) },
            None,
        ).await;
        assert!(paused.is_none());
        assert_eq!(finished, vec!["first".to_owned(), "dependent".to_owned()]);
        assert_eq!(receipts[1]["isError"], false);
        assert!(receipts[1]["content"].to_string().contains("canonical-B-fixture-content"));

        for invalid in [json!({}), json!({"path":null}), json!({"__invalidJson":"{\"path\":"})] {
            let pool = native_read_pool(&s, "invalid", invalid).await;
            assert!(pool.runs.is_empty(), "missing required path never starts speculative execution");
        }
    }
}

// A later complete read may have been speculated before the final call list
// reveals an intervening directory barrier. Reusing it after the barrier would
// attach valid content from the wrong working directory to the final receipt.
#[tokio::test]
async fn native_speculative_reads_do_not_reuse_across_final_directory_barrier() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let next = dir.path().join("next");
        std::fs::create_dir(&next).unwrap();
        std::fs::write(dir.path().join("value.txt"), "before-directory-content").unwrap();
        std::fs::write(next.join("value.txt"), "after-directory-content").unwrap();
        let mut s = test_session("http://127.0.0.1:1/v1".to_owned(), dir.path().to_owned());
        s.tools.extend(crate::lyra::tools::tool_set(true, false, true));
        s.ctf_enabled = ctf;
        if ctf {
            crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
        }
        let args = json!({"path":"value.txt"});
        let mut pool = super::SpeculativePool::default();
        let mut paths = super::predict::Paths::default();
        let mut start = super::early::starter(&s, s.http(), true, None);
        start("before".to_owned(), "read".to_owned(), args.clone(), &mut pool, &mut paths);
        start("after".to_owned(), "read".to_owned(), args.clone(), &mut pool, &mut paths);
        wait_for_native_read(&pool, "before").await;
        wait_for_native_read(&pool, "after").await;
        let calls = vec![
            ("before".to_owned(), "read".to_owned(), args.clone()),
            ("switch".to_owned(), "change_working_directory".to_owned(), json!({"path":"next"})),
            ("after".to_owned(), "read".to_owned(), args),
        ];
        pool.reconcile(&calls);
        let mut ended = Vec::new();
        let (receipts, paused) = super::run_test_scheduler(
            &mut s, &calls, &mut pool,
            &mut |event| if let TurnEvent::ToolEnd { id, .. } = event { ended.push(id) },
            None,
        ).await;
        assert!(paused.is_none());
        assert_eq!(ended, vec!["before".to_owned(), "switch".to_owned(), "after".to_owned()]);
        assert_eq!(receipts.len(), 3);
        assert!(receipts.iter().all(|receipt| receipt["isError"] == false), "{receipts:?}");
        assert!(receipts[0]["content"].to_string().contains("before-directory-content"));
        let after = receipts[2]["content"].to_string();
        assert!(after.contains("after-directory-content") && !after.contains("before-directory-content"), "{after}");
        assert_eq!(s.cwd, next);
        assert!(!pool.runs.contains_key("before"), "valid same-scope prefetch must still be consumed");
    }
}


// Exercise the real native provider loop and the exact persisted Bot report
// projection together. The payload is entirely synthetic; printed command
// examples are NEVER submitted as native tool calls.
const PRINTED_TOOL_EXAMPLE: &str = r#"[Called tool bash {"command":"synthetic command, never run","timeout":12}]"#;
const PRINTED_TOOL_WITH_EXAMPLE: &str = r#"[Called tool bash with {"command":"synthetic command, never run","timeout":12}]"#;

async fn delegated_delivery_fixture(final_text: String, delegated: bool, expected_reason: &str) {
    use crate::threads::{AgentKind, Item, Thread, ToolCall};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "fixture-A=11").unwrap();
    std::fs::write(dir.path().join("b.txt"), "fixture-B=23").unwrap();
    let (listener, url) = fixture().await;
    let mut s = test_session(url, dir.path().to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.bot_work = delegated;
    s.tools.extend(crate::lyra::tools::tool_set(true, false, false));
    let goal = "Read both synthetic files; deliver their actual values as a report.";
    let server = async {
        let (mut a, first) = request(&listener).await;
        let reads = json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"id":"read-a","type":"function","function":{"name":"read","arguments":"{\"path\":\"a.txt\"}"}},
            {"index":1,"id":"read-b","type":"function","function":{"name":"read","arguments":"{\"path\":\"b.txt\"}"}}
        ]},"finish_reason":"tool_calls"}]});
        stream(&mut a,&[reads],true).await;
        let (mut b, next) = request(&listener).await;
        let results = tool_messages(&next);
        assert_eq!(results.len(), 2);
        for (id,value) in [("read-a","fixture-A=11"),("read-b","fixture-B=23")] {
            let row=results.iter().find(|m| m["tool_call_id"]==id).expect("real read receipt");
            assert!(row["content"].to_string().contains(value));
        }
        assert_eq!(first["tools"],next["tools"]);
        let initial=first["messages"].as_array().unwrap();
        let subsequent=next["messages"].as_array().unwrap();
        assert_eq!(&subsequent[..initial.len()],initial.as_slice(),"no new prefix or extra model round");
        stream(&mut b,&[final_reply(&final_text)],true).await;
    };
    let mut starts=Vec::new();
    let mut ends=Vec::new();
    let mut answer=String::new();
    let mut sink=|event|match event {
        TurnEvent::MessageStart{..}=>answer.clear(),
        TurnEvent::TextDelta(text)=>answer.push_str(&text),
        TurnEvent::ToolStart{id,name,args}=>starts.push((id,name,args)),
        TurnEvent::ToolEnd{id,outcome}=>ends.push((id,outcome)),
        TurnEvent::PermissionRequest{..}=>panic!("a printed example is not a permission request"),
        _=>{}
    };
    let (_,outcome)=timeout(DEADLINE,async{
        tokio::join!(server,run_turn(&mut s,Some(user_message(goal,&[])),&mut sink))
    }).await.expect("the native turn ends in two model requests");
    drop(sink);
    assert!(outcome.error.is_none()&&!outcome.cancelled,"ordinary turn termination still ends normally: {outcome:?}");
    assert_eq!(answer,final_text);
    assert_eq!(starts.len(),2);
    assert_eq!(ends.len(),2);
    assert!(starts.iter().all(|(_,name,_)|name=="read"));
    assert!(ends.iter().all(|(_,outcome)|outcome["isError"]==false));
    // Project the real emitted assistant text and genuine tool receipts,
    // just as the worker's recorded thread does after normal termination.
    let mut worker=Thread::new(dir.path().display().to_string(),AgentKind::Lyra,None,None,None,false);
    worker.push_user(goal.into(),vec![]);
    for (id,result) in ends {
        let (_,name,args)=starts.iter().find(|(call,_,_)|call==&id).unwrap();
        worker.items.push(Item::Tool{id:worker.next_item_id(),ts:0,call:ToolCall{
            tool_call_id:id,title:name.clone(),kind:"read".into(),status:"completed".into(),
            parallel:false,content:result["content"].as_array().cloned().unwrap_or_default(),locations:vec![],
            raw_input:Some(args.clone()),raw_output:Some(result),
        }});
    }
    worker.items.push(Item::Assistant{ printed_tool: None,id:worker.next_item_id(),ts:0,text:answer.clone()});
    worker.push_turn(1,None,"end_turn",false);
    let report=crate::personal_bot::fixture_native_delivery_report(&worker.items,goal,delegated);
    assert_eq!(report["reason"],expected_reason,"work completion is not the same as native turn termination");
    if expected_reason=="incomplete_delivery" {
        assert_eq!(report["answer"],"");
        assert!(report["error"].as_str().is_some_and(|s|s.contains("未确认交付")));
        assert!(!report.to_string().contains("synthetic command"));
    } else {
        assert_eq!(report["answer"],answer);
    }

}

#[tokio::test]
async fn delegated_delivery_does_not_complete_after_a_printed_tool_plan() {
    delegated_delivery_fixture(
        format!("再补查刚才因转义而跳过的两小段只读检查（不涉及任何写操作）：配置A在目标目录中的引用位置、配置B是否读取旧默认值，以及这两个只读检查对应的文件标记。\n{PRINTED_TOOL_WITH_EXAMPLE}"),
        true, "incomplete_delivery").await;
}

#[tokio::test]
async fn delegated_delivery_does_not_complete_after_a_bare_printed_tool_call() {
    delegated_delivery_fixture(PRINTED_TOOL_EXAMPLE.into(), true, "incomplete_delivery").await;
}

#[tokio::test]
async fn actual_report_with_tool_example_and_ordinary_chat_complete_without_extra_sampling() {
    for (final_text, delegated) in [
        (format!("答复：两个文件均已核对，A 为11、B 为23。以下是用户要求引用的日志例子：\n{PRINTED_TOOL_WITH_EXAMPLE}"), true),
        (format!("以下是引用的日志原文：\n```text\n{PRINTED_TOOL_EXAMPLE}\n```"), true),
        (PRINTED_TOOL_EXAMPLE.to_owned(), false),
    ] {
        delegated_delivery_fixture(final_text, delegated, "end_turn").await;
    }
}

// A provider can emit an entire printed protocol record as normal text and
// finish with "stop", even though the work clearly has a next operation.
// These are real native filesystem calls through run_turn. Only HTTP/SSE
// model responses are controlled. Target tests intentionally begin red on the
// existing loop: normal turn termination is not proof of work completion.
const PRINTED_WORK_PENDING: &str =
    "A 的实际值已核实为 11。\n接下来还需要读取 B 的实际值：\n[Called tool read with {\"path\":\"b.txt\"}]";
const PRINTED_WORK_DONE: &str = "实际读取已经完成：A=11，B=23。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrintedWorkCase {
    Resume,
    Repeat,
    PlainAnswer,
    SameRoundRealCall,
}

fn printed_work_read(id: &str, file: &str) -> Value {
    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function",
        "function":{"name":"read","arguments":json!({"path":file}).to_string()}}]},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":20,"completion_tokens":8,"total_tokens":28}})
}

async fn printed_work_fixture(case: PrintedWorkCase, delegated: bool, goal: &str, printed: &str) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "fixture-A=11").unwrap();
    std::fs::write(dir.path().join("b.txt"), "fixture-B=23").unwrap();
    let (listener, url) = fixture().await;
    let mut s = test_session(url, dir.path().to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.bot_work = delegated;
    s.tools.extend(crate::lyra::tools::tool_set(true, false, false));
    let mut requests = Vec::<Value>::new();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut boundaries = 0usize;
    let mut presentation_events = Vec::new();
    let mut sink = |event| match event {
        TurnEvent::ToolStart { id, name, args } => starts.push((id, name, args)),
        TurnEvent::ToolEnd { id, outcome } => ends.push((id, outcome)),
        TurnEvent::AnswerBoundary => boundaries += 1,
        TurnEvent::PrintedToolText { source, recovery_requested } => presentation_events.push((source, recovery_requested)),
        TurnEvent::PermissionRequest { .. } => panic!("printed text cannot request tool permission"),
        _ => {}
    };

    let out = timeout(DEADLINE, async {
        let server = async {
            loop {
                let (mut socket, body) = request(&listener).await;
                assert!(!body.to_string().contains("\"printedTool\":"), "presentation metadata is never in model wire messages");
                requests.push(body);
                let n = requests.len();
                // Every later request must retain the actual original wire
                // prefix and tool declarations; the correction is a new tail,
                // not a historical rewrite or a fresh tool catalog.
                if n > 1 {
                    let first = &requests[0];
                    let next = &requests[n - 1];
                    assert_eq!(first["tools"], next["tools"]);
                    let before = first["messages"].as_array().unwrap();
                    let after = next["messages"].as_array().unwrap();
                    assert_eq!(&after[..before.len()], before.as_slice());
                    let rows = tool_messages(next);
                    assert_eq!(rows.iter().filter(|r| r["tool_call_id"] == "printed-read-a"
                        && r["content"].to_string().contains("fixture-A=11")).count(), 1);
                    if n == 3 || n == 4 {
                        assert!(after.iter().any(|m| m["role"] == "assistant"
                            && crate::lyra::history::text_content(&m["content"]) == printed),
                            "preserve the original emitted assistant content on the wire");
                    }
                }
                match n {
                    1 => stream(&mut socket, &[printed_work_read("printed-read-a", "a.txt")], true).await,
                    2 if case == PrintedWorkCase::SameRoundRealCall => {
                        let text = json!({"choices":[{"index":0,"delta":{"content":printed},"finish_reason":null}]});
                        stream(&mut socket, &[text, printed_work_read("printed-read-b", "b.txt")], true).await;
                    }
                    2 => stream(&mut socket, &[final_reply(printed)], true).await,
                    3 if case == PrintedWorkCase::Repeat || case == PrintedWorkCase::Resume => {
                        let next = &requests[2];
                        let rows = tool_messages(next);
                        assert_eq!(rows.len(), 1, "the printed B call must never create a fake execution or receipt");
                        let messages = next["messages"].as_array().unwrap();
                        assert_eq!(messages.last().unwrap()["role"], "user",
                            "the corrective instruction must be a separate appended host message");
                        assert_ne!(crate::lyra::history::text_content(&messages.last().unwrap()["content"]), goal);
                        if case == PrintedWorkCase::Repeat {
                            stream(&mut socket, &[final_reply(printed)], true).await;
                        } else {
                            stream(&mut socket, &[printed_work_read("printed-read-b", "b.txt")], true).await;
                        }
                    }
                    3 if case == PrintedWorkCase::SameRoundRealCall => {
                        let rows = tool_messages(&requests[2]);
                        assert_eq!(rows.len(), 2);
                        assert!(rows.iter().any(|r| r["tool_call_id"] == "printed-read-b"
                            && r["content"].to_string().contains("fixture-B=23")));
                        stream(&mut socket, &[final_reply(PRINTED_WORK_DONE)], true).await;
                    }
                    4 if case == PrintedWorkCase::Resume => {
                        let rows = tool_messages(&requests[3]);
                        assert_eq!(rows.len(), 2);
                        assert_eq!(rows.iter().filter(|r| r["tool_call_id"] == "printed-read-b"
                            && r["content"].to_string().contains("fixture-B=23")).count(), 1);
                        stream(&mut socket, &[final_reply(PRINTED_WORK_DONE)], true).await;
                    }
                    _ => panic!("unexpected extra model request {n} in {case:?}: {printed}"),
                }
                // Await the actual next request or actual loop termination;
                // the old red path ends immediately, rather than timing out.
            }
        };
        tokio::pin!(server);
        tokio::select! {
            out = run_turn(&mut s, Some(user_message(goal, &[])), &mut sink) => out,
            _ = &mut server => unreachable!(),
        }
    }).await.expect("actual native turn must settle; no waiting for absent red request");
    drop(sink);
    let count = requests.len();
    assert!(!serde_json::to_string(s.history.items()).unwrap().contains("\"printedTool\":"));
    let expected: Vec<_> = match case {
        PrintedWorkCase::Resume => vec![(printed.to_owned(),true)],
        PrintedWorkCase::Repeat => vec![(printed.to_owned(),true),(printed.to_owned(),false)],
        _ => vec![],
    };
    // Check the protocol behaviour first in the match below. A genuine
    // recovered turn must also produce only these typed display events.
    assert!(!out.cancelled && out.pending_confirmation.is_none(), "{out:?}");
    let ids: Vec<_> = starts.iter().map(|(id, _, _)| id.as_str()).collect();
    let genuine: Vec<_> = ends.iter().map(|(id, outcome)| {
        assert_eq!(outcome["isError"], false, "actual successful reads only: {outcome}");
        let value = if id == "printed-read-a" { "fixture-A=11" } else { "fixture-B=23" };
        assert!(crate::lyra::history::text_content(&outcome["content"]).contains(value));
        id.as_str()
    }).collect();
    assert_eq!(ids, genuine, "actual native starts and original successful receipts in order");
    assert!(starts.iter().all(|(_, name, _)| name == "read"), "never run a command parsed from printed text");
    assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "fixture-A=11");
    assert_eq!(std::fs::read_to_string(dir.path().join("b.txt")).unwrap(), "fixture-B=23");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    let assistants: Vec<_> = s.history.items().iter().filter(|m| m["role"] == "assistant")
        .map(|m| crate::lyra::history::text_content(&m["content"])).collect();
    assert!(assistants.iter().any(|t| t == printed), "original protocol text remains inspectable");
    eprintln!("PRINTED_WORK case={case:?} bot_work={delegated} posts={count} real_reads={} answer_boundaries={boundaries} error={:?}",
        ids.len(), out.error);
    match case {
        PrintedWorkCase::Resume => {
            assert_eq!(count, 4, "printed tool plan stopped a real unfinished native task instead of requesting one corrective turn");
            assert!(out.error.is_none(), "{out:?}");
            assert_eq!(ids, ["printed-read-a", "printed-read-b"]);
            assert_eq!(boundaries, 1);
            assert_eq!(assistants.last().unwrap(), PRINTED_WORK_DONE);
        }
        PrintedWorkCase::Repeat => {
            assert_eq!(count, 3, "exactly one corrective request for repeated printed protocol");
            assert_eq!(ids, ["printed-read-a"], "repeated printed text must never run as native code");
            assert!(out.error.as_ref().is_some_and(|e| !e.trim().is_empty()),
                "repeated unexecuted protocol cannot end as successful completion");
        }
        PrintedWorkCase::PlainAnswer => {
            assert_eq!(count, 2, "normal/ambiguous/quoted text must not cause corrective sampling");
            assert!(out.error.is_none(), "{out:?}");
            assert_eq!(ids, ["printed-read-a"]);
            assert_eq!(boundaries, 1);
            assert_eq!(assistants.last().unwrap(), printed);
        }
        PrintedWorkCase::SameRoundRealCall => {
            assert_eq!(count, 3, "existing structured tool flow must not get a corrective round");
            assert!(out.error.is_none(), "{out:?}");
            assert_eq!(ids, ["printed-read-a", "printed-read-b"]);
            assert_eq!(boundaries, 1);
            assert_eq!(assistants.last().unwrap(), PRINTED_WORK_DONE);
        }
    }
    assert_eq!(presentation_events, expected);

}

// Actual provider reasoning is a separate stream from assistant content.
// The UI may fold model-printed records only as text: verify the exact raw
// reasoning still arrives and that only formal, authorized MCP calls really
// hit a local JSONL MCP peer. No printed shell or Vega operation is invoked.
#[tokio::test]
async fn printed_tool_mixed_reasoning_keeps_raw_and_only_formal_mcp_executes() {
    use std::sync::{Arc, Mutex};
    use crate::lyra::mcp::{McpConfig, McpSession, ServerConfig, Transport};
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mock.mjs");
    let trace = dir.path().join("trace.jsonl");
    std::fs::write(&script, include_str!("../mcp/mock.mjs")).unwrap();
    let reasoning = [
        "I need to inspect current tasks and actual results.",
        r#"[Called tool mcp with {"op":"describe","server":"vega","tool":"list_targets"}]"#,
        r#"[Called tool mcp with {"op":"describe","server":"vega","tool":"send_message"}]"#,
        r#"[Called tool mcp with {"op":"describe","server":"vega","tool":"read_reply"}]"#,
        r#"[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_tasks"}]"#,
        r#"[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_result"}]"#,
        r#"[Called tool mcp with {"op":"call","server":"vega","tool":"list_targets","arguments":{}}]"#,
        r#"[Called tool bash with {"command":"printf ONLY_PRINTED_TEXT","timeout":60}]"#,
    ].join("\n") + "\n";
    let first = reasoning.find("[Called tool ").unwrap();
    let next = reasoning[first+1..].find("[Called tool ").unwrap() + first + 1;
    let actual = |id:&str, op:&str| {
        let args = if op == "call" { json!({"op":op,"server":"fixture","tool":"lookup","arguments":{}}) }
            else { json!({"op":op,"server":"fixture","tool":"lookup"}) };
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function",
            "function":{"name":"mcp","arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]})
    };
    let mut responses = vec![
        vec![reason(&reasoning[..first+1]),reason(&reasoning[first+1..first+9]),
            reason(&reasoning[first+9..next+7]),reason(&reasoning[next+7..]),
            actual("formal-mcp-describe","describe")],
        vec![actual("formal-mcp-call","call")],
        vec![final_reply("The actual local lookup completed.")],
    ].into_iter();
    let (url, posts) = super::tests::responding_server(3, move |_| responses.next()).await;
    let mut session = test_session(url, dir.path().to_owned());
    session.session_id = uuid::Uuid::new_v4().to_string();
    session.model.model.reasoning = true;
    session.tools.push(crate::lyra::mcp::tool());
    let mut config = McpConfig::default();
    config.servers.insert("fixture".into(), ServerConfig {
        enabled:true,
        transport:Transport::Stdio {
            command:"node".into(),
            args:vec![script.to_string_lossy().into_owned(),"normal".into(),trace.to_string_lossy().into_owned()],
            cwd:Some(dir.path().to_owned()), env:Default::default(),
        },
        startup_timeout_ms:3000,request_timeout_ms:1500,
        read_only_tools:["lookup".to_owned()].into_iter().collect(),
    });
    session.mcp_config = config.clone();
    *session.mcp.get_mut() = McpSession::new(config, dir.path().to_owned(), true).unwrap();
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_events = captured.clone();
    let emit: crate::lyra::bridge::Emit = Arc::new(move |event| sink_events.lock().unwrap().push(event.clone()));
    let usage = Mutex::new(json!({}));
    let session_id = session.session_id.clone();
    let mut sink = crate::lyra::bridge::turn_event_sink(&emit,&session_id,&usage);
    let outcome = timeout(Duration::from_secs(30), run_turn(&mut session,
        Some(user_message("Look up a value through the authorized fixture.",&[])),&mut sink)).await.unwrap();
    drop(sink);
    assert!(outcome.error.is_none() && !outcome.cancelled,"{outcome:?}");
    assert_eq!(posts.lock().unwrap().len(),3);
    let events = captured.lock().unwrap();
    let thoughts:Vec<_> = events.iter().filter(|e| e["item"]["type"]=="reasoning").collect();
    assert!(thoughts.len()>=4,"split SSE reasoning reaches the actual bridge");
    assert_eq!(thoughts.last().unwrap()["item"]["text"].as_str(),Some(reasoning.as_str()));
    assert!(thoughts.iter().all(|e| e["item"].get("printedTool").is_none()));
    assert!(!events.iter().any(|e| e["item"]["type"]=="command_execution"));
    let actual_tools:Vec<_> = events.iter().filter(|e| e["item"]["type"]=="mcp_tool_call"
        && e["item"]["status"]=="completed").collect();
    assert_eq!(actual_tools.len(),2);
    for (row,id) in actual_tools.iter().zip(["formal-mcp-describe","formal-mcp-call"]) {
        assert_eq!(row["item"]["id"],id);
        assert_eq!(row["item"]["tool"],"mcp");
        assert_ne!(row["item"]["isError"],true);
    }
    assert!(actual_tools[1]["item"]["result"].to_string().contains("called lookup"));
    let calls:Vec<_> = std::fs::read_to_string(trace).unwrap().lines()
        .map(|line|serde_json::from_str::<Value>(line).unwrap())
        .filter(|row|row["method"]=="tools/call").collect();
    assert_eq!(calls.len(),1,"printed records cannot execute a local or external tool");
    assert_eq!(calls[0]["name"],"lookup");
}

// Drive the actual provider SSE parser, native executor and protocol bridge.
// UI tests consume the same ordered cumulative-text/delta → same-ID marker
// shape, including an unmarked raw snapshot before the marker. No execution
// or history change is delegated to the frontend's transient presentation.
#[tokio::test]
async fn printed_tool_split_sse_native_bridge_orders_marker_before_recovery() {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "fixture-A=11").unwrap();
    std::fs::write(dir.path().join("b.txt"), "fixture-B=23").unwrap();
    let start = PRINTED_WORK_PENDING.find("[Called tool ").unwrap();
    let mut sequence = vec![
        vec![printed_work_read("printed-read-a", "a.txt")],
        vec![
            json!({"choices":[{"index":0,"delta":{"content":&PRINTED_WORK_PENDING[..start+1]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"content":&PRINTED_WORK_PENDING[start+1..start+9]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{"content":&PRINTED_WORK_PENDING[start+9..start+18]},"finish_reason":null}]}),
            final_reply(&PRINTED_WORK_PENDING[start+18..]),
        ],
        vec![printed_work_read("printed-read-b", "b.txt")],
        vec![final_reply(PRINTED_WORK_DONE)],
    ].into_iter();
    let (url, posts) = super::tests::responding_server(4, move |_| sequence.next()).await;
    let mut session = test_session(url, dir.path().to_owned());
    session.session_id = uuid::Uuid::new_v4().to_string();
    session.tools.extend(crate::lyra::tools::tool_set(true, false, false));
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_events = captured.clone();
    let emit: crate::lyra::bridge::Emit = Arc::new(move |event| sink_events.lock().unwrap().push(event.clone()));
    let usage = Mutex::new(json!({}));
    let session_id = session.session_id.clone();
    let mut sink = crate::lyra::bridge::turn_event_sink(&emit, &session_id, &usage);
    let goal = "实际读取 A 和 B 两个文件，给出真实值。";
    let outcome = timeout(DEADLINE, run_turn(&mut session, Some(user_message(goal, &[])), &mut sink)).await.unwrap();
    drop(sink);
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(posts.lock().unwrap().len(), 4);
    let events = captured.lock().unwrap();
    let (marked_at, marked) = events.iter().enumerate()
        .find(|(_, e)| e["item"].get("printedTool").is_some()).expect("verified marker");
    assert_eq!(events.iter().filter(|e| e["item"].get("printedTool").is_some()).count(), 1);
    let marker: crate::threads::PrintedToolPresentation =
        serde_json::from_value(marked["item"]["printedTool"].clone()).unwrap();
    assert!(marker.matches_source(PRINTED_WORK_PENDING));
    let same_row: Vec<_> = events[..marked_at].iter()
        .filter(|e| e["item"]["id"] == marked["item"]["id"]).collect();
    assert!(same_row.len() >= 4, "each scripted split emitted a cumulative snapshot");
    let prefix = &PRINTED_WORK_PENDING[..start+1];
    assert_eq!(same_row[0]["item"]["text"].as_str(), Some(prefix));
    assert_eq!(same_row.last().unwrap()["item"]["text"].as_str(), Some(PRINTED_WORK_PENDING));
    assert!(same_row.iter().all(|e| e["item"].get("printedTool").is_none()));
    assert_eq!(marked["item"]["text"].as_str(), Some(PRINTED_WORK_PENDING));
    // In this real backend ordering the old printed row must be annotated
    // before its next provider request or any terminal answer boundary.
    assert!(!events[..marked_at].iter().any(|e| e["item"]["level"] == "answer-boundary"));
    assert!(events[marked_at+1..].iter().any(|e| e["phase"] == "provider_turn"));
    assert_eq!(events.iter().filter(|e| e["item"]["level"] == "answer-boundary").count(), 1);
    let texts: Vec<_> = session.history.items().iter().filter(|m| m["role"]=="assistant")
        .map(|m| crate::lyra::history::text_content(&m["content"])).collect();
    assert!(texts.iter().any(|t| t==PRINTED_WORK_PENDING));
    assert_eq!(texts.last().map(String::as_str), Some(PRINTED_WORK_DONE));
}

#[tokio::test]
async fn printed_native_work_stop_resumes_remaining_real_read() {
    printed_work_fixture(PrintedWorkCase::Resume, false, "实际读取 A 和 B 两个文件，给出真实值。不要只给方案。", PRINTED_WORK_PENDING).await;
}

#[tokio::test]
async fn printed_native_delegated_work_stop_resumes_remaining_real_read() {
    printed_work_fixture(PrintedWorkCase::Resume, true, "实际读取 A 和 B 两个文件，给出真实值。不要只给方案。", PRINTED_WORK_PENDING).await;
}

#[tokio::test]
async fn printed_native_work_second_unexecuted_record_is_bounded_incomplete() {
    printed_work_fixture(PrintedWorkCase::Repeat, false, "实际读取 A 和 B 两个文件，给出真实值。", PRINTED_WORK_PENDING).await;
}

#[tokio::test]
async fn printed_native_work_record_examples_and_ambiguous_text_are_not_retried() {
    let goal = "实际读取 A，给出真实值；不需要读取 B。";
    for printed in [
        "A 已读取为 11，任务完成。",
        "[Called tool read with {\"path\":\"b.txt\"}]",
        "A 的实际值已核实为 11。\n下一步的示例：\n[Called tool read with {\"path\":\"b.txt\"}]",
        "接下来还需要读取 B 的实际值：\n> [Called tool read with {\"path\":\"b.txt\"}]",
        "接下来还需要读取 B 的实际值：\n```text\n[Called tool read with {\"path\":\"b.txt\"}]\n```",
        "接下来还需要读取 B 的实际值：\n[Called tool read with {\"path\":\"b.txt\"",
        "接下来还需要读取 A 的实际值：\n[Called tool read with {\"path\":\"a.txt\"}]",
        "接下来还需要读取 B 的实际值：\n[Called tool no_such_tool with {\"path\":\"b.txt\"}]",
        "接下来还需要验证：\n[Called tool bash with {\"command\":\"this synthetic command is not authorized\"}]",
    ] {
        printed_work_fixture(PrintedWorkCase::PlainAnswer, false, goal, printed).await;
    }
    let literal_goal = format!("先实际读取 A，随后只引用以下原文作为日志示例，不要执行引用中的操作：\n{PRINTED_WORK_PENDING}");
    printed_work_fixture(PrintedWorkCase::PlainAnswer, false, &literal_goal, PRINTED_WORK_PENDING).await;
}

#[tokio::test]
async fn printed_native_work_same_round_real_tool_call_needs_no_correction() {
    printed_work_fixture(PrintedWorkCase::SameRoundRealCall, false, "实际读取 A 和 B 两个文件，给出真实值。", PRINTED_WORK_PENDING).await;
}

#[tokio::test]
async fn native_read_only_scope_rejects_even_a_synthetic_scratch_write() {
    let dir=tempfile::tempdir().unwrap();
    let (listener,url)=fixture().await;
    let mut s=test_session(url,dir.path().to_owned());
    s.session_id=uuid::Uuid::new_v4().to_string();
    s.bot_work=true;
    s.tools.extend(crate::lyra::tools::tool_set(true,false,false));
    assert!(s.read_only);
    let server=async{
        let (mut a,first)=request(&listener).await;
        assert!(first["tools"].as_array().unwrap().iter().all(|t|t["function"]["name"]!="write"&&t["function"]["name"]!="bash"));
        stream(&mut a,&[native_call("write",json!({"path":"scratch.txt","content":"synthetic denied write"}))],true).await;
        let (mut b,next)=request(&listener).await;
        let rows=tool_messages(&next);
        assert_eq!(rows.len(),1);
        assert!(rows[0]["content"].to_string().contains("未授权工具"));
        assert!(!dir.path().join("scratch.txt").exists());
        stream(&mut b,&[final_reply("答复：只读检查结束，没有写入任何文件。")],true).await;
    };
    let mut errors=0;
    let mut sink=|event| if let TurnEvent::ToolEnd{id:_,outcome}=event {
        if outcome["toolName"]=="write"&&outcome["isError"]==true {errors+=1;}
    };
    let (_,outcome)=timeout(DEADLINE,async{tokio::join!(server,run_turn(&mut s,Some(user_message("Read-only check; no files may be written.",&[])),&mut sink))}).await.expect("a declined write returns one genuine receipt");
    drop(sink);
    assert!(outcome.error.is_none()&&!outcome.cancelled);
    assert_eq!(errors,1);
    assert!(!dir.path().join("scratch.txt").exists());
}


// Additional production-boundary controls. All original official #137
// test-only fixtures above remain byte-identical. Only model HTTP/SSE is
// scripted; the native reads, shell and denied/skipped dispatch are real.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrintedRecoveryControl {
    Bash,
    DeniedWrite,
    Skipped,
    NoFormalCall,
    Length,
    Cancel,
    Steer,
    NoPriorRead,
    PriorRealRead,
}

async fn printed_recovery_control(case: PrintedRecoveryControl) {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "fixture-A=11").unwrap();
    std::fs::write(dir.path().join("b.txt"), "fixture-B=23").unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    // Real short, read-only command, not a fabricated Bash result.
    let command = match &shell.kind {
        crate::lyra::prompt::ShellKind::Bash => "set -e; cat b.txt".to_string(),
        crate::lyra::prompt::ShellKind::PowerShell => "& { $ErrorActionPreference = 'Stop'; Get-Content -Raw -LiteralPath 'b.txt'; exit 0 }".to_string(),
    };
    let bash_args = json!({"command":command,"timeout":12});
    let printed = if case == PrintedRecoveryControl::Bash {
        format!("A 的实际值已核实为 11。\n接下来还需要通过终端读取 B 的实际值：\n[Called tool bash with {bash_args}]")
    } else { PRINTED_WORK_PENDING.to_owned() };
    let (listener, url) = fixture().await;
    let mut s = test_session(url, dir.path().to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.bot_work = case == PrintedRecoveryControl::Bash;
    s.read_only = case != PrintedRecoveryControl::Bash;
    if !s.read_only { s.shell = Some(shell); }
    s.tools.extend(crate::lyra::tools::tool_set(s.read_only, false, false));
    let cancel = s.cancelled.clone();
    let steer = s.steer.clone();
    let mut model_ends = 0usize;
    let mut requests = Vec::<Value>::new();
    let mut receipts = Vec::<Value>::new();
    let mut latest_boundary_count = 0usize;
    let newer = "取消旧的读取要求，只回答已经停止。";
    let mut sink = |e| match e {
        TurnEvent::MessageEnd { .. } => {
            model_ends += 1;
            if model_ends == 2 {
                if case == PrintedRecoveryControl::Cancel {
                    cancel.store(true, Ordering::SeqCst);
                } else if case == PrintedRecoveryControl::Steer {
                    steer.lock().unwrap().push_back(user_message(newer, &[]));
                }
            }
        }
        TurnEvent::ToolEnd { outcome, .. } => receipts.push(outcome),
        TurnEvent::AnswerBoundary => latest_boundary_count += 1,
        TurnEvent::PermissionRequest { .. } => panic!("textual pseudo-call must not initiate permission"),
        _ => {}
    };

    let prior = case == PrintedRecoveryControl::PriorRealRead;
    let no_prior = case == PrintedRecoveryControl::NoPriorRead;
    let goal = "实际核实 A、B 两个文件的值，只读，不修改任何文件。";
    let out = timeout(DEADLINE, async {
        let server = async {
            loop {
                let (mut socket, body) = request(&listener).await;
                requests.push(body);
                let n = requests.len();
                if prior && n <= 2 {
                    if n == 1 {
                        stream(&mut socket, &[printed_work_read("old-real-b", "b.txt")], true).await;
                    } else {
                        assert!(tool_messages(&requests[1]).iter().any(|m| m["tool_call_id"] == "old-real-b"
                            && m["content"].to_string().contains("fixture-B=23")));
                        stream(&mut socket, &[final_reply("上一轮真实读取了 B=23。")], true).await;
                    }
                    continue;
                }
                let i = if prior { n - 2 } else { n };
                if no_prior {
                    assert_eq!(i, 1);
                    stream(&mut socket, &[final_reply(&printed)], true).await;
                    continue;
                }
                match i {
                    1 => stream(&mut socket, &[printed_work_read("boundary-real-a", "a.txt")], true).await,
                    2 => {
                        let actual = tool_messages(&requests[n - 1]);
                        assert!(actual.iter().any(|m| m["tool_call_id"] == "boundary-real-a"
                            && m["content"].to_string().contains("fixture-A=11")));
                        let mut event = final_reply(&printed);
                        if case == PrintedRecoveryControl::Length {
                            event["choices"][0]["finish_reason"] = json!("length");
                        }
                        stream(&mut socket, &[event], true).await;
                    }
                    3 if case == PrintedRecoveryControl::Steer => {
                        let messages = requests[n - 1]["messages"].as_array().unwrap();
                        assert_eq!(crate::lyra::history::text_content(&messages.last().unwrap()["content"]), newer);
                        assert!(!messages.iter().any(|m| crate::lyra::history::text_content(&m["content"]) == super::printed_work::HINT));
                        stream(&mut socket, &[final_reply("已经停止。")], true).await;
                    }
                    3 if matches!(case, PrintedRecoveryControl::Bash | PrintedRecoveryControl::DeniedWrite
                        | PrintedRecoveryControl::Skipped | PrintedRecoveryControl::NoFormalCall) => {
                        let current = &requests[n - 1];
                        assert_eq!(current["tools"], requests[0]["tools"]);
                        let messages = current["messages"].as_array().unwrap();
                        assert_eq!(crate::lyra::history::text_content(&messages.last().unwrap()["content"]), super::printed_work::HINT);
                        assert_eq!(tool_messages(current).len(), 1,
                            "no fictitious B tool receipt may appear before correct formal invocation");
                        match case {
                            PrintedRecoveryControl::Bash =>
                                stream(&mut socket, &[native_call("bash", bash_args.clone())], true).await,
                            PrintedRecoveryControl::DeniedWrite => {
                                assert!(current["tools"].as_array().unwrap().iter().all(|t| t["function"]["name"] != "write"));
                                stream(&mut socket, &[native_call("write", json!({"path":"not-authorized.txt","content":"must not be written"}))], true).await;
                            }
                            PrintedRecoveryControl::Skipped =>
                                stream(&mut socket, &[native_call("read", json!({"path":"b.txt","_when":{"ok":true}}))], true).await,
                            PrintedRecoveryControl::NoFormalCall =>
                                stream(&mut socket, &[final_reply("已经完成。")], true).await,
                            _ => unreachable!(),
                        }
                    }
                    4 if matches!(case, PrintedRecoveryControl::Bash | PrintedRecoveryControl::DeniedWrite | PrintedRecoveryControl::Skipped) => {
                        let real = tool_messages(&requests[n - 1]);
                        assert_eq!(real.len(),2);
                        let second = real.iter().find(|m| m["tool_call_id"] == "native-1").unwrap();
                        let result = second["content"].to_string();
                        match case {
                            PrintedRecoveryControl::Bash => assert!(result.contains("fixture-B=23")),
                            PrintedRecoveryControl::DeniedWrite => assert!(result.contains("未授权工具")),
                            PrintedRecoveryControl::Skipped => assert!(result.contains("skipped: precondition_unmet")),
                            _ => unreachable!(),
                        }
                        let reply = if case == PrintedRecoveryControl::Bash { PRINTED_WORK_DONE } else { "尚未完成，工具操作没有实际成功。" };
                        stream(&mut socket, &[final_reply(reply)], true).await;
                    }
                    _ => panic!("Unexpected native request {n} in {case:?}"),
                }
            }
        };
        let client = async {
            if prior {
                let old = run_turn(&mut s, Some(user_message("先实际读取 B 文件。", &[])), &mut sink).await;
                assert!(old.error.is_none() && !old.cancelled, "{old:?}");
            }
            run_turn(&mut s, Some(user_message(goal, &[])), &mut sink).await
        };
        tokio::pin!(server, client);
        tokio::select! {
            outcome = &mut client => outcome,
            _ = &mut server => unreachable!(),
        }
    }).await.expect("bounded native recovery control must terminate");
    drop(sink);
    let posts = requests.len();
    let corrections = s.history.items().iter().filter(|m| m["role"] == "user"
        && crate::lyra::history::text_content(&m["content"]) == super::printed_work::HINT).count();
    assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "fixture-A=11");
    assert_eq!(std::fs::read_to_string(dir.path().join("b.txt")).unwrap(), "fixture-B=23");
    assert!(!dir.path().join("not-authorized.txt").exists());
    let genuine_a = receipts.iter().filter(|r| r["toolCallId"] == "boundary-real-a"
        && r["isError"] == false).count();
    assert_eq!(genuine_a, if no_prior { 0 } else { 1 });
    assert!(s.history.items().iter().any(|m| m["role"] == "assistant"
        && crate::lyra::history::text_content(&m["content"]) == printed),
        "original printed content stays inspectable");
    eprintln!("PRINTED_RECOVERY_BOUNDARY case={case:?} posts={posts} receipts={} corrections={corrections} boundaries={latest_boundary_count} error={:?} cancelled={}", receipts.len(), out.error, out.cancelled);
    match case {
        PrintedRecoveryControl::Bash => {
            assert_eq!(posts, 4);
            assert_eq!(corrections, 1);
            assert_eq!(receipts.len(), 2);
            assert_eq!(latest_boundary_count, 1);
            let real = &receipts[1];
            assert_eq!(real["toolName"], "bash");
            assert_eq!(real["isError"], false);
            assert_eq!(real["details"]["exitCode"], 0);
            assert!(real["details"]["jobId"].is_null());
            assert!(crate::lyra::history::text_content(&real["content"]).lines().any(|l| l.trim() == "fixture-B=23"));
            assert!(out.error.is_none() && !out.cancelled && out.pending_confirmation.is_none(), "{out:?}");
        }
        PrintedRecoveryControl::DeniedWrite | PrintedRecoveryControl::Skipped => {
            assert_eq!(posts, 4);
            assert_eq!(corrections, 1);
            assert_eq!(receipts.len(), 2);
            assert_eq!(latest_boundary_count, 0);
            let real = &receipts[1];
            if case == PrintedRecoveryControl::DeniedWrite {
                assert_eq!(real["toolName"], "write");
                assert_eq!(real["isError"], true);
            } else {
                assert_eq!(real["toolName"], "read");
                assert_eq!(real["details"]["skipped"], true);
            }
            assert_eq!(out.error.as_deref(), Some(super::printed_work::INCOMPLETE));
        }
        PrintedRecoveryControl::NoFormalCall => {
            assert_eq!(posts, 3);
            assert_eq!(corrections, 1);
            assert_eq!(receipts.len(), 1);
            assert_eq!(latest_boundary_count, 0);
            assert_eq!(out.error.as_deref(), Some(super::printed_work::INCOMPLETE));
        }
        PrintedRecoveryControl::Length => {
            assert_eq!(posts, 2);
            assert_eq!(corrections, 0);
            assert_eq!(receipts.len(), 1);
        }
        PrintedRecoveryControl::Cancel => {
            assert_eq!(posts, 2);
            assert_eq!(corrections, 0);
            assert_eq!(receipts.len(), 1);
            assert!(out.cancelled);
        }
        PrintedRecoveryControl::Steer => {
            assert_eq!(posts, 3);
            assert_eq!(corrections, 0);
            assert_eq!(receipts.len(), 1);
            assert!(out.error.is_none() && !out.cancelled);
        }
        PrintedRecoveryControl::NoPriorRead => {
            assert_eq!(posts, 1);
            assert_eq!(corrections, 0);
            assert_eq!(receipts.len(), 0);
            assert!(out.error.is_none() && !out.cancelled);
        }
        PrintedRecoveryControl::PriorRealRead => {
            assert_eq!(posts, 4);
            assert_eq!(corrections, 0);
            assert_eq!(receipts.len(), 2);
            assert_eq!(receipts[0]["toolCallId"], "old-real-b");
            assert!(out.error.is_none() && !out.cancelled);
        }
    }
}

#[tokio::test]
async fn printed_native_work_real_bash_recovers_with_actual_output_and_exit() {
    printed_recovery_control(PrintedRecoveryControl::Bash).await;
}

#[tokio::test]
async fn printed_native_work_recovery_does_not_authorize_denied_or_skipped_work_or_claim_completion() {
    for case in [PrintedRecoveryControl::DeniedWrite, PrintedRecoveryControl::Skipped,
        PrintedRecoveryControl::NoFormalCall] {
        printed_recovery_control(case).await;
    }
}

#[tokio::test]
async fn printed_native_work_recovery_does_not_override_cancel_steer_truncation_or_prior_receipt() {
    for case in [PrintedRecoveryControl::Length, PrintedRecoveryControl::Cancel,
        PrintedRecoveryControl::Steer, PrintedRecoveryControl::NoPriorRead,
        PrintedRecoveryControl::PriorRealRead] {
        printed_recovery_control(case).await;
    }
    let quoted = format!("以下是日志原文的引用：\n{PRINTED_WORK_PENDING}");
    printed_work_fixture(PrintedWorkCase::PlainAnswer, false, "读取 A，随后引用日志。", &quoted).await;
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrintedPriorCase { FullBash, PartialRead, DetachedBash, DetachedWithRead, WaitedBash, Polaris, CorrectedBackground }

async fn printed_prior_native_gate(case: PrintedPriorCase) {
    let dir = tempfile::tempdir().unwrap();
    let a = if case == PrintedPriorCase::PartialRead { "fixture-A=11\n".repeat(2101) } else { "fixture-A=11".into() };
    std::fs::write(dir.path().join("a.txt"), a).unwrap();
    std::fs::write(dir.path().join("b.txt"), "fixture-B=23").unwrap();
    std::fs::write(dir.path().join("entry.rs"), "pub fn polaris_same_entry() -> i32 { 42 }\n").unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    let full = case == PrintedPriorCase::FullBash;
    let correction_background = case == PrintedPriorCase::CorrectedBackground;
    let can_bash = matches!(case, PrintedPriorCase::FullBash | PrintedPriorCase::DetachedBash | PrintedPriorCase::DetachedWithRead
        | PrintedPriorCase::WaitedBash | PrintedPriorCase::CorrectedBackground);
    let file = if correction_background { "b.txt" } else { "a.txt" };
    let command = match &shell.kind {
        crate::lyra::prompt::ShellKind::Bash => format!("set -e; {}cat {file}",
            if full { "" } else { "sleep 11; " }),
        crate::lyra::prompt::ShellKind::PowerShell => format!("& {{ $ErrorActionPreference = 'Stop'; {}Get-Content -Raw -LiteralPath '{file}'; exit 0 }}",
            if full { "" } else { "Start-Sleep -Seconds 11; " }),
    };
    let detached = matches!(case, PrintedPriorCase::DetachedBash | PrintedPriorCase::DetachedWithRead);
    let bash = json!({"command":command,"timeout":20,"detach":detached});
    let printed = if correction_background {
        format!("A 的实际值已核实为 11。\n接下来还需要在真实终端读取 B 的值：\n[Called tool bash with {bash}]")
    } else { PRINTED_WORK_PENDING.to_owned() };
    let (listener, url) = fixture().await;
    let mut s = test_session(url, dir.path().to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.read_only = !can_bash;
    if can_bash { s.shell = Some(shell); }
    s.tools.extend(crate::lyra::tools::tool_set(s.read_only, case == PrintedPriorCase::Polaris, false));
    let mut main_posts = 0usize;
    let mut polaris_posts = 0usize;
    let mut printed_sent = false;
    let mut terminal_seen = false;
    let mut receipts = Vec::<Value>::new();
    let mut sink = |e| if let TurnEvent::ToolEnd { outcome, .. } = e { receipts.push(outcome); };

    let out = timeout(Duration::from_secs(60), async {
        let server = async {
            loop {
                let (mut socket, body) = request(&listener).await;
                if body["messages"][0]["content"].as_str().is_some_and(|text| text.starts_with("你是 Polaris")) {
                    assert_eq!(case, PrintedPriorCase::Polaris);
                    polaris_posts += 1;
                    assert_eq!(polaris_posts, 1);
                    stream(&mut socket, &[final_reply(r#"{"select":[{"file":"entry.rs","symbols":["polaris_same_entry"]}],"done":true}"#)], true).await;
                    continue;
                }
                main_posts += 1;
                let n = main_posts;
                let messages = body["messages"].as_array().unwrap();
                if n == 1 {
                    let call = match case {
                        PrintedPriorCase::FullBash | PrintedPriorCase::DetachedBash | PrintedPriorCase::WaitedBash =>
                            native_call("bash", bash.clone()),
                        PrintedPriorCase::DetachedWithRead => json!({"choices":[{"index":0,
                            "delta":{"tool_calls":[
                                {"index":0,"id":"prior-real-read","type":"function","function":{"name":"read","arguments":json!({"path":"a.txt"}).to_string()}},
                                {"index":1,"id":"native-1","type":"function","function":{"name":"bash","arguments":bash.to_string()}}
                            ]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":20,"completion_tokens":8,"total_tokens":28}}),
                        PrintedPriorCase::PartialRead | PrintedPriorCase::CorrectedBackground =>
                            printed_work_read("prior-real-read", "a.txt"),
                        PrintedPriorCase::Polaris => native_call("polaris", json!({
                            "task":"分析同模型 polaris_same_entry 实现与调用",
                            "keywords":["polaris_same_entry"],"files":["entry.rs"]
                        })),
                    };
                    stream(&mut socket, &[call], true).await;
                    continue;
                }
                let terminal = messages.iter().any(|m| {
                    let text = crate::lyra::history::text_content(&m["content"]);
                    m["role"] == "user" && text.contains("[后台命令交付]")
                        && text.lines().any(|line| line.contains("已完成] exit=0"))
                        && text.lines().any(|line| line.trim() == if correction_background { "fixture-B=23" } else { "fixture-A=11" })
                });
                terminal_seen |= terminal;

                if case == PrintedPriorCase::WaitedBash && !terminal {
                    assert!(n <= 2, "ordinary host wait must not ask the model repeatedly");
                    stream(&mut socket, &[final_reply("等待真实后台命令结束。")], true).await;
                    continue;
                }
                if !printed_sent {
                    printed_sent = true;
                    stream(&mut socket, &[final_reply(&printed)], true).await;
                    continue;
                }
                if full || correction_background {
                    if n == 3 {
                        assert_eq!(crate::lyra::history::text_content(&messages.last().unwrap()["content"]), super::printed_work::HINT);
                        assert_eq!(tool_messages(&body).len(), 1, "no executed tool record can come from text");
                        let call = if full {
                            printed_work_read("prior-real-b", "b.txt")
                        } else { native_call("bash", bash.clone()) };
                        stream(&mut socket, &[call], true).await;
                    } else if correction_background && !terminal {
                        assert_eq!(n, 4);
                        stream(&mut socket, &[final_reply("真实命令仍在运行，等待结果。")], true).await;
                    } else {
                        assert!((4..=5).contains(&n));
                        stream(&mut socket, &[final_reply(PRINTED_WORK_DONE)], true).await;
                    }
                } else {
                    panic!("ineligible prior result caused an extra model request in {case:?}");
                }
            }
        };
        tokio::pin!(server);
        tokio::select! {
            result = run_turn(&mut s, Some(user_message("实际核实文件 A、B 的值，完成必要的实际工具操作。", &[])), &mut sink) => result,
            _ = &mut server => unreachable!(),
        }
    }).await.expect("native first-evidence gate control must settle");
    drop(sink);
    if detached {
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none(),
            "detached job is not in the ordinary waitable queue");
        crate::lyra::tools::cancel_bash(&s.session_id);
    }
    assert!(out.error.is_none() && !out.cancelled && out.pending_confirmation.is_none(), "{out:?}");
    assert!(printed_sent);
    let hints = s.history.items().iter().filter(|m| m["role"] == "user"
        && crate::lyra::history::text_content(&m["content"]) == super::printed_work::HINT).count();
    assert_eq!(hints, if full || correction_background {1} else {0});
    assert_eq!(receipts.len(), if full || correction_background || case == PrintedPriorCase::DetachedWithRead {2} else {1});
    match case {
        PrintedPriorCase::FullBash => {
            assert_eq!(main_posts, 4);
            assert_eq!(receipts[0]["toolName"], "bash");
            assert_eq!(receipts[0]["details"]["exitCode"], 0);
            assert!(receipts[0]["details"]["jobId"].is_null());
            assert_eq!(receipts[1]["toolCallId"], "prior-real-b");
        }
        PrintedPriorCase::PartialRead => {
            assert_eq!(main_posts, 2);
            assert_eq!(receipts[0]["toolName"], "read");
            assert_eq!(receipts[0]["isError"], false);
            assert!(crate::lyra::history::text_content(&receipts[0]["content"]).contains("Use offset="));
        }
        PrintedPriorCase::DetachedBash | PrintedPriorCase::DetachedWithRead | PrintedPriorCase::WaitedBash => {
            let job = receipts.iter().find(|r| r["toolName"] == "bash").unwrap();
            assert_eq!(job["isError"], false);
            assert!(job["details"]["jobId"].as_u64().is_some());
            assert!(job["details"]["exitCode"].is_null());
            if case == PrintedPriorCase::DetachedWithRead {
                assert!(receipts.iter().any(|r| r["toolName"] == "read" && r["isError"] == false &&
                    crate::lyra::history::text_content(&r["content"]) == "1|fixture-A=11"));
            }
            if detached {
                assert_eq!(main_posts, 2);
                assert!(!terminal_seen);
            } else {
                assert!((2..=3).contains(&main_posts));
                assert!(terminal_seen, "real background terminal must be normally delivered");
                assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
            }
        }
        PrintedPriorCase::Polaris => {
            assert_eq!(polaris_posts, 1);
            assert_eq!(main_posts, 2);
            assert_eq!(receipts[0]["toolName"], "polaris");
            assert_eq!(receipts[0]["isError"], false);
            assert!(crate::lyra::history::text_content(&receipts[0]["content"]).contains("polaris_same_entry() -> i32 { 42 }"));
        }
        PrintedPriorCase::CorrectedBackground => {
            assert!((4..=5).contains(&main_posts));
            assert_eq!(receipts[0]["toolName"], "read");
            assert_eq!(receipts[1]["toolName"], "bash");
            assert!(receipts[1]["details"]["jobId"].as_u64().is_some());
            assert!(receipts[1]["details"]["exitCode"].is_null());
            assert!(terminal_seen, "a real corrected launch must wait for and deliver its normal actual result");
            assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
        }
    }
    eprintln!("PRINTED_PRIOR_GATE case={case:?} main_posts={main_posts} selector_posts={polaris_posts} authentic_receipts={} hints={hints} background_terminal={terminal_seen}", receipts.len());
}

#[tokio::test]
async fn printed_native_work_prior_gate_accepts_actual_terminal_bash_but_not_partial_read_or_polaris() {
    tokio::join!(
        printed_prior_native_gate(PrintedPriorCase::FullBash),
        printed_prior_native_gate(PrintedPriorCase::PartialRead),
        printed_prior_native_gate(PrintedPriorCase::Polaris),
    );
}

#[tokio::test]
async fn printed_native_work_prior_gate_rejects_actual_job_handles_and_preserves_corrected_background_delivery() {
    tokio::join!(
        printed_prior_native_gate(PrintedPriorCase::DetachedBash),
        printed_prior_native_gate(PrintedPriorCase::DetachedWithRead),
        printed_prior_native_gate(PrintedPriorCase::WaitedBash),
        printed_prior_native_gate(PrintedPriorCase::CorrectedBackground),
    );
}

#[tokio::test]
async fn printed_native_work_explicit_denial_and_literal_reference_are_not_corrected() {
    for goal in [
        "实际读取 A；不需要读取 B。",
        "实际读取 A，然后抄录工具协议，不执行所引用的操作。",
        "实际读取 A，随后引用工具协议的原文。",
        "Read A, do not read B.",
    ] {
        printed_work_fixture(PrintedWorkCase::PlainAnswer, false, goal, PRINTED_WORK_PENDING).await;
    }
    // Work request itself is positive, so the following controls exercise
    // the assistant quote/code guard independently of user-denial protection.
    for text in [
        format!("以下是引用日志原文：\n{PRINTED_WORK_PENDING}"),
        format!("<PRE>\n{PRINTED_WORK_PENDING}"),
        format!("<CODE>\n{PRINTED_WORK_PENDING}"),
        format!("```text\n{PRINTED_WORK_PENDING}"),
    ] {
        printed_work_fixture(PrintedWorkCase::PlainAnswer, false, "实际核实 A 与 B 的值。", &text).await;
    }
}

// Real native turn + controlled SSE provider + real local stdio MCP peer.
// Same 4 exact independent read calls; manual legacy retains describe/repair,
// new smart wrapper sends them once and closes without another model round.
// No external MCP, user records or commercial inference are used.
#[tokio::test]
async fn actual_native_smart_mcp_batch_reduces_model_rounds_with_identical_calls(){
    use crate::lyra::mcp::{McpConfig,McpSession,ServerConfig,Transport};
    fn batch(prefix:&str)->Value {
        let calls:Vec<_>=(0..4).map(|i|json!({"index":i,"id":format!("{prefix}-{i}"),"type":"function",
            "function":{"name":"mcp","arguments":json!({"op":"call","server":"fixture","tool":"lookup","arguments":{"query":format!("q{i}")}}).to_string()}})).collect();
        json!({"choices":[{"index":0,"delta":{"tool_calls":calls},"finish_reason":"tool_calls"}]})
    }
    fn describe_call()->Value{
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"lookup-schema","type":"function","function":{"name":"mcp",
            "arguments":json!({"op":"describe","server":"fixture","tool":"lookup"}).to_string()}}]},"finish_reason":"tool_calls"}]})
    }
    for smart in [false,true] {
        let dir=tempfile::tempdir().unwrap();
        let script=dir.path().join("mock.mjs");
        let trace=dir.path().join("trace.jsonl");
        std::fs::write(&script,include_str!("../mcp/mock.mjs")).unwrap();
        let mut round=0usize;
        let max=if smart{2}else{4};
        let (url,posts)=super::tests::responding_server(max,move |body|{
            round+=1;
            let input:Value=serde_json::from_str(body).unwrap();
            let rows=tool_messages(&input);
            match round{
                1=>Some(vec![batch("initial")]),
                2=>{
                    let actual=rows.iter().filter(|r|r["tool_call_id"].as_str().is_some_and(|id|id.starts_with("initial-"))).count();
                    assert_eq!(actual,4,"all four real native receipts reach the model");
                    if smart {
                        assert!(rows.iter().filter(|r|r["tool_call_id"].as_str().is_some_and(|id|id.starts_with("initial-"))).all(|r|r["content"].to_string().contains("called lookup")));
                        Some(vec![final_reply("Four fixture results received.")])
                    }else{
                        assert!(rows.iter().filter(|r|r["tool_call_id"].as_str().is_some_and(|id|id.starts_with("initial-"))).all(|r|r["content"].to_string().contains("not_described")));
                        Some(vec![describe_call()])
                    }
                }
                3 if !smart=>{assert!(rows.iter().any(|r|r["tool_call_id"]=="lookup-schema"&&r["content"].to_string().contains("inputSchema")));Some(vec![batch("retry")])}
                4 if !smart=>{
                    assert_eq!(rows.iter().filter(|r|r["tool_call_id"].as_str().is_some_and(|id|id.starts_with("retry-"))&&r["content"].to_string().contains("called lookup")).count(),4);
                    Some(vec![final_reply("Four fixture results received.")])
                }
                _=>None,
            }
        }).await;
        let mut s=test_session(url,dir.path().to_owned());s.session_id=uuid::Uuid::new_v4().to_string();
        s.read_only=true;
        s.tools.push(if smart{crate::lyra::mcp::smart_tool()}else{crate::lyra::mcp::tool()});
        let mut config=McpConfig::default();
        config.servers.insert("fixture".into(),ServerConfig{enabled:true,transport:Transport::Stdio{
            command:"node".into(),args:vec![script.to_string_lossy().into_owned(),"bounded_args".into(),trace.to_string_lossy().into_owned()],
            cwd:Some(dir.path().to_owned()),env:Default::default()
        },startup_timeout_ms:3000,request_timeout_ms:1500,read_only_tools:["lookup".to_owned()].into_iter().collect()});
        s.mcp_config=config.clone();
        let mut mcp=McpSession::new(config,dir.path().to_owned(),true).unwrap();mcp.set_smart_discovery(smart);*s.mcp.get_mut()=mcp;
        let began=std::time::Instant::now();
        let outcome=timeout(Duration::from_secs(25),run_turn(&mut s,Some(user_message("Get the four local fixture results.",&[])),&mut |_|{})).await.unwrap();
        assert!(outcome.error.is_none()&&!outcome.cancelled,"{outcome:?}");
        let captured=posts.lock().unwrap();assert_eq!(captured.len(),max);
        let events:Vec<Value>=std::fs::read_to_string(&trace).unwrap().lines().map(|line|serde_json::from_str(line).unwrap()).collect();
        let calls:Vec<_>=events.iter().filter(|v|v["method"]=="tools/call").collect();
        let mut queries:Vec<_>=calls.iter().map(|v|v["arguments"]["query"].as_str().unwrap().to_owned()).collect();queries.sort();
        assert_eq!(queries,(0..4).map(|i|format!("q{i}")).collect::<Vec<_>>());
        assert_eq!(calls.len(),4);assert_eq!(events.iter().filter(|v|v["method"]=="initialize").count(),1);
        assert_eq!(events.iter().filter(|v|v["method"]=="tools/list").count(),if smart{4}else{5});
        eprintln!("MCP_ROUNDS smart={smart} actual_controlled_provider_posts={} actual_tools_call={} elapsed_ms={}",captured.len(),calls.len(),began.elapsed().as_millis());
    }
}
