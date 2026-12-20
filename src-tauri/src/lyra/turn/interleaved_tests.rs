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
