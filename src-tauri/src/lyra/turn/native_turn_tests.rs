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
        // Intentionally hold a fixture stream open without [DONE].
        body.len() + 20_000
    };
    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}").as_bytes())
        .await.unwrap();
}

fn session(url: String, cwd: &Path) -> super::Session {
    let mut s = test_session(url, cwd.to_owned());
    s.session_id = uuid::Uuid::new_v4().to_string();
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
async fn retired_framed_protocol_is_inert_and_formal_native_calls_still_work() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("real.txt"), "actual-native-receipt-1729").unwrap();
        let (listener, url) = fixture().await;
        let mut s = session(url, dir.path());
        s.model.model.requires_reasoning_content = true;
        s.ctf_enabled = ctf;
        if ctf { crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools); }
        let prior = user_message("previous task", &[]);
        s.history.record(prior);
        s.history.record(json!({"role":"assistant","content":[{"type":"text","text":"previous answer"}]}));
        let marker = "@nova/64ce180c-e5ff-43e7-a72d-7c7451ad7aff:";
        let pseudo = format!("{marker}{}\n", json!({"seq":1,"name":"write","arguments":{"path":"never.txt","content":"must not exist"}}));
        let server = async {
            let (mut a, first) = request(&listener).await;
            assert!(!first.to_string().contains("Nova 可选的工具请求协议"));
            assert!(!first.to_string().contains(marker));
            let messages = first["messages"].as_array().unwrap();
            assert_eq!(messages[0]["content"], "sys");
            stream(&mut a, &[reason(&pseudo), native_call("read",json!({"path":"real.txt"}))], true).await;
            let (mut b, next) = request(&listener).await;
            assert_eq!(first["tools"], next["tools"]);
            let replay = next["messages"].as_array().unwrap();
            assert_eq!(&replay[..messages.len()], &messages[..]);
            assert!(replay.iter().any(|m| m["reasoning_content"] == pseudo));
            let results = tool_messages(&next);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0]["tool_call_id"], "native-1");
            assert!(results[0]["content"].to_string().contains("actual-native-receipt-1729"));
            stream(&mut b, &[final_reply("done")], true).await;
        };
        let mut starts = 0;
        let mut ends = 0;
        let mut thought = String::new();
        let mut sink = |event| match event {
            TurnEvent::ToolStart {name, ..} => { assert_eq!(name, "read"); starts+=1; }
            TurnEvent::ToolEnd {outcome,..} => { assert_eq!(outcome["isError"], false); ends+=1; }
            TurnEvent::ThinkingDelta(text) => thought.push_str(&text),
            TurnEvent::PermissionRequest {..} => panic!("pseudo text must never request approval"),
            _ => {}
        };
        let (_, outcome) = timeout(DEADLINE, async {
            tokio::join!(server, run_turn(&mut s, Some(user_message("read actual fixture",&[])), &mut sink))
        }).await.expect("two ordinary formal requests; no text protocol restart");
        drop(sink);
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        assert_eq!((starts,ends),(1,1));
        assert!(thought.contains(&pseudo));
        assert!(!dir.path().join("never.txt").exists());
    }
}

fn native_call(name: &str, args: Value) -> Value {
    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"native-1","type":"function",
        "function":{"name":name,"arguments":args.to_string()}}]},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":20,"completion_tokens":8,"total_tokens":28}})
}

#[tokio::test]
async fn ordinary_native_reads_preserve_reasoning_and_line_selection_in_either_scheduler() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/a.rs"),
            "first_hidden\nexpected_line\nthird_hidden\n",
        )
        .unwrap();
        let (listener, url) = fixture().await;
        let mut s = session(url, dir.path());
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
        let mut starts = 0;
        let mut ends = 0;
        let mut sink = |event| match event {
            TurnEvent::ToolStart { name, .. } => { assert_eq!(name, "read"); starts += 1; }
            TurnEvent::ToolEnd { outcome, .. } => { assert_eq!(outcome["isError"], false); ends += 1; }
            TurnEvent::PermissionRequest { .. } => panic!("ordinary read unexpectedly required permission"),
            _ => {}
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
        drop(sink);
        assert!(!result.cancelled);
        assert_eq!((starts, ends), (1, 1));
    }
}

// Native provider deltas are allowed to interleave slots. Starting B is not
// proof that the earlier A has finished sending its arguments. Use real
// loopback SSE and the normal turn executor, never a fabricated tool result.
#[tokio::test]
async fn native_speculative_reads_wait_for_complete_parallel_arguments() {
    for ctf in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "actual-A-unique-content").unwrap();
        std::fs::write(dir.path().join("b.txt"), "actual-B-unique-content").unwrap();
        let (listener, url) = fixture().await;
        let mut s = test_session(url, dir.path().to_owned());
        s.session_id = uuid::Uuid::new_v4().to_string();
        s.model.model.reasoning = true;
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
    }
}

async fn native_read_pool(s: &super::Session, id: &str, args: Value) -> super::SpeculativePool {
    let mut pool = super::SpeculativePool::default();
    let mut start = super::early::starter(s, s.http(), true);
    start(id.to_owned(), "read".to_owned(), args, &mut pool);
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
            super::run_test_scheduler(&mut s, &final_call, &mut stale, &mut |_| {}).await;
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
            super::run_test_scheduler(&mut s, &exact, &mut reuse, &mut |_| {}).await;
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
        let mut start = super::early::starter(&s, s.http(), true);
        start("before".to_owned(), "read".to_owned(), args.clone(), &mut pool);
        start("after".to_owned(), "read".to_owned(), args.clone(), &mut pool);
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

const PROVIDER_ENVELOPE:&str=concat!(
    "[Called tool read with {\"path\":\"a.txt\"}]\n",
    "[Called tool read with {\"path\":\"b.txt\"}]\n",
    "[Called tool read with {\"path\":\"c.txt\"}]\n",
    "[Called tool mcp with {\"op\":\"describe\",\"server\":\"fixture\",\"tool\":\"lookup\"}]\n",
    "[Called tool mcp with {\"op\":\"call\",\"server\":\"fixture\",\"tool\":\"lookup\",\"arguments\":{}}]\n",
    "[Called tool bash with {\"command\":\"echo NEVER_EXECUTE_PRINTED\",\"timeout\":60}]"
);
fn envelope_events(source:&str,formal:Option<Value>)->Vec<Value>{
    // Arbitrarily fragmented prefix and JSON on actual provider SSE.
    let mut events=Vec::new();
    let mut chunks=source.as_bytes().chunks(7).peekable();
    while let Some(chunk)=chunks.next(){
        let text=std::str::from_utf8(chunk).unwrap();
        if chunks.peek().is_none()&&formal.is_none(){events.push(final_reply(text));}
        else{events.push(json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}));}
    }
    if let Some(formal)=formal{events.push(formal);}
    events
}
fn envelope_mcp_call(id:&str)->Value{
    json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function",
        "function":{"name":"mcp","arguments":json!({"op":"call","server":"fixture","tool":"lookup","arguments":{}}).to_string()}}]},"finish_reason":"tool_calls"}]})
}
fn configure_envelope_mcp(s:&mut super::Session,dir:&Path)->std::path::PathBuf{
    use crate::lyra::mcp::{McpConfig,McpSession,ServerConfig,Transport};
    let script=dir.join("mock.mjs");let trace=dir.join("trace.jsonl");
    std::fs::write(&script,include_str!("../mcp/mock.mjs")).unwrap();
    s.tools.push(crate::lyra::mcp::smart_tool());
    let mut config=McpConfig::default();
    config.servers.insert("fixture".into(),ServerConfig{enabled:true,
        transport:Transport::Stdio{command:"node".into(),args:vec![script.to_string_lossy().into_owned(),"normal".into(),trace.to_string_lossy().into_owned()],
            cwd:Some(dir.to_owned()),env:Default::default()},
        startup_timeout_ms:3000,request_timeout_ms:1500,read_only_tools:["lookup".to_owned()].into_iter().collect()});
    s.mcp_config=config.clone();let mut mcp=McpSession::new(config,dir.to_owned(),true).unwrap();mcp.set_smart_discovery(true);*s.mcp.get_mut()=mcp;
    trace
}

#[tokio::test]
async fn provider_envelope_first_round_mixed_six_repairs_through_real_formal_calls_without_raw_flash(){
    use std::sync::{Arc,Mutex};
    let dir=tempfile::tempdir().unwrap();
    for (f,v) in [("a.txt","actual-A"),("b.txt","actual-B"),("c.txt","actual-C")]{std::fs::write(dir.path().join(f),v).unwrap();}
    let mut sequence=vec![envelope_events(PROVIDER_ENVELOPE,None),
        vec![printed_work_read("genuine-a","a.txt")],
        vec![envelope_mcp_call("genuine-mcp")],vec![final_reply("actual evidence delivered")]].into_iter();
    let (url,posts)=super::tests::responding_server(4,move |_|sequence.next()).await;
    let mut s=session(url,dir.path());let trace=configure_envelope_mcp(&mut s,dir.path());
    let captured=Arc::new(Mutex::new(Vec::<Value>::new()));let copy=captured.clone();
    let emit:crate::lyra::bridge::Emit=Arc::new(move|event|copy.lock().unwrap().push(event.clone()));
    let usage=Mutex::new(json!({}));let session_id=s.session_id.clone();
    let mut sink=crate::lyra::bridge::turn_event_sink(&emit,&session_id,&usage);
    let outcome=timeout(Duration::from_secs(30),run_turn(&mut s,Some(user_message("Read the fixtures and perform the actual lookup.",&[])),&mut sink)).await.unwrap();
    drop(sink);assert!(outcome.error.is_none()&&!outcome.cancelled,"{outcome:?}");
    let posts=posts.lock().unwrap();assert_eq!(posts.len(),4,"old path stops at the initial unexecuted group");
    let posts:Vec<Value>=posts.iter().map(|body|serde_json::from_str(body).expect("captured provider POST is JSON")).collect();
    let initial=posts[0]["messages"].as_array().unwrap();
    let repaired=posts[1]["messages"].as_array().unwrap();
    assert_eq!(&repaired[..initial.len()],initial.as_slice());assert_eq!(posts[0]["tools"],posts[1]["tools"]);
    assert!(tool_messages(&posts[1]).is_empty(),"printed records cannot become receipts");
    assert!(repaired.iter().any(|m|m["role"]=="assistant"&&crate::lyra::history::text_content(&m["content"])==PROVIDER_ENVELOPE));
    assert_eq!(repaired.last().unwrap()["role"],"user");
    let actual=tool_messages(&posts[3]);assert_eq!(actual.len(),2);
    assert!(actual.iter().any(|r|r["tool_call_id"]=="genuine-a"&&r["content"].to_string().contains("actual-A")));
    assert!(actual.iter().any(|r|r["tool_call_id"]=="genuine-mcp"&&r["content"].to_string().contains("called lookup")));
    let events=captured.lock().unwrap();
    let marked:Vec<_>=events.iter().filter(|e|e["item"]["printedTool"]["version"]==2).collect();
    assert_eq!(marked.len(),2);
    assert_eq!(marked[0]["item"]["printedTool"]["recordCount"],6);
    assert_eq!(marked[0]["item"]["printedTool"]["recoveryRequested"],false);
    assert_eq!(marked[1]["item"]["printedTool"]["recoveryRequested"],true);
    assert!(marked.iter().all(|e|e["item"]["text"]==PROVIDER_ENVELOPE&&e["item"]["protocolTextVerified"]==true));
    assert!(!events.iter().any(|e|e["item"]["type"]=="agent_message"&&e["item"]["text"].as_str().is_some_and(|v|v.starts_with('['))
        &&e["item"].get("printedTool").is_none()),"no partial or complete unmarked command snapshot");
    assert!(!events.iter().any(|e|e["item"]["type"]=="command_execution"));
    let call_count=std::fs::read_to_string(trace).unwrap().lines().filter_map(|line|serde_json::from_str::<Value>(line).ok())
        .filter(|row|row["method"]=="tools/call").count();
    assert_eq!(call_count,1);
    assert!(s.history.items().iter().any(|m|m["role"]=="assistant"&&crate::lyra::history::text_content(&m["content"])==PROVIDER_ENVELOPE));
    assert!(!serde_json::to_string(s.history.items()).unwrap().contains("\"printedTool\":"));
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum EnvelopeCase{Repeat,Literal,SameRoundFormal,ThoughtAnswer,ThoughtOnly,Malformed}
#[tokio::test]
async fn provider_envelope_controls_finish_once_preserve_literal_and_repair_only_when_needed(){
    for case in [EnvelopeCase::Repeat,EnvelopeCase::Literal,EnvelopeCase::SameRoundFormal,
        EnvelopeCase::ThoughtAnswer,EnvelopeCase::ThoughtOnly,EnvelopeCase::Malformed]{
        let dir=tempfile::tempdir().unwrap();std::fs::write(dir.path().join("a.txt"),"actual-A").unwrap();
        let source=match case{
            EnvelopeCase::ThoughtAnswer=>"<thinking>outer <thinking>inner</thinking> done</thinking>\nOrdinary result.".to_owned(),
            EnvelopeCase::ThoughtOnly=>"<thinking>unfinished answer</thinking>\n \r\n".to_owned(),
            EnvelopeCase::Malformed=>"[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool unknown with {}]".to_owned(),
            _=>PROVIDER_ENVELOPE.to_owned()
        };
        let mut responses=vec![envelope_events(&source,(case==EnvelopeCase::SameRoundFormal).then(||printed_work_read("genuine-a","a.txt")))];
        match case{
            EnvelopeCase::Repeat=>responses.push(envelope_events(&source,None)),
            EnvelopeCase::SameRoundFormal|EnvelopeCase::ThoughtOnly=>responses.push(vec![final_reply("Ordinary final answer.")]),
            _=>{}
        }
        let count=responses.len();let mut sequence=responses.into_iter();
        let (url,posts)=super::tests::responding_server(count,move |_|sequence.next()).await;
        let mut s=session(url,dir.path());s.tools.push(crate::lyra::mcp::smart_tool());
        let goal=if case==EnvelopeCase::Literal{"Quote the tool protocol as a literal example; do not execute."}else{"Answer the original request."};
        let mut markers=Vec::new();let mut visible=String::new();let mut starts=Vec::new();
        let mut sink=|e|match e{
            TurnEvent::ProtocolText{source,recovery_requested,records,thinking,..}=>markers.push((source,recovery_requested,records,thinking)),
            TurnEvent::TextDelta(delta)=>visible.push_str(&delta),
            TurnEvent::ToolStart{id,..}=>starts.push(id),
            _=>{}
        };
        let outcome=timeout(DEADLINE,run_turn(&mut s,Some(user_message(goal,&[])),&mut sink)).await.unwrap();
        drop(sink);assert_eq!(posts.lock().unwrap().len(),count,"{case:?}");
        assert!(!outcome.cancelled,"{case:?}");
        if case==EnvelopeCase::Repeat{
            assert!(outcome.error.is_some());assert!(starts.is_empty());assert_eq!(markers.len(),3);
            assert_eq!(markers.iter().filter(|m|m.1).count(),1);
        }else{
            assert!(outcome.error.is_none(),"{case:?} {outcome:?}");
            match case{
                EnvelopeCase::Literal|EnvelopeCase::Malformed=>{assert!(markers.is_empty());assert_eq!(visible,source);}
                EnvelopeCase::SameRoundFormal=>{assert_eq!(markers.len(),1);assert!(!markers[0].1);assert_eq!(starts,["genuine-a"]);}
                EnvelopeCase::ThoughtAnswer=>{assert_eq!(markers.len(),1);assert!(!markers[0].1&&markers[0].3);assert_eq!(visible,"\nOrdinary result.");}
                EnvelopeCase::ThoughtOnly=>{assert_eq!(markers.len(),2);assert!(markers[1].1);assert_eq!(visible,"Ordinary final answer.");assert!(starts.is_empty());}
                _=>unreachable!(),
            }
        }
        // The history display helper trims whitespace; compare the exact
        // canonical text parts, including the thought-only trailing newline.
        assert!(s.history.items().iter().any(|m|m["role"]=="assistant"&&m["content"].as_array().is_some_and(|parts|
            parts.iter().filter(|p|p["type"]=="text").filter_map(|p|p["text"].as_str()).collect::<Vec<_>>().join("\n")==source)));
    }
}

#[tokio::test]
async fn provider_envelope_textual_thought_projection_uses_actual_anthropic_and_responses_streams(){
    let source="<thinking>upstream wrapper</thinking>\nActual ordinary answer.";
    for api in ["anthropic-messages","openai-responses"]{
        let dir=tempfile::tempdir().unwrap();
        let mut events=if api=="anthropic-messages"{vec![
            json!({"type":"message_start","message":{"usage":{"input_tokens":10}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})
        ]}else{vec![]};
        for chunk in source.as_bytes().chunks(5){
            let text=std::str::from_utf8(chunk).unwrap();
            events.push(if api=="anthropic-messages"{json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})}
                else{json!({"type":"response.output_text.delta","output_index":0,"delta":text})});
        }
        if api=="anthropic-messages"{events.extend([
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":20}}),
            json!({"type":"message_stop"})
        ]);}else{events.push(json!({"type":"response.completed","response":{"status":"completed","store":false,"output":[
            {"type":"message","id":"msg_fixture","content":[{"type":"output_text","text":source}]}
        ],"usage":{"input_tokens":10,"output_tokens":20}}}));}
        let mut response=Some(events);
        let (url,posts)=super::tests::responding_server(1,move |_|response.take()).await;
        let mut s=session(url,dir.path());s.model.model.api=api.into();
        let mut markers=Vec::new();let mut raw_deltas=String::new();
        let mut sink=|event|match event{
            TurnEvent::ProtocolText{source,end,records,thinking,recovery_requested,replace_visible,..}=>markers.push((source,end,records,thinking,recovery_requested,replace_visible)),
            TurnEvent::TextDelta(delta)=>raw_deltas.push_str(&delta),
            _=>{}
        };
        let outcome=timeout(DEADLINE,run_turn(&mut s,Some(user_message("Give the actual answer.",&[])),&mut sink)).await.unwrap();
        drop(sink);assert!(outcome.error.is_none()&&!outcome.cancelled,"{api} {outcome:?}");
        assert_eq!(posts.lock().unwrap().len(),1);assert_eq!(raw_deltas,"\nActual ordinary answer.");assert_eq!(markers.len(),1);
        let mark=&markers[0];assert_eq!(mark.0,source);assert_eq!(&mark.0[mark.1..],"\nActual ordinary answer.");
        assert_eq!(mark.2,0);assert!(mark.3&&!mark.4&&mark.5);
        assert!(s.history.items().iter().any(|m|m["role"]=="assistant"&&crate::lyra::history::text_content(&m["content"])==source));
    }
}

#[tokio::test]
async fn provider_envelope_authoritative_responses_without_text_delta_still_repairs_first_round(){
    let dir=tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"),"actual-A").unwrap();
    let printed="[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool read with {\"path\":\"b.txt\"}]";
    let terminal=|output:Value|json!({"type":"response.completed","response":{"status":"completed","store":false,"output":output,
        "usage":{"input_tokens":10,"output_tokens":20}}});
    let message=|text:&str|json!([{"type":"message","id":"msg_fixture","content":[{"type":"output_text","text":text}]}]);
    let mut responses=vec![vec![terminal(message(printed))],vec![terminal(json!([
        {"type":"function_call","call_id":"real-read","id":"fc_real","name":"read","arguments":"{\"path\":\"a.txt\"}"}
    ]))],vec![json!({"type":"response.output_text.delta","output_index":0,"delta":"Actual final answer."}),terminal(message("Actual final answer."))]].into_iter();
    let (url,posts)=super::tests::responding_server(3,move |_|responses.next()).await;
    let mut s=session(url,dir.path());s.model.model.api="openai-responses".into();
    let mut markers=Vec::new();let mut starts=Vec::new();
    let mut sink=|event|match event{
        TurnEvent::ProtocolText{source,recovery_requested,replace_visible,..}=>markers.push((source,recovery_requested,replace_visible)),
        TurnEvent::ToolStart{id,..}=>starts.push(id),
        _=>{}
    };
    let outcome=timeout(DEADLINE,run_turn(&mut s,Some(user_message("Read the actual fixture.",&[])),&mut sink)).await.unwrap();
    drop(sink);assert!(outcome.error.is_none()&&!outcome.cancelled,"{outcome:?}");
    assert_eq!(posts.lock().unwrap().len(),3);assert_eq!(starts,["real-read|fc_real"]);
    assert_eq!(markers,vec![(printed.into(),false,false),(printed.into(),true,false)]);
    assert!(s.history.items().iter().any(|m|m["role"]=="assistant"&&crate::lyra::history::text_content(&m["content"])==printed));
}

#[tokio::test]
async fn provider_envelope_correction_cannot_repeat_previously_attempted_real_mcp(){
    let dir=tempfile::tempdir().unwrap();
    let printed="[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool read with {\"path\":\"b.txt\"}]";
    let mut responses=vec![vec![envelope_mcp_call("first-call")],envelope_events(printed,None),vec![envelope_mcp_call("repeat-call")]].into_iter();
    let (url,posts)=super::tests::responding_server(3,move |_|responses.next()).await;
    let mut s=session(url,dir.path());let trace=configure_envelope_mcp(&mut s,dir.path());
    let mut starts=Vec::new();let mut sink=|event|if let TurnEvent::ToolStart{id,..}=event{starts.push(id);};
    let outcome=timeout(Duration::from_secs(30),run_turn(&mut s,Some(user_message("Perform one actual lookup and read the fixtures.",&[])),&mut sink)).await.unwrap();
    drop(sink);assert_eq!(posts.lock().unwrap().len(),3);
    assert!(outcome.error.is_some(),"a previously sent operation cannot be retried merely to repair output");
    assert_eq!(starts,["first-call"]);
    let count=std::fs::read_to_string(trace).unwrap().lines().filter_map(|line|serde_json::from_str::<Value>(line).ok())
        .filter(|row|row["method"]=="tools/call").count();
    assert_eq!(count,1);
}

#[tokio::test]
async fn provider_envelope_anti_replay_survives_real_read_until_actual_new_user_goal(){
    let dir=tempfile::tempdir().unwrap();std::fs::write(dir.path().join("a.txt"),"actual-A").unwrap();
    let printed="[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool read with {\"path\":\"b.txt\"}]";
    let mut responses=vec![
        vec![envelope_mcp_call("first-wire-call")],
        envelope_events(printed,None),
        vec![printed_work_read("real-read","a.txt")],
        vec![envelope_mcp_call("late-repeat")],
        vec![envelope_mcp_call("authorized-new-goal")],
        vec![final_reply("The newly requested lookup completed.")]
    ].into_iter();
    let (url,posts)=super::tests::responding_server(6,move |_|responses.next()).await;
    let mut s=session(url,dir.path());let trace=configure_envelope_mcp(&mut s,dir.path());
    let mut starts=Vec::new();let mut sink=|event|if let TurnEvent::ToolStart{id,..}=event{starts.push(id);};
    let first=timeout(Duration::from_secs(30),run_turn(&mut s,Some(user_message("Perform one actual lookup and read the fixture.",&[])),&mut sink)).await.unwrap();
    assert!(first.error.is_some(),"a real read restores protocol, not permission to repeat an already-sent lookup");
    assert_eq!(posts.lock().unwrap().len(),4);
    let count=||std::fs::read_to_string(&trace).unwrap().lines().filter_map(|line|serde_json::from_str::<Value>(line).ok())
        .filter(|row|row["method"]=="tools/call").count();
    assert_eq!(count(),1);
    let second=timeout(Duration::from_secs(30),run_turn(&mut s,Some(user_message("I now explicitly request a new actual lookup.",&[])),&mut sink)).await.unwrap();
    drop(sink);
    assert!(second.error.is_none()&&!second.cancelled,"{second:?}");
    assert_eq!(posts.lock().unwrap().len(),6);
    assert_eq!(starts,["first-wire-call","real-read","authorized-new-goal"]);
    assert_eq!(count(),2,"new user goal retains ordinary native authorization");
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
    // The user explicitly requires read-only work. Use the real single read
    // command the existing read-only classifier admits, not a compound shell
    // wrapper that it conservatively rejects. The receipt must still prove
    // actual stdout, process exit 0 and no background job.
    let command = match &shell.kind {
        crate::lyra::prompt::ShellKind::Bash => "cat b.txt".to_string(),
        crate::lyra::prompt::ShellKind::PowerShell => "Get-Content -Raw -LiteralPath 'b.txt'".to_string(),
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
                            PrintedRecoveryControl::Bash => assert!(result.contains("fixture-B=23"), "expected real Bash output, got {result}"),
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


// Native execution, not a fake job: actual shell crosses the normal 10s yield
// and blocks on a file until the output arrives through the user's turn event.
// The local SSE provider is deliberately quiet until the genuine exit.
#[tokio::test]
async fn actual_native_bash_output_wakes_ui_without_extra_provider_or_poll_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "echo launch >> launched; while [ ! -f stage-ready ]; do sleep 0.02; done; printf 'native-stage-output\\n'; while [ ! -f release ]; do sleep 0.02; done; printf 'native-terminal-output\\n'"
    } else {
        "Add-Content -LiteralPath launched -Value launch; while (!(Test-Path stage-ready)) { Start-Sleep -Milliseconds 20 }; Write-Output native-stage-output; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }; Write-Output native-terminal-output"
    };
    let stage_ready = dir.path().join("stage-ready");
    let (url, posts) = super::tests::responding_server(3, {
        let mut round = 0;
        move |body| {
            round += 1;
            match round {
                1 => Some(vec![native_call("bash", json!({"command":command,"timeout":30}))]),
                2 => {
                    // A real launch receipt already reached the provider after
                    // the 10s yield. Only then allow the process to print.
                    let request:Value = serde_json::from_str(body).unwrap();
                    assert!(tool_messages(&request).iter().any(|row| row["content"].to_string().contains("job_id=")));
                    std::fs::write(&stage_ready, "").unwrap();
                    Some(vec![final_reply("等待实际命令结果。")])
                },
                3 => {
                    let request:Value = serde_json::from_str(body).unwrap();
                    let delivered = request["messages"].as_array().unwrap().iter().filter(|message| {
                        let text = crate::lyra::history::text_content(&message["content"]);
                        message["role"]=="user" && text.contains("[后台命令交付]") && text.contains("exit=0") && text.contains("native-terminal-output")
                    }).count();
                    assert_eq!(delivered, 1);
                    Some(vec![final_reply("真实命令已结束。")])
                }
                _ => None,
            }
        }
    }).await;
    let mut s = test_session(url, dir.path().to_path_buf());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.read_only = false;
    s.ctf_enabled = false;
    s.shell = Some(shell);
    s.tools.extend(crate::lyra::tools::tool_set(false, false, false));
    let release = dir.path().join("release");
    let mut launches = 0;
    let mut stage = 0;
    let mut terminal_events = 0;
    let mut sink = |event| match event {
        TurnEvent::ToolStart { name, .. } if name == "bash" => launches += 1,
        TurnEvent::AwaitingBackground { output, done: false, .. } if output.contains("native-stage-output") && !output.contains("native-terminal-output") => {
            stage += 1;
            assert_eq!(posts.lock().unwrap().len(), 2, "progress must not itself ask the model");
            std::fs::write(&release, "").unwrap();
        }
        TurnEvent::AwaitingBackground { done: true, .. } => terminal_events += 1,
        _ => {}
    };
    let outcome = timeout(Duration::from_secs(40), run_turn(&mut s,Some(user_message("运行一次命令并依据真实退出汇报。",&[])),&mut sink)).await.unwrap();
    drop(sink);
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(launches,1);
    assert_eq!(stage,1,"actual output delivered before process is released");
    assert_eq!(terminal_events,1);
    assert_eq!(std::fs::read_to_string(dir.path().join("launched")).unwrap().lines().count(),1);
    assert_eq!(posts.lock().unwrap().len(),3);
    assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    eprintln!("BASH_NATIVE_TURN actual launches={launches} stage_events={stage} terminal_events={terminal_events} model_posts=3 explicit_polls=0");
}

#[tokio::test]
async fn actual_native_bash_ready_foreground_detach_returns_before_yield_and_does_not_wait_for_exit() {
    let dir = tempfile::tempdir().unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "echo launch >> launches; printf 'NOVA_READY http://localhost:1234\n'; while [ ! -f release ]; do sleep 0.02; done"
    } else {
        "Add-Content -LiteralPath launches -Value launch; Write-Output 'NOVA_READY http://localhost:1234'; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }"
    };
    let (url, posts) = super::tests::responding_server(2, {
        let mut round = 0;
        move |body| {
            round += 1;
            if round == 1 {
                return Some(vec![native_call("bash", json!({
                    "command":command, "timeout":25, "detach":true, "ready_when":"NOVA_READY "
                }))]);
            }
            let req: Value = serde_json::from_str(body).unwrap();
            assert!(tool_messages(&req).iter().any(|row| {
                let text = row["content"].to_string();
                text.contains("指定就绪条件已命中") && text.contains("NOVA_READY http://localhost:1234")
            }));
            assert!(!req["messages"].as_array().unwrap().iter().any(|message| {
                message["role"] == "user" && message["content"].to_string().contains("[后台命令就绪通知]")
            }), "foreground observation must not be delivered a second time");
            Some(vec![final_reply("服务已输出明确就绪信号。")])
        }
    }).await;
    let mut s = test_session(url, dir.path().to_path_buf());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.read_only = false;
    s.ctf_enabled = false;
    s.shell = Some(shell);
    s.tools.extend(crate::lyra::tools::tool_set(false, false, false));
    let outcome = timeout(Duration::from_secs(9), run_turn(&mut s, Some(user_message("启动服务，等它给出地址后汇报；保持服务运行。", &[])), &mut |_| {})).await.expect("无需等 10 秒 yield 或退出");
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert_eq!(posts.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(dir.path().join("launches")).unwrap().lines().count(), 1);
    let id = s.history.items().iter().find_map(|m| m["details"]["jobId"].as_u64()).unwrap();
    assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none(), "readiness consumes only its own detach obligation");
    std::fs::write(dir.path().join("release"), "").unwrap();
    assert_eq!(timeout(Duration::from_secs(5), crate::lyra::tools::watch_bash_job(&s.session_id,id)).await.unwrap().unwrap(), crate::lyra::tools::BackgroundExit::Exited);
    assert!(crate::lyra::tools::take_finished_bash(&s.session_id).await.is_none());
}

#[tokio::test]
async fn actual_native_bash_ready_background_wakes_once_only_when_declared_line_matches() {
    let dir = tempfile::tempdir().unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "echo launch >> launches; while [ ! -f stage ]; do sleep 0.02; done; printf 'ordinary-noise-xyz\n'; while [ ! -f mark ]; do sleep 0.02; done; printf 'NOVA_READY http://localhost:1234\n'; while [ ! -f again ]; do sleep 0.02; done; printf 'NOVA_READY repeated\n'; while [ ! -f release ]; do sleep 0.02; done"
    } else {
        "Add-Content -LiteralPath launches -Value launch; while (!(Test-Path stage)) { Start-Sleep -Milliseconds 20 }; Write-Output 'ordinary-noise-xyz'; while (!(Test-Path mark)) { Start-Sleep -Milliseconds 20 }; Write-Output 'NOVA_READY http://localhost:1234'; while (!(Test-Path again)) { Start-Sleep -Milliseconds 20 }; Write-Output 'NOVA_READY repeated'; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }"
    };
    let independent = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "sleep 0.5; echo checked"
    } else {
        "Start-Sleep -Milliseconds 500; Write-Output checked"
    };
    let stage = dir.path().join("stage");
    let again = dir.path().join("again");
    let (url, posts) = super::tests::responding_server(4, {
        let mut round = 0;
        move |body| {
            round += 1;
            let req: Value = serde_json::from_str(body).unwrap();
            let readiness: Vec<String> = req["messages"].as_array().unwrap().iter().filter_map(|message| {
                let text = crate::lyra::history::text_content(&message["content"]);
                (message["role"]=="user" && text.starts_with("[后台命令就绪通知]")).then_some(text)
            }).collect();
            match round {
                1 => Some(vec![native_call("bash", json!({"command":command,"timeout":35,"detach":true,"ready_when":"NOVA_READY "}))]),
                2 => {
                    assert!(readiness.is_empty());
                    assert!(tool_messages(&req).iter().any(|row| row["content"].to_string().contains("job_id=")));
                    std::fs::write(&stage, "").unwrap();
                    Some(vec![final_reply("等待明确的就绪条件。")])
                }
                3 => {
                    assert_eq!(readiness.len(), 1);
                    assert!(readiness[0].contains("NOVA_READY http://localhost:1234"));
                    assert!(!readiness[0].contains("ordinary-noise-xyz"));
                    std::fs::write(&again, "").unwrap();
                    let mut call = native_call("bash",json!({"command":independent,"timeout":5}));
                    call["choices"][0]["delta"]["tool_calls"][0]["id"] = json!("native-independent");
                    Some(vec![call])
                }
                4 => {
                    assert_eq!(readiness.len(), 1, "repeated matching output must not trigger another notice");
                    assert!(!readiness[0].contains("repeated"));
                    assert!(!req["messages"].as_array().unwrap().iter().any(|message| {
                        message["role"] == "user" && message["content"].to_string().contains("[后台命令交付]")
                    }), "detached service has no automatic terminal receipt");
                    Some(vec![final_reply("就绪后完成独立检查，服务仍在运行。")])
                }
                _ => None
            }
        }
    }).await;
    let mut s = test_session(url, dir.path().to_path_buf());
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.read_only = false;
    s.ctf_enabled = false;
    s.shell = Some(shell);
    s.tools.extend(crate::lyra::tools::tool_set(false, false, false));
    let mark = dir.path().join("mark");
    let mut saw_ordinary = false;
    let mut sink = |event| {
        if let TurnEvent::AwaitingBackground { output, done:false, .. } = event {
            if output.contains("ordinary-noise-xyz") && !saw_ordinary {
                saw_ordinary = true;
                assert_eq!(posts.lock().unwrap().len(), 2, "ordinary output must not wake inference");
                std::fs::write(&mark, "").unwrap();
            }
        }
    };
    let outcome = timeout(Duration::from_secs(45), run_turn(&mut s, Some(user_message("等服务输出明确地址，再完成检查，保持服务运行。",&[])), &mut sink)).await.unwrap();
    drop(sink);
    assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
    assert!(saw_ordinary);
    assert_eq!(std::fs::read_to_string(dir.path().join("launches")).unwrap().lines().count(), 1);
    assert_eq!(posts.lock().unwrap().len(), 4);
    let id = s.history.items().iter().find_map(|m| m["details"]["jobId"].as_u64()).unwrap();
    let notices: Vec<&Value> = s.history.items().iter().filter(|m| {
        m["role"]=="user" && crate::lyra::history::text_content(&m["content"]).starts_with("[后台命令就绪通知]")
    }).collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["hostAdvisorInput"]["kind"], "host");
    assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    std::fs::write(dir.path().join("release"), "").unwrap();
    assert_eq!(timeout(Duration::from_secs(5),crate::lyra::tools::watch_bash_job(&s.session_id,id)).await.unwrap().unwrap(), crate::lyra::tools::BackgroundExit::Exited);
    assert!(crate::lyra::tools::take_finished_bash(&s.session_id).await.is_none());
}

#[tokio::test]
async fn actual_native_bash_ready_joins_already_needed_independent_request_without_extra_post() {
    let dir = tempfile::tempdir().unwrap();
    let shell = crate::lyra::prompt::detect_shell();
    let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "while [ ! -f start ]; do sleep 0.02; done; printf 'NOVA_READY http://localhost:1234\n'; : > emitted; while [ ! -f release ]; do sleep 0.02; done"
    } else {
        "while (!(Test-Path start)) { Start-Sleep -Milliseconds 20 }; Write-Output 'NOVA_READY http://localhost:1234'; New-Item -Path emitted -ItemType File | Out-Null; while (!(Test-Path release)) { Start-Sleep -Milliseconds 20 }"
    };
    let independent = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
        "while [ ! -f emitted ]; do sleep 0.02; done; sleep 0.8; echo INDEPENDENT_RESULT"
    } else {
        "while (!(Test-Path emitted)) { Start-Sleep -Milliseconds 20 }; Start-Sleep -Milliseconds 800; Write-Output INDEPENDENT_RESULT"
    };
    let start = dir.path().join("start");
    let (url, posts) = super::tests::responding_server(3, {
        let mut round=0;
        move |body| {
            round += 1;
            let req:Value=serde_json::from_str(body).unwrap();
            let notices:Vec<String>=req["messages"].as_array().unwrap().iter().filter_map(|m| {
                let text=crate::lyra::history::text_content(&m["content"]);
                (m["role"]=="user" && text.starts_with("[后台命令就绪通知]")).then_some(text)
            }).collect();
            match round {
                1=>Some(vec![native_call("bash",json!({"command":command,"timeout":35,"detach":true,"ready_when":"NOVA_READY "}))]),
                2=>{
                    assert!(notices.is_empty());
                    std::fs::write(&start,"").unwrap();
                    let mut call=native_call("bash",json!({"command":independent,"timeout":10}));
                    call["choices"][0]["delta"]["tool_calls"][0]["id"]=json!("independent-next");
                    Some(vec![call])
                }
                3=>{
                    assert_eq!(notices.len(),1);
                    assert!(notices[0].contains("NOVA_READY http://localhost:1234"));
                    assert!(tool_messages(&req).iter().any(|m|m["content"].to_string().contains("INDEPENDENT_RESULT")));
                    Some(vec![final_reply("独立检查和就绪信号均收到。")])
                }
                _=>None,
            }
        }
    }).await;
    let mut s=test_session(url,dir.path().to_owned());
    s.session_id=uuid::Uuid::new_v4().to_string();
    s.read_only=false;
    s.ctf_enabled=false;
    s.shell=Some(shell);
    s.tools.extend(crate::lyra::tools::tool_set(false,false,false));
    let out=timeout(Duration::from_secs(40),run_turn(&mut s,Some(user_message("启动服务，并同时完成独立检查；保持服务运行。",&[])),&mut |_|{})).await.unwrap();
    assert!(out.error.is_none()&&!out.cancelled,"{out:?}");
    assert_eq!(posts.lock().unwrap().len(),3);
    assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    let id=s.history.items().iter().find_map(|m|m["details"]["jobId"].as_u64()).unwrap();
    std::fs::write(dir.path().join("release"),"").unwrap();
    assert_eq!(timeout(Duration::from_secs(5),crate::lyra::tools::watch_bash_job(&s.session_id,id)).await.unwrap().unwrap(),crate::lyra::tools::BackgroundExit::Exited);
    assert!(crate::lyra::tools::take_finished_bash(&s.session_id).await.is_none());
}
