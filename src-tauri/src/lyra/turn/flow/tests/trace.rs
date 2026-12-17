use super::*;

fn read(path: &str) -> Value {
    json!({"tool":"read","args":{"path":path,"limit":1}})
}

fn files(dir: &std::path::Path) {
    for name in ["a","b","c","d","e","f","g"] {
        std::fs::write(dir.join(format!("{name}.txt")),format!("proof-{name}\nprivate-second-line")).unwrap();
    }
}

const TASK: &str = "读取 a.txt、b.txt、c.txt、d.txt、e.txt、f.txt 的首行";

async fn run(s: &mut Session, q: &str, requests: Vec<Vec<Value>>) -> (Vec<String>, Vec<String>) {
    let mut replies = requests.into_iter().map(model_calls);
    provider(s, q, move |_| replies.next().unwrap_or_else(|| text_reply("summary"))).await
}

// The same policy in every mode. There is no preset number of turns or
// knowledge of Flow. Request the first missing observation and stop when done.
async fn collect_evidence(s: &mut Session, q: &str) -> (Vec<String>, Vec<String>) {
    let q_owned = q.to_owned();
    provider(s, q, move |body| {
        let wire: Value = serde_json::from_str(body).unwrap();
        let messages = wire["messages"].to_string();
        for name in ["a","b","c","d","e","f","g"] {
            let path = format!("{name}.txt");
            if q_owned.contains(&path) && !messages.contains(&format!("proof-{name}")) {
                let mut response = model_calls(vec![read(&path)])?;
                response[0]["choices"][0]["delta"]["tool_calls"][0]["id"] = json!(format!("read_{name}"));
                return Some(response);
            }
        }
        text_reply("summary")
    }).await
}

pub(super) async fn provider(s: &mut Session, q: &str, respond: impl FnMut(&str) -> Option<Vec<Value>> + Send + 'static)
    -> (Vec<String>, Vec<String>)
{
    let (url, captured) = crate::lyra::turn::tests::responding_server(10, respond).await;
    s.model.model.base_url = url;
    let mut reads = vec![];
    let out = run_turn(s, Some(user_message(q, &[])), &mut |event| {
        if let TurnEvent::ToolStart { name, args, .. } = event {
            if name == "read" { reads.push(args["path"].as_str().unwrap().to_owned()); }
        }
    }).await;
    assert!(out.error.is_none(), "{out:?}");
    let bodies = captured.lock().unwrap().clone();
    (bodies, reads)
}

fn book(dir: &std::path::Path) -> String {
    let path = std::fs::read_dir(dir.join("sessions/.flow-learn-v1")).unwrap()
        .flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "json")).unwrap();
    std::fs::read_to_string(path).unwrap()
}

pub(super) fn legacy(dir: &std::path::Path) -> Session {
    let mut s = learning_session(dir);
    s.tools = crate::lyra::turn::tests::test_session(String::new(),dir.into()).tools;
    s.tools.extend(tools::tool_set(false, false, false));
    assert!(!enabled(&s.tools));
    s
}

#[tokio::test]
async fn off_before_and_after_learning_has_identical_wire_messages_and_no_book_writes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let paths = ["a.txt","b.txt","c.txt","d.txt","e.txt","f.txt"];
    let (before, calls) = collect_evidence(&mut legacy(dir), TASK).await;
    assert_eq!(calls, paths);
    assert_eq!(before.len(),7);
    assert!(!dir.join("sessions/.flow-learn-v1").exists());

    let mut cold = learning_session(dir);
    let (requests, calls) = collect_evidence(&mut cold,TASK).await;
    assert_eq!(calls, paths, "shadow verification must not repeat any tool");
    assert_eq!(requests.len(),3);
    let flow = cold.history.items().iter().find(|m| m["toolName"] == "flow").unwrap();
    assert_eq!(flow["details"]["trace"]["observed"],2);
    assert_eq!(flow["details"]["calls"],4);
    for letter in ["a","b","c","d","e","f"] {
        assert!(requests.last().unwrap().contains(&format!("proof-{letter}")));
    }
    assert!(!requests.last().unwrap().contains("private-second-line"));
    let stored = book(dir);
    assert!(!stored.contains("a.txt") && !stored.contains("proof-") && !stored.contains("summary"));
    let (after, calls) = collect_evidence(&mut legacy(dir), TASK).await;
    assert_eq!(calls,paths);
    assert_eq!(before.len(),after.len());
    for (old, new) in before.iter().zip(after) {
        let old: Value = serde_json::from_str(old).unwrap();
        let new: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(old["tools"], new["tools"]);
        assert_eq!(old["messages"], new["messages"]);
        assert!(!new["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "flow"));
    }
    assert_eq!(stored,book(dir));
    let mut warm = learning_session(dir);
    std::fs::write(dir.join("c.txt"),"updated-proof-c").unwrap();
    let (requests, calls) = collect_evidence(&mut warm,&TASK.replace("f.txt","g.txt")).await;
    assert_eq!(calls,["a.txt","b.txt","c.txt","d.txt","e.txt","g.txt"]);
    assert_eq!(requests.len(),1);
    assert!(requests[0].contains("updated-proof-c") && requests[0].contains("proof-g"));
    assert!(!requests[0].contains("proof-f") && !requests[0].contains("1|proof-c"));
}

#[tokio::test]
async fn producer_rebinds_from_current_result_and_refuses_outside_or_ambiguous_lists() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let q = "逐个读取清单 index.json 中所有文件的首行";
    let list = || vec![json!({"tool":"read","args":{"path":"index.json"}})];
    let index = dir.join("index.json");
    std::fs::write(&index,r#"{"files":["a.txt","b.txt","c.txt","d.txt"]}"#).unwrap();
    let (requests, calls) = run(&mut learning_session(dir),q,
        vec![list(),vec![read("a.txt"),read("b.txt")]]).await;
    assert_eq!(calls,["index.json","a.txt","b.txt","c.txt","d.txt"]);
    assert!(requests.last().unwrap().contains("proof-d"));
    std::fs::write(&index,r#"{"files":["e.txt","g.txt","f.txt"]}"#).unwrap();
    let (requests,calls) = run(&mut learning_session(dir),q,vec![list()]).await;
    assert_eq!(calls,["index.json","e.txt","g.txt","f.txt"]);
    assert!(!requests[0].contains("proof-"));
    assert!(!requests[1].contains("proof-d") && requests[1].contains("proof-g"));
    for path in ["../e.txt",".env","credentials.txt","a.txt","missing.txt"] {
        std::fs::write(&index,json!(["a.txt","b.txt",path]).to_string()).unwrap();
        let (_, calls) = run(&mut learning_session(dir),q,vec![list(),vec![read("a.txt"),read("b.txt")]]).await;
        assert_eq!(calls,["index.json","a.txt","b.txt"]);
    }
}

#[tokio::test]
async fn mixed_shapes_restrictions_steering_and_cost_block_automatic_work() {
    for case in ["range", "exclude", "steer", "duplicate", "large", "effect", "budget", "ambiguous"] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        files(dir);
        let mut s = learning_session(dir);
        let mut state = State::default();
        let q = match case {
            "exclude" => format!("{TASK}，不要读 c.txt"),
            "ambiguous" => "读取 a.txt、b.txt 的首行，结果保存为 c.txt".to_owned(),
            _ => TASK.to_owned(),
        };
        if case == "budget" { s.max_tool_rounds = Some(2); }
        assert!(!begin(&mut state,&mut s,&q).await);
        let mut second = read(if case == "duplicate" { "a.txt" } else { "b.txt" });
        if case == "large" { std::fs::write(dir.join("d.txt"),"x".repeat(25*1024)).unwrap(); }
        if case == "range" { second["args"]["limit"] = json!(2); }
        for mut call in [read("a.txt"),second] {
            call["action"] = json!("call");
            assert_eq!(invoke(&mut state,&mut s,call).await["isError"],false);
        }
        if case == "effect" {
            let write = json!({"action":"call","tool":"write","args":{"path":"other.txt","content":"other"}});
            invoke(&mut state,&mut s,write).await;
        }
        if case == "steer" { s.steer.lock().unwrap().push_back(user_message("暂停",&[])); }
        state.advance(&mut s,&mut |_|panic!("{case}")).await;
        assert!(!s.history.items().iter().any(|m| m["novaLearn"] == true), "{case}");
    }
}

#[tokio::test]
async fn repeated_automatic_work_cools_down_in_the_next_session() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let pair = || vec![read("a.txt"),read("b.txt")];
    let (_, calls) = run(&mut learning_session(dir),TASK,vec![pair(),vec![read("c.txt"),read("d.txt")]]).await;
    assert_eq!(calls.len(),8);
    assert!(book(dir).contains("\"cooldown\":true"));
    let (_,calls) = run(&mut learning_session(dir),TASK,vec![pair()]).await;
    assert_eq!(calls,["a.txt","b.txt"]);
}

#[tokio::test]
async fn manifest_ranges_are_live_parameters_and_missing_ranges_are_grouped_once() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    files(dir);
    let q = "按照清单 index.json 逐个查看所有指定片段";
    let index = dir.join("index.json");
    let list = || vec![json!({"tool":"read","args":{"path":"index.json"}})];
    let row = |name: &str,n: u64| json!({"path":format!("{name}.txt"),"offset":n,"limit":1});
    let first = vec![row("a",1), row("b",2), row("c",2), row("d",1)];
    std::fs::write(&index,json!(first).to_string()).unwrap();
    let samples = first[..2].iter().map(|r|json!({"tool":"read","args":r})).collect();
    let mut s = learning_session(dir);
    let (_, calls) = run(&mut s,q,vec![list(),samples]).await;
    assert_eq!(calls,["index.json","a.txt","b.txt","c.txt","d.txt"]);
    let result = s.history.items().iter().find(|r| r["toolName"] == "flow").unwrap();
    let data = body(result);
    assert_eq!(data["results"][0]["value"]["text"],"2|private-second-line");
    assert!(data["results"][1]["value"]["text"].as_str().unwrap().starts_with("1|proof-d"));

    let next = vec![row("c",1), row("e",8), row("f",9)];
    std::fs::write(&index,json!(next).to_string()).unwrap();
    let mut s = learning_session(dir);
    let (requests,calls) = run(&mut s,q,vec![list()]).await;
    assert_eq!(calls,["index.json","c.txt","e.txt","f.txt"]);
    assert_eq!(requests.len(),2);
    let result = s.history.items().iter().find(|r| r["toolName"] == "flow").unwrap();
    assert_eq!(result["details"]["status"],"partial");
    let data = body(result);
    assert_eq!(data["review"]["read_failed"],json!(["e.txt","f.txt"]));
    assert!(data["results"][0]["value"]["text"].as_str().unwrap().starts_with("1|proof-c"));
    assert!(book(dir).contains("\"cooldown\":true"));
}

#[tokio::test]
async fn local_search_needs_an_exact_complete_manifest_and_matching_live_ranges() {
    for count in [3,4] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        files(dir);
        let mut s = learning_session(dir);
        let mut state = State::default();
        assert!(!begin(&mut state,&mut s,"逐个核对所有匹配文件中命中的片段").await);
        let text = format!("Polaris\n文件清单（{count} 个文件）：\n- a.txt: 1-1\n- b.txt: 2-2\n- c.txt: 2-2\n");
        let result = json!({"isError":false,"content":[{"type":"text","text":text}]});
        let search = ("s".to_owned(),"polaris".to_owned(),json!({}));
        let lesson = state.lesson.as_mut().unwrap();
        lesson.group(&s,std::slice::from_ref(&search),std::slice::from_ref(&result));
        lesson.native(&s,&search,&result);
        for (path,line) in [("a.txt",1),("b.txt",2)] {
            let call = json!({"action":"call","tool":"read","args":{"path":path,"offset":line,"limit":1}});
            invoke(&mut state,&mut s,call).await;
        }
        let mut extra = vec![];
        state.advance(&mut s,&mut |e| {
            if let TurnEvent::ToolStart { name,args,.. } = e {
                if name == "read" { extra.push(args); }
            }
        }).await;
        if count == 3 {
            assert_eq!(extra,vec![json!({"path":"c.txt","offset":2,"limit":1})]);
        } else {
            assert!(extra.is_empty());
        }
    }
}

#[tokio::test]
async fn ordinary_reads_finish_short_tails_in_one_automatic_script_and_keep_explicit_limits() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    for i in 0..4 {
        std::fs::write(dir.join(format!("part-{i}.txt")),format!("{}tail-proof-{i}","a\n".repeat(2000))).unwrap();
    }
    // Identical reactive model in both modes. Ask for the first missing
    // piece of evidence, never mention Flow or provide a continuation.
    let policy=|raw:&str| {
        let wire:Value=serde_json::from_str(raw).unwrap();
        let messages=wire["messages"].to_string();
        if !messages.contains("part-0.txt") {
            return model_calls((0..4).map(|i|json!({"tool":"read","args":{"path":format!("part-{i}.txt")}})).collect());
        }
        for i in 0..4 {
            if !messages.contains(&format!("tail-proof-{i}")) {
                return model_calls(vec![json!({"tool":"read","args":{"path":format!("part-{i}.txt"),"offset":2001}})]);
            }
        }
        text_reply("done")
    };
    let q="核对报表的最后一项";
    let (off,reads)=provider(&mut legacy(dir),q,policy).await;
    assert_eq!(off.len(),6);
    assert_eq!(reads.len(),8);
    let mut on=learning_session(dir);
    let (wire,reads)=provider(&mut on,q,policy).await;
    assert_eq!(wire.len(),2);
    assert_eq!(reads.len(),8);
    assert_eq!(on.history.items().iter().filter(|m|m["toolName"]=="flow").count(),1);
    for i in 0..4 {
        assert!(wire[1].contains(&format!("tail-proof-{i}")));
    }
    let (wire,reads)=run(&mut learning_session(dir),"check a limited slice",vec![vec![read("part-0.txt")]]).await;
    assert_eq!(reads.len(),1);
    assert!(!wire.last().unwrap().contains("tail-proof-0"));
}

#[tokio::test]
async fn numbered_search_expands_only_current_verified_in_scope_hits_and_never_repeats() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    std::fs::create_dir(dir.join("docs")).unwrap();
    std::fs::write(dir.join("docs/a.txt"),"alpha\nneedle\nproof-a").unwrap();
    std::fs::write(dir.join("docs/b.txt"),"beta\nneedle\nproof-b").unwrap();
    std::fs::write(dir.join("docs/secret.txt"),"needle\nprivate").unwrap();
    std::fs::write(dir.join("outside.txt"),"needle\nprivate").unwrap();
    let mut s=learning_session(dir);
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"核对资料里提到的约定").await);
    let calls:Vec<Call>=vec![
        ("x".into(),"read".into(),json!({"path":"intro.txt"})),
        ("y".into(),"bash".into(),json!({"command":"rg -n needle docs"})),
    ];
    let mut out=text_outcome("docs/a.txt:2:needle\ndocs/b.txt:2:needle\ndocs/secret.txt:1:needle\noutside.txt:1:needle\ndocs/../outside.txt:1:needle",false);
    out.details=Some(json!({"exitCode":0}));
    let results=vec![finish("x","read",text_outcome("1|guide",false),&mut |_|{}),finish("y","bash",out,&mut |_|{})];
    for _ in 0..2 {
        state.observe_batch(&s,&calls,&results);
        state.advance(&mut s,&mut |_|{}).await;
    }
    let runs:Vec<_>=s.history.items().iter().filter(|v|v["toolName"]=="flow").collect();
    assert_eq!(runs.len(),1);
    let reply=text_content(&runs[0]["content"]);
    assert!(reply.contains("proof-a") && reply.contains("proof-b") && !reply.contains("private"),"{reply}");
    assert_eq!(runs[0]["details"]["calls"],2);
    assert_eq!(runs[0]["details"]["trace"]["source"],"follow");
}

#[tokio::test]
async fn foreground_script_delivers_last_job_before_sampling_again() {
    // Keep the second command alive until the host waiter starts. A status-only
    // model response is necessary on the legacy path and avoidable with Flow.
    for (enabled,mixed) in [(true,false),(false,false),(true,true),(false,true)] {
        let root=tempfile::tempdir().unwrap();
        let dir=root.path();
        let mut s=if enabled {learning_session(dir)} else {legacy(dir)};
        let tid=uuid::Uuid::new_v4().to_string();
        s.nova_thread_id=Some(tid.clone());
        let gate=match s.shell.as_ref().unwrap().kind {
            crate::lyra::prompt::ShellKind::Bash =>
                "while [ ! -f release ]; do sleep 0.05; done; echo finished-once",
            crate::lyra::prompt::ShellKind::PowerShell =>
                "while (!(Test-Path release)) { Start-Sleep -Milliseconds 50 }; Write-Output finished-once",
        };
        if mixed { std::fs::write(dir.join("notes.txt"),"read-once").unwrap(); }
        let mut first=true;
        let (url,bodies)=crate::lyra::turn::tests::responding_server(5,move |raw| {
            if std::mem::take(&mut first) {
                let mut calls=vec![
                    json!({"tool":"bash","args":{"command":"echo checked"}}),
                    json!({"tool":"bash","args":{"command":gate,"timeout":30}}),
                ];
                if mixed { calls.push(json!({"tool":"read","args":{"path":"notes.txt"}})); }
                return model_calls(calls);
            }
            if raw.contains("[后台命令交付]") {text_reply("done")} else {text_reply("waiting")}
        }).await;
        s.model.model.base_url=url;
        let mut starts=0;
        let out=run_turn(&mut s,Some(user_message("verify the result",&[])),&mut |event| {
            match event {
                TurnEvent::Waiting(Some(_)) => std::fs::write(dir.join("release"),"ok").unwrap(),
                TurnEvent::ToolStart { .. } => starts+=1,
                _=>{}
            }
        }).await;
        assert!(out.error.is_none(),"{out:?}");
        assert_eq!(starts,if mixed {3} else {2});
        let sent=bodies.lock().unwrap();
        assert_eq!(sent.len(),if enabled {2} else {3});
        assert!(sent.last().unwrap().contains("[后台命令交付]"));
        assert_eq!(s.history.items().iter().filter(|v|v["role"]=="user"
            && text_content(&v["content"]).contains("finished-once")).count(),1);
        if enabled {
            let summary=monitor::inspect(&tid,0).unwrap();
            assert_eq!(summary["scripts"],if mixed {0} else {1});
            assert_eq!(summary["chains"],if mixed {0} else {1});
        } else {
            assert!(monitor::inspect(&tid,0).is_none());
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn opening_search_then_one_read_continues_without_a_learn_match() {
    use std::os::unix::fs::PermissionsExt;
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    std::fs::create_dir(dir.join("docs")).unwrap();
    for k in ["a","b","c","d"] {
        std::fs::write(dir.join(format!("docs/{k}.txt")),format!("needle\nproof-{k}\n")).unwrap();
    }
    // The CI image does not need ripgrep. Emulate exactly this one numbered
    // search with grep against the actual files, without changing global PATH.
    let exe=dir.join("search-shell");
    std::fs::write(&exe,r#"#!/bin/sh
[ "$1" = "-c" ] && [ "$2" = "rg -n needle docs" ] || exit 2
exec grep -nH needle docs/*.txt
"#).unwrap();
    std::fs::set_permissions(&exe,std::fs::Permissions::from_mode(0o700)).unwrap();
    for enabled in [false,true] {
        let mut s=if enabled {learning_session(dir)} else {legacy(dir)};
        s.shell.as_mut().unwrap().program=exe.to_string_lossy().into_owned();
        let (sent,mut reads)=provider(&mut s,"继续",|body| {
            let request:Value=serde_json::from_str(body).unwrap();
            let log=request["messages"].to_string();
            if !log.contains("docs/a.txt:1:needle") {
                return model_calls(vec![json!({"tool":"bash","args":{"command":"rg -n needle docs"}})]);
            }
            for k in ["a","b","c","d"] {
                if !log.contains(&format!("proof-{k}")) {
                    return model_calls(vec![json!({"tool":"read","args":{"path":format!("docs/{k}.txt")}})]);
                }
            }
            text_reply("done")
        }).await;
        reads.sort();
        assert_eq!(reads,["docs/a.txt","docs/b.txt","docs/c.txt","docs/d.txt"]);
        assert_eq!(sent.len(),if enabled {3} else {6});
        assert!(!sent[1].contains("proof-"),"a search by itself must not start extra reads");
        assert!(sent.last().unwrap().contains("proof-d"));
        assert!(!dir.join("sessions/.flow-learn-v1").exists());
        assert_eq!(s.history.items().iter().filter(|m|m["toolName"]=="flow").count(),
            if enabled {1} else {0});
    }
}

#[tokio::test]
async fn opening_search_expires_on_mismatch_steer_or_explicit_scope() {
    for case in ["mismatch","steer","scope","unrelated","expired","limited"] {
        let root=tempfile::tempdir().unwrap();
        let dir=root.path();
        std::fs::write(dir.join("a.txt"),if case=="mismatch" {"changed"} else {"needle"}).unwrap();
        std::fs::write(dir.join("b.txt"),"needle\nsecond").unwrap();
        std::fs::write(dir.join("other.txt"),"other").unwrap();
        let mut s=learning_session(dir);
        let mut state=State::default();
        let question=if case=="scope" {"只看 a.txt"} else {"继续"};
        assert!(!begin(&mut state,&mut s,question).await);
        let mut receipt=text_outcome("a.txt:1:needle\nb.txt:1:needle",false);
        receipt.details=Some(json!({"exitCode":0}));
        let search=("s".into(),"bash".into(),json!({"command":"rg -n needle ."}));
        state.observe_batch(&s,&[search],&[finish("s","bash",receipt,&mut |_|{})]);
        state.advance(&mut s,&mut |_|panic!("search alone")).await;
        if case=="steer" {state.clear();}
        if case=="expired" || case=="unrelated" {
            invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"other.txt"}})).await;
            state.advance(&mut s,&mut |_|panic!("unrelated")).await;
        }
        if case!="unrelated" {
            let mut args=json!({"path":"a.txt"});
            if case=="limited" {args["limit"]=json!(1);}
            invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":args})).await;
            state.advance(&mut s,&mut |_|panic!("{case}")).await;
        }
        assert!(!s.history.items().iter().any(|v|v["novaLearn"]==true),"{case}");
    }
}

fn receipt(body:&str,code:i64) -> Value {
    let mut out=text_outcome(body,code!=0);
    out.details=Some(json!({"exitCode":code}));
    finish("search","bash",out,&mut |_|{})
}

async fn observe(state:&mut State,s:&mut Session,cmd:&str,body:&str,code:i64) {
    let call=("search".to_owned(),"bash".to_owned(),json!({"command":cmd}));
    state.observe_batch(s,&[call],&[receipt(body,code)]);
    state.advance(s,&mut |_|{}).await;
}

#[tokio::test]
async fn checked_query_survives_failure_without_unlocking_later_effects() {
    let root=tempfile::tempdir().unwrap();
    let mut s=learning_session(root.path());
    let mut calls=[
        ("bad".into(),"bash".into(),json!({"command":"exit 7"})),
        ("query".into(),"bash".into(),json!({"command":"git log --oneline -3 -- doc.txt; echo ---; git status --short"})),
        ("effect".into(),"bash".into(),json!({"command":"echo unexpected > unsafe"})),
    ];
    let (results,_)=State::default().dispatch(&mut s,&mut calls,&mut |_|{}).await;
    assert_eq!(results[0]["details"]["exitCode"],7);
    // Even outside a repository the query gets its own actual exit status.
    assert!(results[1]["details"]["exitCode"].is_number(),"{results:?}");
    assert_ne!(results[1]["details"]["flowSkipped"],true);
    assert_eq!(results[2]["details"]["flowSkipped"],true);
    assert!(!root.path().join("unsafe").exists());
}

#[tokio::test]
async fn small_scattered_hits_and_bare_numbered_rows_are_bound_to_live_content() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    let mut s=learning_session(dir);
    std::fs::create_dir(dir.join("docs")).unwrap();
    std::fs::write(dir.join("docs/a.txt"),format!("needle\n{}needle\nlast-proof","row\n".repeat(105))).unwrap();
    std::fs::write(dir.join("docs/b.txt"),"needle\nbare-proof").unwrap();
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"检查资料").await);
    let cmd="cd .; rg -n needle docs -g '*.txt'";
    let rows="docs\\a.txt:1:needle\ndocs\\a.txt:107:needle";
    for _ in 0..2 {observe(&mut state,&mut s,cmd,rows,0).await;}
    observe(&mut state,&mut s,"rg -n needle docs/b.txt","1:needle",0).await;
    let runs:Vec<_>=s.history.items().iter().filter(|v|v["toolName"]=="flow").collect();
    assert_eq!(runs.len(),2);
    assert!(text_content(&runs[0]["content"]).contains("last-proof"));
    assert!(text_content(&runs[1]["content"]).contains("bare-proof"));
}

#[tokio::test]
async fn diagnostics_only_fill_an_unseen_range_in_a_previously_open_file() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    let mut s=learning_session(dir);
    std::fs::create_dir(dir.join("docs")).unwrap();
    std::fs::write(dir.join("docs/a.txt"),format!("{}\nproof","line\n".repeat(48))).unwrap();
    std::fs::write(dir.join("docs/b.txt"),"private").unwrap();
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"核对异常").await);
    let call=("x".to_owned(),"read".to_owned(),json!({"path":"docs/a.txt","limit":1}));
    state.observe_batch(&s,&[call],&[finish("x","read",text_outcome("1|line",false),&mut |_|{})]);
    let rows="\x1b[31;1mdocs\\a.txt:1:2: known\ndocs/b.txt:1:1: unknown\ndocs/a.txt:50:3: invalid";
    for _ in 0..2 {observe(&mut state,&mut s,"validate",rows,1).await;}
    let runs:Vec<_>=s.history.items().iter().filter(|v|v["toolName"]=="flow").collect();
    assert_eq!(runs.len(),1);
    assert_eq!(runs[0]["details"]["calls"],1);
    let text=text_content(&runs[0]["content"]);
    assert!(text.contains("proof") && !text.contains("private"),"{text}");
}

#[tokio::test]
async fn automatic_decisions_group_stale_hits_without_losing_successes_or_blocking_tools() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    let mut s=learning_session(dir);
    for path in ["a.txt","b.txt","c.txt"] {
        std::fs::write(dir.join(path),if path=="a.txt" {"needle\nkept-proof"} else {"changed"}).unwrap();
    }
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"核实这些结果").await);
    let first=("x".to_owned(),"read".to_owned(),json!({"path":"intro.txt"}));
    state.observe_batch(&s,&[first],&[finish("x","read",text_outcome("1|intro",false),&mut |_|{})]);
    observe(&mut state,&mut s,"rg -n needle .","a.txt:1:needle\nb.txt:1:needle\nc.txt:1:needle",0).await;
    let result=s.history.items().last().unwrap();
    assert_eq!(result["details"]["status"],"partial");
    let payload=body(result);
    assert_eq!(payload["review"][0]["count"],2);
    assert_eq!(payload["review"].as_array().unwrap().len(),1);
    assert!(payload.to_string().contains("kept-proof"));
    assert!(!payload.to_string().contains("changed"));
    assert!(state.pending().is_none());
    assert_eq!(invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"b.txt"}})).await["isError"],false);
}

#[tokio::test]
async fn learned_dependency_rebinds_to_new_files_and_cools_after_repeated_reads() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    for name in ["a","b","c","d"] {
        std::fs::write(dir.join(format!("{name}.txt")),format!("marker\nproof-{name}")).unwrap();
    }
    let mut s=learning_session(dir);
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"分析日期格式").await);
    let cmd="rg -n marker .";
    observe(&mut state,&mut s,cmd,"a.txt:1:marker\nb.txt:1:marker",0).await;
    assert!(!s.history.items().iter().any(|v|v["novaLearn"]==true));
    invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"a.txt"}})).await;
    state.advance(&mut s,&mut |_|{}).await;
    assert!(text_content(&s.history.items().last().unwrap()["content"]).contains("proof-b"));
    teach(&mut state,&mut s,"已核对").await;

    let mut warm=learning_session(dir);
    let mut state=State::default();
    assert!(!begin(&mut state,&mut warm,"整理图表标题").await);
    let rows="c.txt:1:marker\nd.txt:1:marker";
    observe(&mut state,&mut warm,cmd,rows,0).await;
    let run=warm.history.items().last().unwrap();
    assert_eq!(run["details"]["trace"]["replay"],true);
    let text=text_content(&run["content"]);
    assert!(text.contains("proof-c") && text.contains("proof-d") && !text.contains("proof-b"));
    invoke(&mut state,&mut warm,json!({"action":"call","tool":"read","args":{"path":"c.txt"}})).await;
    teach(&mut state,&mut warm,"已检查").await;

    let mut cold=learning_session(dir);
    let mut state=State::default();
    assert!(!begin(&mut state,&mut cold,"检查下一批").await);
    observe(&mut state,&mut cold,cmd,rows,0).await;
    assert!(!cold.history.items().iter().any(|v|v["toolName"]=="flow"));
}


#[tokio::test]
async fn broad_or_scoped_results_never_trigger_extra_reads() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    let rows=(1..=5).map(|n|{
        std::fs::write(dir.join(format!("{n}.txt")),"needle").unwrap();
        format!("{n}.txt:1:needle")
    }).collect::<Vec<_>>().join("\n");
    for (question,cmd,text) in [
        ("整理这些记录","rg -n needle .",rows.as_str()),
        ("只看 1.txt","rg -n needle .","2.txt:1:needle"),
        ("只搜索关键词","rg -n needle .","1.txt:1:needle"),
        ("汇总结果","cd ..; rg -n needle .","1.txt:1:needle"),
        ("汇总结果","rg -n needle .; git status","1.txt:1:needle"),
    ] {
        let mut s=learning_session(dir);
        let mut state=State::default();
        assert!(!begin(&mut state,&mut s,question).await);
        let first=("x".to_owned(),"read".to_owned(),json!({"path":"intro.txt"}));
        state.observe_batch(&s,&[first],&[finish("x","read",text_outcome("1|intro",false),&mut |_|{})]);
        observe(&mut state,&mut s,cmd,text,0).await;
        assert!(!s.history.items().iter().any(|v|v["novaLearn"]==true),"{question} {cmd}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn search_cannot_follow_a_project_link_outside_the_workspace() {
    let root=tempfile::tempdir().unwrap();
    let other=tempfile::tempdir().unwrap();
    let external=other.path().join("external.txt");
    std::fs::write(&external,"needle").unwrap();
    std::os::unix::fs::symlink(external,root.path().join("link.txt")).unwrap();
    let mut s=learning_session(root.path());
    let mut state=State::default();
    assert!(!begin(&mut state,&mut s,"汇总结果").await);
    observe(&mut state,&mut s,"rg -n needle .","link.txt:1:needle",0).await;
    assert!(!s.history.items().iter().any(|v|v["novaLearn"]==true));
}

// Same reactive provider, same evidence and no Flow-specific prompt. Measure
// actual HTTP requests, including the final answer, with and without learning.
#[cfg(unix)]
#[tokio::test]
async fn ordinary_search_reduces_provider_rounds_and_preserves_the_sent_prefix() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    std::fs::create_dir(dir.join("docs")).unwrap();
    for (mode,question,expected) in [
        (0,"检查资料中的约定",6),
        (1,"检查资料中的约定",3),
        (2,"整理这组产品说明",2),
        (0,"整理这组产品说明",6),
    ] {
        for name in ["a","b","c","d"] {
            std::fs::write(dir.join(format!("docs/{name}.txt")),format!("needle\nproof-{name}-{mode}\n")).unwrap();
        }
        let mut s=if mode==0 {legacy(dir)} else {learning_session(dir)};
        let (sent,mut reads)=provider(&mut s,question,move |raw| {
            let wire:Value=serde_json::from_str(raw).unwrap();
            let messages=wire["messages"].to_string();
            if !messages.contains("a.txt:1:needle") {
                return model_calls(vec![json!({"tool":"bash","args":{"command":"cd .; grep -rn needle docs"}})]);
            }
            for name in ["a","b","c","d"] {
                if !messages.contains(&format!("proof-{name}-{mode}")) {
                    return model_calls(vec![json!({"tool":"read","args":{"path":format!("docs/{name}.txt")}})]);
                }
            }
            text_reply("complete")
        }).await;
        reads.sort();
        assert_eq!(reads,["docs/a.txt","docs/b.txt","docs/c.txt","docs/d.txt"]);
        assert_eq!(sent.len(),expected,"mode {mode}");
        for pair in sent.windows(2) {
            let prev:Value=serde_json::from_str(&pair[0]).unwrap();
            let next:Value=serde_json::from_str(&pair[1]).unwrap();
            assert_eq!(prev["tools"],next["tools"]);
            assert!(next["messages"].as_array().unwrap().starts_with(prev["messages"].as_array().unwrap()));
        }
        if mode==2 {
            assert!(s.history.items().iter().any(|v|v["details"]["trace"]["replay"]==true));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn one_search_collects_distant_windows_before_the_next_request() {
    let root=tempfile::tempdir().unwrap();
    let dir=root.path();
    let mut lines=vec!["ordinary text with no matches"; 300];
    let proofs = [(11,"early-proof"), (115,"middle-proof"), (242,"late-proof")];
    for (i,label) in proofs {
        lines[i-1]="marker";
        lines[i]=label;
    }
    std::fs::write(dir.join("notes.txt"),lines.join("\n")).unwrap();
    for on in [false,true,false] {
        let mut s=if on { learning_session(dir) } else { legacy(dir) };
        let (sent,reads)=provider(&mut s,"核对资料中的约定", move |raw| {
            let wire:Value=serde_json::from_str(raw).unwrap();
            let messages=wire["messages"].to_string();
            if !messages.contains("11:marker") {
                return model_calls(vec![json!({"tool":"bash","args":{"command":"grep -n marker notes.txt"}})]);
            }
            for (i,label) in proofs {
                if !messages.contains(label) {
                    return model_calls(vec![json!({"tool":"read","args":{"path":"notes.txt","offset":i,"limit":4}})]);
                }
            }
            text_reply("complete")
        }).await;
        assert_eq!(reads.len(),3);
        assert_eq!(sent.len(),if on {2} else {5});
        for pair in sent.windows(2) {
            let prev:Value=serde_json::from_str(&pair[0]).unwrap();
            let next:Value=serde_json::from_str(&pair[1]).unwrap();
            assert_eq!(prev["tools"],next["tools"]);
            assert!(next["messages"].as_array().unwrap().starts_with(prev["messages"].as_array().unwrap()));
        }
    }
}
