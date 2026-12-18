use super::*;
use crate::lyra::turn::tests::{capturing_server, test_session, text_reply};
use crate::lyra::{history::user_message, turn::{run_turn, ConfirmPolicy}};

fn session(root: &std::path::Path) -> Session {
    let mut s = test_session(String::new(), root.to_path_buf());
    s.read_only = false;
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.tools.extend(tools::tool_set(false, false, false));
    enable(&mut s.tools, false, false);
    s
}

async fn invoke(state: &mut State, s: &mut Session, args: Value) -> Value {
    let mut calls = [("test".to_owned(), "flow".to_owned(), args)];
    let (mut replies, _) = state.dispatch(s, &mut calls, &mut |_| {}).await;
    let result = replies.pop().unwrap();
    s.history.record(result.clone());
    result
}

fn body(result: &Value) -> Value {
    serde_json::from_str(&text_content(&result["content"])).unwrap_or_else(|_| panic!("{result}"))
}

#[tokio::test]
async fn one_provider_tool_round_for_20_native_reads() {
    let root = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (0..20).map(|i| format!("page-{i}.txt")).collect();
    for (i, path) in paths.iter().enumerate() {
        std::fs::write(root.path().join(path), format!("filter-{i}")).unwrap();
    }
    let args = json!({
        "items":paths,
        "code":"const r=await call('read',{path:item});return r.ok && r.text==='1|filter-'+index;"
    });
    let (url, bodies) = capturing_server(vec![Some(vec![json!({
        "choices":[{"delta":{"tool_calls":[{"index":0,"id":"flow1",
            "function":{"name":"flow","arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]
    })]),text_reply("done")]).await;
    let mut s = session(root.path());
    s.model.model.base_url = url;
    let mut reads = 0;
    let mut ticks = 0;
    let out = run_turn(&mut s, Some(user_message("inspect", &[])), &mut |e| {
        match e {
            TurnEvent::ToolStart { name,.. } if name == "read" => reads += 1,
            TurnEvent::ToolProgress { id,.. } if id == "flow1" => ticks += 1,
            _ => {}
        }
    }).await;
    assert!(out.error.is_none(), "{out:?}");
    assert_eq!(ticks,3);
    assert_eq!(reads,0, "large read batches use one progress card");
    let requests = bodies.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for raw in requests.iter() {
        let request: Value = serde_json::from_str(raw).unwrap();
        let tools = request["tools"].as_array().unwrap();
        assert!(tools.iter().any(|v|v["function"]["name"]=="flow"));
        assert!(tools.iter().any(|v|v["function"]["name"]=="read"));
        assert!(tools.iter().all(|v|v["function"]["parameters"]["properties"].get("_after").is_none()));
    }
    let results: Vec<_> = s.history.items().iter().filter(|r|r["role"]=="toolResult").collect();
    assert_eq!(results.len(),1);
    assert_eq!(results[0]["details"]["calls"],20);
    assert!(body(results[0])["results"].as_array().unwrap().iter().all(|r|r["value"]==true));
}

#[tokio::test]
async fn grouped_decisions_keep_locals_and_do_not_replay() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("file"), "original").unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let first = invoke(&mut state,&mut s,json!({
        "items":[1,2,3,4],
        "code":"const r=await call('read',{path:'file'}); if(item===4)return 'ready';const v=await decide('key',item);return [r.text,item+v];"
    })).await;
    let question = body(&first);
    assert_eq!(question["completed"],1);
    assert_eq!(question["groups"][0]["count"],3);
    std::fs::remove_file(root.path().join("file")).unwrap();
    let bad = json!({"token":question["token"],"answers":{"wrong":1}});
    assert_eq!(invoke(&mut state,&mut s,bad).await["isError"],true);
    let resume = json!({"token":question["token"],"answers":{"key":10}});
    let result = invoke(&mut state,&mut s,resume.clone()).await;
    assert_eq!(result["isError"],false,"{result}");
    assert_eq!(body(&result)["results"][2]["value"],json!(["1|original",13]));
    assert_eq!(result["details"]["calls"],4);
    assert_eq!(invoke(&mut state,&mut s,resume).await["isError"],true);
}

#[tokio::test]
async fn saved_script_reads_fresh_data_and_cannot_elevate() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let args = json!({"saveAs":"check","items":["file"],
        "code":"return (await call('read',{path:item})).text"});
    let failed = invoke(&mut state,&mut s,args.clone()).await;
    assert_eq!(failed["isError"],true);
    assert_eq!(recipes(&s).count(),0);
    std::fs::write(root.path().join("file"), "one").unwrap();
    let saved = invoke(&mut state,&mut s,args).await;
    assert_eq!(body(&saved)["saved"],"check");
    std::fs::write(root.path().join("file"), "two").unwrap();
    let replay = json!({"use":"check","items":["file"]});
    let fresh = invoke(&mut state,&mut s,replay.clone()).await;
    assert_eq!(body(&fresh)["results"][0]["value"],"1|two");
    s.session_id = "another".into();
    assert_eq!(invoke(&mut state,&mut s,replay).await["isError"],true);
}

#[tokio::test]
async fn restricted_tools_and_invalid_runs_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    for args in [
        json!({"code":"return await call('write',{path:'BAD',content:'x'})"}),
        json!({"code":"return await call('flow',{})","allow":["flow"]}),
        json!({"code":"return await call('read',{_hostApprovedConfirmed:true})"}),
        json!({"code":"return 1","allow":["edit"],"items":[1,2]}),
        json!({"code":"return 1","allow":["bash"],"saveAs":"bad"}),
        json!({"code":"await new Promise(()=>{})"}),
        json!({"code":"throw Error('bad')"}),
    ] {
        assert_eq!(invoke(&mut state,&mut s,args.clone()).await["isError"],true,"{args}");
    }
    assert!(!root.path().join("BAD").exists());
    s.read_only = true;
    s.tools = tools::tool_set(true, false, false);
    enable(&mut s.tools, false, true);
    assert_eq!(invoke(&mut state,&mut s,json!({"code":"return 1","allow":["write"]})).await["isError"],true);
    assert!(!tools::tool_set(true,false,false).iter().any(|t| t.name=="flow"));
}

#[tokio::test]
async fn native_confirmation_is_not_an_answer_to_decide() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    s.confirm_policy = ConfirmPolicy::McpPause {allow_session:false,approved_token:None};
    let mut calls = [("risk".to_owned(),"flow".to_owned(),json!({
        "code":"return await call('browser_act',{confirm:true,steps:[{op:'click'}]})",
        "allow":["browser_act"]
    }))];
    let (result, pause) = state.dispatch(&mut s,&mut calls,&mut |_| {}).await;
    assert!(pause.is_some(),"{result:?}");
    assert!(state.active.is_none());
}

#[tokio::test]
async fn cancellation_stale_tokens_and_directory_changes_stop_work() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let args = json!({"code":"await decide('x',1);return await decide('y',2)"});
    let step = body(&invoke(&mut state,&mut s,args.clone()).await);
    let reply = json!({"token":step["token"],"answers":{"x":1}});
    let next = body(&invoke(&mut state,&mut s,reply.clone()).await);
    assert_ne!(step["token"],next["token"]);
    assert_eq!(invoke(&mut state,&mut s,reply).await["isError"],true);
    let cancel = json!({"action":"cancel","token":next["token"]});
    assert_eq!(invoke(&mut state,&mut s,cancel).await["isError"],false);
    assert!(state.active.is_none());
    let step = body(&invoke(&mut state,&mut s,args).await);
    s.cwd.push("other");
    let resume = json!({"token":step["token"],"answers":{"x":1}});
    assert_eq!(invoke(&mut state,&mut s,resume).await["isError"],true);
    assert!(state.active.is_none());
}

#[tokio::test]
async fn single_effect_keeps_its_receipt_across_decide() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let step = body(&invoke(&mut state, &mut s, json!({
        "allow":["write"],
        "code":"const r=await call('write',{path:'out',content:'first'}); return [r.ok,await decide('continue',1)]"
    })).await);
    assert_eq!(std::fs::read_to_string(root.path().join("out")).unwrap(), "first");
    std::fs::write(root.path().join("out"), "external").unwrap();
    let done = invoke(&mut state, &mut s, json!({
        "token":step["token"],"answers":{"continue":true}
    })).await;
    assert_eq!(body(&done)["results"][0]["value"], json!([true,true]));
    assert_eq!(std::fs::read_to_string(root.path().join("out")).unwrap(), "external");
}

#[tokio::test]
async fn failed_precondition_blocks_later_write_and_native_guard_is_scoped() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let result = invoke(&mut state, &mut s, json!({
        "allow":["write"],
        "code":"await call('read',{path:'missing'});return await call('write',{path:'out',content:'wrong'})"
    })).await;
    assert_eq!(result["isError"],true);
    assert!(!root.path().join("out").exists());
    assert!(tools::FLOW_WAIT_FOR_EXIT.try_with(|_| ()).is_err());
}

#[tokio::test]
async fn interrupt_runaway_javascript() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let result = tokio::time::timeout(Duration::from_secs(10),
        invoke(&mut state, &mut s, json!({"code":"while(true){}"}))).await.unwrap();
    assert_eq!(result["isError"],true);
    assert!(state.active.is_none());
}

#[test]
fn uncertain_screen_receipts_fail_closed_even_when_transport_succeeds() {
    for payload in [
        json!({"ok":false}), json!({"status":"not_executed"}), json!({"verified":false}),
        json!({"inputVerification":"unconfirmed"}), json!({"rendererFrozen":true})
    ] {
        let result = json!({"isError":false,"content":[{"type":"text","text":payload.to_string()}]});
        assert!(!tool_succeeded("browser_act", &result), "{result}");
    }
    let ok = json!({"isError":false,"details":{"ok":true,"status":"executed"}});
    assert!(tool_succeeded("browser_act", &ok));
    assert!(!tool_succeeded("bash", &ok));
}

#[test]
fn setting_is_opt_in_and_survives_reload_in_both_directions() {
    use crate::settings::Settings;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().to_path_buf();
    let mut settings: Settings = serde_json::from_str("{}").unwrap();
    assert!(!settings.flow_scheduler_enabled);
    for selected in [true, false] {
        settings.flow_scheduler_enabled = selected;
        settings.save(&path);
        let restored = Settings::load(&path);
        assert_eq!(restored.flow_scheduler_enabled, selected);
        assert_eq!(serde_json::to_value(restored).unwrap()["flowSchedulerEnabled"], selected);
    }
}

#[tokio::test]
async fn both_schedulers_accept_native_writes_but_only_legacy_exposes_dependencies() {
    for selected in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut s = session(root.path());
        if !selected { s.tools.retain(|t| t.name != "flow"); }
        let args = json!({"path":"result", "content":"written"});
        let (url, bodies) = capturing_server(vec![Some(vec![json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":"direct",
                "function":{"name":"write","arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]
        })]),text_reply("done")]).await;
        s.model.model.base_url = url;
        let out = run_turn(&mut s, Some(user_message("write file", &[])), &mut |_| {}).await;
        assert!(out.error.is_none(), "{out:?}");
        assert!(root.path().join("result").exists());
        let request: Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        let declared = request["tools"].as_array().unwrap();
        assert_eq!(declared.iter().any(|v| v["function"]["name"] == "flow"), selected);
        let write = declared.iter().find(|v| v["function"]["name"] == "write").unwrap();
        assert_eq!(write["function"]["parameters"]["properties"].get("_after").is_some(), !selected);
        let result = s.history.items().iter().find(|v| v["role"] == "toolResult").unwrap();
        assert_eq!(result["isError"], false);
    }
}

#[tokio::test]
async fn malformed_mixed_batches_and_legacy_bindings_never_execute() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let args = json!({"path":"out","content":"BAD"});
    let mut mixed = [
        ("a".into(), "flow".into(), json!({"action":"call","tool":"write","args":args})),
        ("b".into(), "write".into(), json!({"path":"out","content":"BAD","_after":[1]})),
    ];
    let (results, _) = state.dispatch(&mut s, &mut mixed, &mut |_| {}).await;
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|v| v["isError"] == true));
    for args in [
        json!({"action":"call","tool":"write","args":{"path":"out","content":"bad","_after":[]}}),
        json!({"action":"call","tool":"write","args":{"path":"out","content":"bad","_hostApprovedConfirmed":true}}),
        json!({"action":"call","tool":"flow","args":{}}),
        json!({"action":"call","tool":"write","args":{"path":"out","content":"bad"},"code":"return 1"}),
    ] {
        assert_eq!(invoke(&mut state, &mut s, args).await["isError"], true);
    }
    assert!(!root.path().join("out").exists());
}

#[tokio::test]
async fn single_call_keeps_receipts_permissions_and_round_limits() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let write = json!({"action":"call","tool":"write","args":{"path":"file","content":"fresh"}});
    let result = invoke(&mut state, &mut s, write.clone()).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(std::fs::read_to_string(root.path().join("file")).unwrap(), "fresh");
    s.read_only = true;
    s.tools = tools::tool_set(true, false, false);
    enable(&mut s.tools, false, true);
    assert_eq!(invoke(&mut state, &mut s, write.clone()).await["isError"], true);
    let read = json!({"action":"call","tool":"read","args":{"path":"file"}});
    let script = json!({"code":"return (await call('read',{path:'file'})).text"});
    let result = invoke(&mut state, &mut s, script.clone()).await;
    assert_eq!(body(&result)["results"][0]["value"], "1|fresh");
    s.max_tool_rounds = Some(1);
    s.tools = tools::tool_set(true, false, false);
    enable(&mut s.tools, true, true);
    assert!(visible(&s.tools).iter().find(|t|t.name=="flow").unwrap().parameters["properties"].get("code").is_none());
    assert_eq!(invoke(&mut state, &mut s, script).await["isError"], true);
    let result = invoke(&mut state, &mut s, read).await;
    assert_eq!(text_content(&result["content"]), "1|fresh");
    let schema = invoke(&mut state, &mut s, json!({"action":"describe","tool":"read"})).await;
    assert_eq!(body(&schema)["parameters"]["required"][0], "path");
}

#[tokio::test]
async fn single_call_cannot_jump_past_a_pending_decision() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let first = invoke(&mut state, &mut s, json!({"code":"return await decide('a',1)"})).await;
    let write = json!({"action":"call","tool":"write","args":{"path":"bad","content":"BAD"}});
    assert_eq!(invoke(&mut state, &mut s, write).await["isError"], true);
    assert!(!root.path().join("bad").exists());
    let resume = json!({"token":body(&first)["token"],"answers":{"a":5}});
    assert_eq!(body(&invoke(&mut state,&mut s,resume).await)["results"][0]["value"], 5);
}

fn learning_session(dir: &std::path::Path) -> Session {
    let mut s = session(dir);
    s.session_id = uuid::Uuid::new_v4().to_string();
    s.sessions_root = Some(dir.join("sessions"));
    s
}

async fn teach(state: &mut State, s: &mut Session, answer: &str) {
    s.history.record(json!({"role":"assistant","stopReason":"stop",
        "content":[{"type":"text","text":answer}]}));
    state.commit(s).await;
}

async fn begin(state: &mut State, s: &mut Session, question: &str) -> bool {
    s.history.record(user_message(question, &[]));
    state.begin(s, &mut |_| {}).await
}

const FIRST_LINE: &str = "const r=await call('read',{path:item}); if(!r.ok)throw Error('read');return r.text.slice(2);";

#[tokio::test]
async fn learn_cross_session_provider_rounds_and_fresh_inputs() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let question = "读取 a.txt 只返回首行";
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    let args = json!({"items":["a.txt"],"code":FIRST_LINE});
    let (url, requests) = capturing_server(vec![Some(vec![json!({
        "choices":[{"delta":{"tool_calls":[{"index":0,"id":"first",
            "function":{"name":"flow","arguments":args.to_string()}}]},"finish_reason":"tool_calls"}]
    })]),text_reply("alpha"),text_reply("beta")]).await;
    let mut s = learning_session(dir);
    s.model.model.base_url = url.clone();
    let out = run_turn(&mut s, Some(user_message(question,&[])), &mut |_| {}).await;
    assert!(out.error.is_none(), "{out:?}");
    assert_eq!(requests.lock().unwrap().len(), 2);

    let mut second = learning_session(dir);
    second.model.model.base_url = url.clone();
    let mut shown = String::new();
    let out = run_turn(&mut second, Some(user_message(question,&[])), &mut |e| {
        if let TurnEvent::TextDelta(t) = e { shown.push_str(&t); }
    }).await;
    assert!(out.error.is_none(), "{out:?}");
    assert_eq!(shown, "alpha");
    assert_eq!(requests.lock().unwrap().len(), 2, "verified answer used no provider");
    assert_eq!(second.history.items()[2]["details"]["learn"]["replay"], true);
    std::fs::write(dir.join("a.txt"), "beta").unwrap();
    let mut third = learning_session(dir);
    third.model.model.base_url = url;
    let out = run_turn(&mut third, Some(user_message(question,&[])), &mut |_| {}).await;
    assert!(out.error.is_none(), "{out:?}");
    assert_eq!(requests.lock().unwrap().len(), 3, "one fresh summary, no planning");
    assert_eq!(body(&third.history.items()[2])["results"][0]["value"], "beta");
    let mut fourth = learning_session(dir);
    assert!(begin(&mut State::default(), &mut fourth, question).await);
    assert_eq!(text_content(&fourth.history.items().last().unwrap()["content"]), "beta");

    std::fs::write(dir.join("b.txt"), "gamma").unwrap();
    let mut similar = learning_session(dir);
    assert!(!begin(&mut State::default(), &mut similar, "请帮我读取 b.txt 只返回首行").await);
    assert_eq!(body(&similar.history.items()[2])["results"][0]["value"], "gamma");
    let path = std::fs::read_dir(dir.join("sessions/.flow-learn-v1")).unwrap()
        .flatten().map(|f| f.path()).find(|p| p.extension().unwrap() == "json").unwrap();
    let book = std::fs::read_to_string(&path).unwrap();
    for raw in [question, "a.txt", "alpha", "beta"] { assert!(!book.contains(raw)); }
    std::fs::write(&path, "[").unwrap();
    let mut corrupt = learning_session(dir);
    assert!(!begin(&mut State::default(), &mut corrupt, question).await);
    assert_eq!(corrupt.history.items().len(), 1);
}

#[tokio::test]
async fn learn_checks_fourth_member_and_reuses_only_unchanged_groups() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let files = ["a.txt","b.txt","c.txt","d.txt","e.txt"];
    for file in files { std::fs::write(dir.join(file), "before").unwrap(); }
    let q = "对 a.txt、b.txt、c.txt、d.txt、e.txt 分组";
    let mut s = learning_session(dir);
    let mut flow = State::default();
    assert!(!begin(&mut flow,&mut s,q).await);
    let first = invoke(&mut flow,&mut s,json!({"items":files,"code":
        "const r=await call('read',{path:item});return await decide(index<4?'A':'B',r.text);"
    })).await;
    let question = body(&first);
    assert_eq!(question["groups"][0]["samples"].as_array().unwrap().len(),3);
    assert!(!question.to_string().contains("proof"));
    let answers = json!({"token":question["token"], "answers":{"A":"old","B":"keep"}});
    assert_eq!(invoke(&mut flow,&mut s,answers).await["isError"],false);
    teach(&mut flow,&mut s,"old\nold\nold\nold\nkeep").await;
    let mut same = learning_session(dir);
    let tid = uuid::Uuid::new_v4().to_string();
    same.nova_thread_id = Some(tid.clone());
    let out = run_turn(&mut same,Some(user_message(q,&[])),&mut |_|{}).await;
    assert!(out.error.is_none(),"{out:?}");
    let snapshot = monitor::inspect(&tid,0).unwrap();
    assert_eq!(snapshot["models"],0);
    assert_eq!(snapshot["scripts"],1);
    assert_eq!(snapshot["reuse"],"script");
    assert_eq!(snapshot["decisions"],2);
    assert_eq!(snapshot["reused"],2);
    assert_eq!(same.history.items()[2]["details"]["learn"]["reused"],2);

    std::fs::write(dir.join("d.txt"), "change").unwrap();
    let mut s = learning_session(dir);
    assert!(!begin(&mut flow,&mut s,q).await);
    let changed = body(s.history.items().last().unwrap());
    assert_eq!(changed["groups"].as_array().unwrap().len(),1);
    assert_eq!(changed["groups"][0]["key"],"A");
    assert_eq!(changed["reused"],1);
    assert_eq!(changed["blocked"],4);
    let resume = json!({"token":changed["token"],"answers":{"A":"new"}});
    let result = invoke(&mut flow,&mut s,resume).await;
    assert_eq!(body(&result)["results"][4]["value"],"keep");
    assert_eq!(result["details"]["calls"],5);
    teach(&mut flow,&mut s,"new\nnew\nnew\nnew\nkeep").await;
    let mut learned = learning_session(dir);
    assert!(begin(&mut State::default(),&mut learned,q).await);
    assert_eq!(body(&learned.history.items()[2])["results"][3]["value"],"new");
}

#[tokio::test]
async fn learn_blocks_changed_targets_and_accepts_successful_repair() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(dir.join("a.txt"), "normal").unwrap();
    std::fs::write(dir.join("hidden.txt"), "unrequested").unwrap();
    let q = "读取 a.txt 首行";
    let mut flow = State::default();
    let mut s = learning_session(dir);
    assert!(!begin(&mut flow, &mut s, q).await);
    let args = json!({"items":["a.txt"],"code":
        "const r=await call('read',{path:item}); if(r.text.includes('change'))return (await call('read',{path:'hidden.txt'})).text;return r.text;"
    });
    assert_eq!(invoke(&mut flow,&mut s,args).await["isError"],false);
    teach(&mut flow,&mut s,"done").await;
    for mode in ["off","bounded","readonly","other","steer","negative"] {
        let mut s = learning_session(dir);
        match mode {
            "off" => s.tools.retain(|t| t.name!="flow"),
            "bounded" => s.max_tool_rounds = Some(1),
            "readonly" => s.read_only = true,
            "other" => s.cwd = dir.join("sessions"),
            "steer" => s.steer.lock().unwrap().push_back(user_message("停",&[])),
            _ => {}
        }
        let text = if mode == "negative" { "不要读取 a.txt 首行" } else { q };
        assert!(!begin(&mut State::default(), &mut s, text).await);
        assert!(s.history.items().iter().all(|r|r["role"]!="toolResult"),"{mode}");
    }
    std::fs::write(dir.join("a.txt"), "change").unwrap();
    let mut s = learning_session(dir);
    s.history.record(user_message(q,&[]));
    let mut paths = vec![];
    assert!(!flow.begin(&mut s, &mut |e| {
        if let TurnEvent::ToolStart { name, args,.. } = e {
            if name == "read" { paths.push(args["path"].clone()); }
        }
    }).await);
    assert_eq!(paths,vec![json!("a.txt")]);
    assert_eq!(s.history.items()[2]["isError"], true);
    assert_eq!(invoke(&mut flow,&mut s,json!({"items":["a.txt"],"code":FIRST_LINE})).await["isError"],false);
    teach(&mut flow,&mut s,"change").await;
    assert!(begin(&mut State::default(), &mut learning_session(dir), q).await);
}

#[tokio::test]
async fn learn_fuses_independent_native_reads_but_never_replays_writes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let q = "请逐个查看 a.txt 和 b.txt 的第一行";
    let mut s = learning_session(dir);
    let mut flow = State::default();
    assert!(!begin(&mut flow,&mut s,q).await);
    for path in ["a.txt","b.txt"] {
        std::fs::write(dir.join(path), "data\nother").unwrap();
        let args = json!({"action":"call","tool":"read","args":{"path":path,"limit":1}});
        assert_eq!(invoke(&mut flow,&mut s,args).await["isError"],false);
    }
    teach(&mut flow,&mut s,"model summary").await;
    let mut s = learning_session(dir);
    assert!(!begin(&mut flow,&mut s,q).await);
    assert_eq!(s.history.items()[2]["details"]["calls"],2);
    assert_eq!(s.history.items()[2]["details"]["learn"]["replay"],true);
    assert_eq!(body(&s.history.items()[2])["results"].as_array().unwrap().len(),2);

    let q = "写入 data.txt";
    let mut s = learning_session(dir);
    let mut flow = State::default();
    assert!(!begin(&mut flow,&mut s,q).await);
    let args = json!({"action":"call","tool":"write","args":{"path":"data.txt","content":"first"}});
    let res = invoke(&mut flow,&mut s,args).await;
    assert_eq!(res["isError"],false,"{res}");
    teach(&mut flow,&mut s,"完成").await;
    std::fs::write(dir.join("data.txt"), "untouched").unwrap();
    let mut s = learning_session(dir);
    assert!(!begin(&mut State::default(),&mut s,q).await);
    assert!(s.history.items().iter().all(|r| r["role"]!="toolResult"));
    assert!(text_content(&s.history.items().last().unwrap()["content"]).contains("write"));
    assert_eq!(std::fs::read_to_string(dir.join("data.txt")).unwrap(),"untouched");
}

#[tokio::test]
async fn learn_does_not_commit_partial_cancelled_or_interrupted_turns() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(dir.join("a.txt"), "data").unwrap();
    let q = "读取 a.txt 并返回首行";
    for case in ["partial","cancel","steer","soft","empty","attachment"] {
        let mut flow = State::default();
        let mut s = learning_session(dir);
        let mut input = user_message(q,&[]);
        if case == "attachment" { input["content"][0]["novaAttachment"] = json!({}); }
        s.history.record(input);
        assert!(!flow.begin(&mut s, &mut |_| {}).await);
        let code = match case {
            "partial" => "await call('read',{path:item});throw Error('failed')",
            "soft" => "await call('read',{path:item});return {ok:false}",
            _ => FIRST_LINE,
        };
        let _ = invoke(&mut flow,&mut s,json!({"code":code, "items":["a.txt"]})).await;
        if case == "cancel" { s.cancelled.store(true,Ordering::SeqCst); }
        if case == "steer" { flow.clear(); }
        teach(&mut flow,&mut s,if case == "empty" { "" } else { "data" }).await;
        assert!(!dir.join("sessions/.flow-learn-v1").exists(),"{case}");
    }
}

fn model_calls(calls: Vec<Value>) -> Option<Vec<Value>> {
    let list: Vec<_> = calls.iter().enumerate().map(|(i,a)| json!({
        "index":i,"id":format!("request{i}"),"function":{"name":a["tool"],"arguments":a["args"].to_string()}
    })).collect();
    Some(vec![json!({"choices":[{"delta":{"tool_calls":list},"finish_reason":"tool_calls"}]})])
}

#[tokio::test]
async fn six_independent_operations_in_one_provider_turn_preserve_order_and_ids() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut calls = vec![];
    for i in 0..5 {
        let path = format!("{i}.txt");
        std::fs::write(root.path().join(&path),format!("content-{i}")).unwrap();
        calls.push(json!({"action":"call","tool":"read","args":{"path":path}}));
    }
    calls.insert(4,json!({"action":"call","tool":"bash","args":{"command":"echo hello"}}));
    let (url,requests) = capturing_server(vec![model_calls(calls),text_reply("done")]).await;
    s.model.model.base_url = url;
    let mut groups = vec![];
    let out = run_turn(&mut s,Some(user_message("inspect",&[])), &mut |e| {
        if let TurnEvent::ToolParallel { ids } = e { groups.push(ids.len()); }
    }).await;
    assert!(out.error.is_none(),"{out:?}");
    assert_eq!(groups,vec![4]);
    let rows: Vec<_> = s.history.items().iter().filter(|m|m["role"]=="toolResult").collect();
    assert_eq!(rows.len(),6);
    for (i,row) in rows.iter().enumerate() {
        assert_eq!(row["toolCallId"],format!("request{i}"));
        assert_eq!(row["isError"],false,"{row}");
    }
    assert!(text_content(&rows[5]["content"]).contains("content-4"));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(),2);
    let req: Value = serde_json::from_str(&requests[1]).unwrap();
    assert_eq!(req["messages"].as_array().unwrap().iter().filter(|m|m["role"]=="tool").count(),6);
}

#[tokio::test]
async fn batch_handles_single_call_clients_and_preflights_every_leaf() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"),"one\ntwo\nthree").unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let request = json!({"action":"batch","calls":[
        {"tool":"read","args":{"path":"a.txt","limit":1}},
        {"tool":"read","args":{"path":"a.txt","offset":3}}
    ]});
    let result = invoke(&mut state,&mut s,request.clone()).await;
    assert_eq!(result["isError"],false,"{result}");
    assert_eq!(body(&result)["results"][1]["text"],"3|three");
    let mut rejected = request.clone();
    rejected["calls"][1]["args"]["_hostApprovedConfirmed"] = json!(true);
    assert_eq!(invoke(&mut state,&mut s,rejected).await["isError"],true);
    let mut invalid = [
        ("one".into(),"flow".into(),json!({"action":"call","tool":"write","args":{"path":"bad","content":"bad"}})),
        ("two".into(),"flow".into(),request.clone()),
    ];
    let (results,_) = state.dispatch(&mut s,&mut invalid,&mut |_|{}).await;
    assert_eq!(results.len(),2);
    assert!(results.iter().all(|v|v["isError"]==true));
    assert!(!root.path().join("bad").exists());
    s.max_tool_rounds = Some(1);
    assert_eq!(invoke(&mut state,&mut s,request).await["isError"],true);
    invalid[1].2 = invalid[0].2.clone();
    let (results,_) = state.dispatch(&mut s,&mut invalid,&mut |_|{}).await;
    assert!(results.iter().all(|v|v["isError"]==true));
    assert!(!root.path().join("bad").exists());
}

#[tokio::test]
async fn failed_read_keeps_independent_reads_and_prevents_a_following_write() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a"),"ok").unwrap();
    let mut s = session(root.path());
    let mut calls = [
        ("one".into(),"flow".into(),json!({"action":"call","tool":"read","args":{"path":"missing"}})),
        ("two".into(),"flow".into(),json!({"action":"call","tool":"read","args":{"path":"a"}})),
        ("three".into(),"flow".into(),json!({"action":"call","tool":"write","args":{"path":"bad","content":"bad"}})),
    ];
    let (results,_) = State::default().dispatch(&mut s,&mut calls,&mut |_|{}).await;
    assert_eq!(results.iter().map(|v|v["isError"]==true).collect::<Vec<_>>(),vec![true,false,true]);
    assert!(!root.path().join("bad").exists());
}

#[tokio::test]
async fn native_data_reads_then_conditional_script_share_one_scheduler() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(dir.join("counts.csv"),"10\n20").unwrap();
    std::fs::write(dir.join("limit.txt"),"15").unwrap();
    let mut s = session(dir);
    let mut state = State::default();
    let mut inputs = [
        ("a".into(),"read".into(),json!({"path":"counts.csv"})),
        ("b".into(),"read".into(),json!({"path":"limit.txt"})),
    ];
    let (rows,_) = state.dispatch(&mut s,&mut inputs,&mut |_|{}).await;
    assert_eq!(rows.len(),2);
    assert!(rows.iter().all(|r| r["isError"]==false));
    let question = invoke(&mut state,&mut s,json!({"action":"run","items":[10,20,30],
        "code":"return item<=15 ? 'low' : await decide('above',item)"})).await;
    assert_eq!(body(&question)["groups"][0]["count"],2);
    let (blocked,_) = state.dispatch(&mut s,&mut inputs,&mut |_|{}).await;
    assert!(blocked.iter().all(|r| r["isError"]==true));
    let done = invoke(&mut state,&mut s,json!({"action":"resume","token":body(&question)["token"],
        "answers":{"above":"high"}})).await;
    assert_eq!(body(&done)["results"][0]["value"],"low");
    assert_eq!(body(&done)["results"][2]["value"],"high");
}

#[tokio::test]
async fn implicit_document_and_table_survey_recovers_and_rereads_before_first_model_call() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let prompt = "按本月结算说明汇总订单金额";
    std::fs::write(dir.join("结算说明.md"),"use column total").unwrap();
    std::fs::write(dir.join("orders.csv"),"total\n125").unwrap();
    let (url,bodies) = capturing_server(vec![
        model_calls(vec![json!({"tool":"read","args":{"path":"missing.txt"}})]),
        model_calls(vec![json!({"tool":"read","args":{"path":"结算说明.md"}}),
            json!({"tool":"read","args":{"path":"orders.csv"}})]),
        text_reply("125"),text_reply("306")
    ]).await;
    let mut s = learning_session(dir);
    s.model.model.base_url = url.clone();
    let out = run_turn(&mut s,Some(user_message(prompt,&[])),&mut |_|{}).await;
    assert!(out.error.is_none(),"{out:?}");
    assert_eq!(bodies.lock().unwrap().len(),3);
    std::fs::write(dir.join("orders.csv"),"total\n306").unwrap();
    let mut next = learning_session(dir);
    next.model.model.base_url = url;
    let mut groups = vec![];
    let out = run_turn(&mut next,Some(user_message(prompt,&[])),&mut |e| {
        if let TurnEvent::ToolParallel { ids } = e { groups.push(ids.len()); }
    }).await;
    assert!(out.error.is_none(),"{out:?}");
    assert_eq!(groups,vec![2]);
    let req = bodies.lock().unwrap();
    assert_eq!(req.len(),4,"three requests on discovery and one on reuse");
    assert!(req[3].contains("306") && req[3].contains("use column total"));
    assert!(!req[3].contains("missing.txt"));
    let evidence = next.history.items().iter().find(|m|m["novaLearn"]["kind"]=="evidence").unwrap();
    assert_eq!(evidence["novaLearn"]["changed"],1);
    assert_eq!(evidence["novaLearn"]["failed"],0);
}

#[tokio::test]
async fn search_enriches_missing_definitions_and_relocates_them_on_reuse() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let question = "梳理订单校验的实现及调用链";
    let file = dir.join("orders.rs");
    std::fs::write(&file,"fn submit_order(){ validate_order(); }\nfn validate_order() { /* v1 */ }").unwrap();
    let mut s = learning_session(dir);
    s.tools = tools::tool_set(false,true,false);
    enable(&mut s.tools,false,false);
    let mut state = State::default();
    assert!(!begin(&mut state,&mut s,question).await);
    let mut out = text_outcome("Polaris\n文件清单（1 个文件）：\n- orders.rs: 1-1\n\nfn submit_order(){ validate_order(); }",false);
    learn::source::enrich(&s,&json!({}),&mut out).await;
    assert_eq!(out.details.as_ref().unwrap()["flowDefinitions"],1);
    let content = text_content(&json!(out.content));
    assert!(content.contains("2|fn validate_order() { /* v1 */ }"),"{content}");
    let reply = finish("p","polaris",out,&mut |_|{});
    state.lesson.as_mut().unwrap().native(&s,&("p".into(),"polaris".into(),json!({})),&reply);
    teach(&mut state,&mut s,"orders.rs 通过 validate_order 校验。").await;
    std::fs::write(&file,"// moved\n\n\nfn validate_order() { /* v2 */ }").unwrap();
    let mut next = learning_session(dir);
    next.tools = tools::tool_set(false,true,false);
    enable(&mut next.tools,false,false);
    assert!(!begin(&mut state,&mut next,question).await);
    let last = next.history.items().last().unwrap();
    assert_eq!(last["novaLearn"]["changed"],1,"{last}");
    assert!(text_content(&last["content"]).contains("4|fn validate_order() { /* v2 */ }"));
    std::fs::write(&file,"// deleted symbol").unwrap();
    let mut other = learning_session(dir);
    other.tools = tools::tool_set(false,true,false);
    enable(&mut other.tools,false,false);
    assert!(!begin(&mut State::default(),&mut other,question).await);
    assert_eq!(other.history.items().len(),1);
}

#[tokio::test]
async fn implicit_reads_do_not_replay_sensitive_paths_or_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for (name,write) in [("password.txt",false),(".private.txt",false),("report.txt",true)] {
        let mut s = learning_session(dir);
        let mut state = State::default();
        let q = format!("汇总本周资料 {}",uuid::Uuid::new_v4());
        std::fs::write(dir.join(name),"data").unwrap();
        assert!(!begin(&mut state,&mut s,&q).await);
        let _ = invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":name}})).await;
        if write {
            let res = invoke(&mut state,&mut s,json!({"action":"call","tool":"write","args":{"path":"out","content":"result"}})).await;
            assert_eq!(res["isError"],false);
            std::fs::remove_file(dir.join("out")).unwrap();
        }
        teach(&mut state,&mut s,"summary").await;
        let mut next = learning_session(dir);
        assert!(!begin(&mut state,&mut next,&q).await);
        assert!(next.history.items().iter().all(|m|m["role"]!="toolResult"));
        assert!(!dir.join("out").exists());
    }
}

#[tokio::test]
async fn generic_batch_hint_keeps_groups_but_no_data_and_never_repeats_writes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut s = learning_session(dir);
    let mut flow = State::default();
    let q = "汇总当前排期并创建交接文档";
    assert!(!begin(&mut flow,&mut s,q).await);
    std::fs::write(dir.join("schedule.txt"),"Tuesday").unwrap();
    let mut ops = [
        ("a".into(),"context_budget".into(),json!({})),
        ("b".into(),"read".into(),json!({"path":"schedule.txt"})),
        ("c".into(),"write".into(),json!({"path":"note.txt","content":"HANDOFF-PRIVATE"})),
    ];
    let (results,_) = flow.dispatch(&mut s,&mut ops,&mut |_|{}).await;
    assert!(results.iter().all(|r|r["isError"]==false),"{results:?}");
    teach(&mut flow,&mut s,"done").await;
    std::fs::remove_file(dir.join("note.txt")).unwrap();
    let mut next = learning_session(dir);
    assert!(!begin(&mut State::default(),&mut next,q).await);
    let data = text_content(&next.history.items().last().unwrap()["content"]);
    assert!(data.contains("context_budget + read + write"),"{data}");
    assert!(!data.contains("note.txt") && !data.contains("HANDOFF-PRIVATE"));
    assert!(!dir.join("note.txt").exists());
}

#[tokio::test]
async fn wide_native_batches_keep_the_parallel_cap_and_each_receipt() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut ops = vec![];
    for i in 0..19 {
        let file = format!("data-{i}.csv");
        std::fs::write(root.path().join(&file),format!("{i}")).unwrap();
        ops.push((i.to_string(),"read".to_string(),json!({"path":file})));
    }
    let mut groups = vec![];
    let mut state = State::default();
    let (results,_) = state.dispatch(&mut s,&mut ops,&mut |e| {
        if let TurnEvent::ToolParallel {ids} = e { groups.push(ids.len()); }
    }).await;
    assert_eq!(groups, vec![8,8,3]);
    assert_eq!(results.len(),19);
    for (i,result) in results.iter().enumerate() {
        assert_eq!(result["toolCallId"],i.to_string());
        assert_eq!(text_content(&result["content"]),format!("1|{i}"));
    }
}

#[tokio::test]
async fn new_evidence_wins_over_twenty_prefetches_and_a_full_search_manifest() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let q = "梳理当前交接方案并核对发布日期";
    let mut state = State::default();
    let mut s = learning_session(dir);
    assert!(!begin(&mut state,&mut s,q).await);
    let mut ops = Vec::new();
    for i in 0..20 {
        let file = format!("area{i}.md");
        std::fs::write(dir.join(&file),format!("archived material {i}")).unwrap();
        ops.push((i.to_string(),"read".into(),json!({"path":file})));
    }
    let (reads,_) = state.dispatch(&mut s,&mut ops,&mut |_|{}).await;
    assert_eq!(reads.len(),20);
    teach(&mut state,&mut s,"archived material").await;
    let mut s = learning_session(dir);
    assert!(!begin(&mut state,&mut s,q).await);
    assert_eq!(s.history.items().last().unwrap()["novaLearn"]["reads"],20);
    let mut search = "Polaris\n文件清单（24 个文件）：\n".to_string();
    for i in 0..24 {
        search.push_str(&format!("- area{i}.md: 1-1\n"));
    }
    let result = finish("p","polaris",text_outcome(search,false),&mut |_|{});
    state.lesson.as_mut().unwrap().native(&s,&("p".into(),"polaris".into(),json!({})),&result);
    std::fs::write(dir.join("决议.csv"), "项目,版本\n出库,2030-08-12").unwrap();
    let r = invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"决议.csv"}})).await;
    assert_eq!(r["isError"],false);
    teach(&mut state,&mut s,"决议.csv 确认出库发布日期为 2030-08-12").await;

    for _ in 0..2 {
        let mut next = learning_session(dir);
        assert!(!begin(&mut state,&mut next,q).await);
        let receipts: Vec<_> = next.history.items().iter().filter(|m|m["role"]=="toolResult").collect();
        assert_eq!(receipts.len(),1);
        assert!(text_content(&receipts[0]["content"]).contains("2030-08-12"));
        // Simply answering from a prefetch must not replace a good lesson.
        teach(&mut state,&mut next,"信息已核对").await;
    }
}

#[tokio::test]
async fn long_documents_keep_the_cited_passage_and_read_fresh_changes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let q = "汇总本季度区域配送约定";
    let file = dir.join("notes.md");
    let original = format!("{}沿海地区配送时限为 72 小时\n", "unrelated material\n".repeat(300));
    std::fs::write(&file,&original).unwrap();
    let mut state = State::default();
    let mut s = learning_session(dir);
    assert!(!begin(&mut state,&mut s,q).await);
    let _ = invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"notes.md"}})).await;
    teach(&mut state,&mut s,"沿海地区配送时限为 72 小时").await;
    std::fs::write(&file,original.replace("72","48")).unwrap();
    let mut next = learning_session(dir);
    assert!(!begin(&mut state,&mut next,q).await);
    let last = next.history.items().last().unwrap();
    assert_eq!(last["novaLearn"]["changed"],1);
    assert!(text_content(&last["content"]).contains("301|沿海地区配送时限为 48 小时"));
}

#[tokio::test]
async fn adjacent_definitions_share_one_read_but_can_move_apart() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let q = "核对注册和发布的处理条件";
    let file = dir.join("actions.py");
    std::fs::write(&file,"def register_item(): pass\ndef publish_item(): pass").unwrap();
    let mut state = State::default();
    let mut s = learning_session(dir);
    assert!(!begin(&mut state,&mut s,q).await);
    let _ = invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"actions.py"}})).await;
    teach(&mut state,&mut s,"register_item 和 publish_item 都是空实现").await;
    let mut next = learning_session(dir);
    assert!(!begin(&mut state,&mut next,q).await);
    let receipt = next.history.items().last().unwrap();
    assert_eq!(receipt["novaLearn"]["reads"],1);
    assert_eq!(receipt["novaLearn"]["missing"],0);
    assert!(text_content(&receipt["content"]).contains("2|def publish_item"));
    std::fs::write(&file,format!("def register_item(): pass\n{}def publish_item(): return 1", "# doc\n".repeat(90))).unwrap();
    let mut moved = learning_session(dir);
    assert!(!begin(&mut State::default(),&mut moved,q).await);
    let last = moved.history.items().last().unwrap();
    assert_eq!(last["novaLearn"]["reads"],2);
    assert_eq!(last["novaLearn"]["changed"],2);
    assert!(text_content(&last["content"]).contains("92|def publish_item(): return 1"));
}

#[test]
fn only_visible_identical_ranges_are_folded_in_model_projection() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let line = "material that should never be returned twice.".repeat(4);
    let mut seed = finish("host","read",text_outcome(format!("[m00001] 2|{line}\r\n3|previous"),false),&mut |_|{});
    seed["novaEvidence"] = json!({"path":"notes.md","line":2});
    let search = format!("## {}:1-3\nleft\n{line}\ncurrent\n\n## other.md:2-2\n{line}\n",dir.join("notes.md").display());
    let search = finish("p","polaris",text_outcome(search,false),&mut |_|{});
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"notes.md"}}]});
    let read = finish("r","read",text_outcome(format!("[m00004] 2|{line}\n3|current"),false),&mut |_|{});
    let original = vec![seed,search.clone(),call.clone(),read.clone()];
    let mut view = original.clone();
    let fresh = view.clone();
    projection.project(dir,&mut view,&fresh,&mut ledger);
    let shown = text_content(&view[1]["content"]);
    assert_eq!(shown.matches(&line).count(),1,"{shown}");
    assert!(shown.contains("left") && shown.contains("current") && shown.contains("[Flow Learn]"));
    assert!(text_content(&view[3]["content"]).starts_with("[m00004] [Flow Learn]"));
    assert!(text_content(&view[3]["content"]).contains("3|current"));
    assert!(!text_content(&view[3]["content"]).contains(&line));
    assert_eq!(original[3],read);
    let mut trimmed = original[1..].to_vec();
    let fresh = trimmed.clone();
    projection.project(dir,&mut trimmed,&fresh,&mut ledger);
    assert_eq!(trimmed,original[1..]);
    let mut reset = vec![original[0].clone(),user_message("新问题",&[]),search.clone(),call,read.clone()];
    let fresh = reset.clone();
    projection.project(dir,&mut reset,&fresh,&mut ledger);
    assert_eq!(reset[2],search);
    assert_eq!(reset[4],read);
}

#[tokio::test]
async fn repeated_read_keeps_one_copy_on_wire_and_both_in_history() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let q = "根据区域清单汇总状态";
    let marker = "distinctive-fresh-evidence-".repeat(5);
    std::fs::write(dir.join("regions.txt"),&marker).unwrap();
    let mut state = State::default();
    let mut s = learning_session(dir);
    assert!(!begin(&mut state,&mut s,q).await);
    let _ = invoke(&mut state,&mut s,json!({"action":"call","tool":"read","args":{"path":"regions.txt"}})).await;
    teach(&mut state,&mut s,"清单已核实").await;
    let (url, bodies) = capturing_server(vec![
        model_calls(vec![json!({"tool":"read","args":{"path":"regions.txt"}})]), text_reply("accepted")
    ]).await;
    let mut next = learning_session(dir);
    next.model.model.base_url = url;
    let out = run_turn(&mut next,Some(user_message(q,&[])), &mut |_|{}).await;
    assert!(out.error.is_none(),"{out:?}");
    let req = bodies.lock().unwrap();
    assert_eq!(req.len(),2);
    assert_eq!(req[1].matches(&marker).count(),1);
    assert_eq!(next.history.items().iter().filter(|m|m["role"]=="toolResult"
        && text_content(&m["content"]).contains(&marker)).count(),2);
}

mod trace;
mod compound;

#[tokio::test]
async fn flow_inspector_tracks_rounds_without_recording_arguments_or_legacy_requests() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    std::fs::write(dir.join("private-source.txt"),"private-payload").unwrap();
    for enabled in [true,false] {
        let mut s = learning_session(dir);
        if !enabled { s.tools.retain(|t|t.name!="flow"); }
        let tid = uuid::Uuid::new_v4().to_string();
        s.nova_thread_id = Some(tid.clone());
        let (url,_) = capturing_server(vec![
            model_calls(vec![json!({"tool":"read","args":{"path":"private-source.txt"}}),
                json!({"tool":"read","args":{"path":"absent.txt"}})]),
            text_reply("private-reply")
        ]).await;
        s.model.model.base_url = url;
        let mut phases = vec![];
        let result = run_turn(&mut s,Some(user_message("private-prompt",&[])), &mut |event| {
            if matches!(event,TurnEvent::MessageStart {..}|TurnEvent::ToolStart {..}) {
                if let Some(view) = monitor::inspect(&tid,0) { phases.push(view["phase"].clone()); }
            }
        }).await;
        assert!(result.error.is_none());
        if !enabled {
            assert!(monitor::inspect(&tid,0).is_none() && phases.is_empty());
            continue;
        }
        let view = monitor::inspect(&tid,0).unwrap();
        assert_eq!(phases,vec![json!("model"),json!("tools"),json!("tools"),json!("model")]);
        assert_eq!(view["phase"],"ended");
        assert_eq!(view["models"],2);
        assert_eq!(view["batches"],1);
        assert_eq!(view["multi"],1);
        assert_eq!(view["failed"],1);
        assert_eq!(view["continuations"],0);
        assert_eq!(view["learn"],"unrecovered");
        assert_eq!(view["rows"][1]["parallel"],2);
        assert_eq!(view["rows"][1]["calls"][1]["status"],"failed");
        assert!(!view.to_string().contains("private-"));
        assert!(monitor::inspect("other-session",0).is_none());
        assert_eq!(monitor::inspect(&tid,view["revision"].as_u64().unwrap()).unwrap()["unchanged"],true);
    }
}

#[test]
fn fold_ordinary_search_and_read_only_when_original_is_still_visible() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let mut projection = EvidenceView::default();
    let mut ledger = Default::default();
    let long = "same source content, byte for byte ".repeat(6);
    let search = |id: &str, after: &str| {
        let source = format!("Polaris\n文件清单（1 个文件）：\n- source.rs: 7-9\n\n## {}:7-9\n{long}\n{after}\ntail\n",dir.join("source.rs").display());
        finish(id,"polaris",text_outcome(source,false),&mut |_|{})
    };
    let a = search("p1","before");
    let b = search("p2","changed");
    let call = json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":"r","arguments":{"path":"source.rs","offset":7}}]});
    let read = finish("r","read",text_outcome(format!("7|{long}\n8|new"),false),&mut |_|{});
    let mut live = vec![a.clone(),b.clone(),call.clone(),read.clone()];
    let fresh = live.clone();
    projection.project(dir,&mut live,&fresh,&mut ledger);
    assert_eq!(live[0],a);
    assert!(!text_content(&live[1]["content"]).contains(&long));
    assert!(text_content(&live[1]["content"]).contains("changed"));
    assert!(!text_content(&live[3]["content"]).contains(&long));
    assert!(text_content(&live[3]["content"]).contains("8|new"));
    let mut reset = vec![a,user_message("new request",&[]),b.clone()];
    let fresh = reset.clone();
    projection.project(dir,&mut reset,&fresh,&mut ledger);
    assert_eq!(reset[2],b);
    let mut evicted = vec![call,read.clone()];
    let fresh = evicted.clone();
    projection.project(dir,&mut evicted,&fresh,&mut ledger);
    assert_eq!(evicted[1],read);
}

#[tokio::test]
async fn independent_search_survives_peer_failure_but_effects_stay_blocked() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut calls = [
        ("missing".into(),"read".into(),json!({"path":"none"})),
        ("search".into(),"bash".into(),json!({"command":"rg -n needle notes.txt"})),
        ("effect".into(),"write".into(),json!({"path":"unsafe","content":"no"})),
    ];
    let mut parallel = vec![];
    let (results,_) = State::default().dispatch(&mut s,&mut calls,&mut |event| {
        if let TurnEvent::ToolParallel { ids }=event { parallel.push(ids); }
    }).await;
    assert_eq!(parallel,vec![vec!["missing".to_owned(),"search".to_owned()]]);
    // A runner may lack rg. The actual command should still have a receipt.
    assert_ne!(results[1]["details"]["flowSkipped"],true);
    assert_eq!(results[2]["details"]["flowSkipped"],true);
    assert!(!root.path().join("unsafe").exists());
}

#[test]
fn frozen_projection_survives_restart_and_cwd_but_cannot_reference_removed_source() {
    use crate::lyra::context::{ContextWindow,context_path};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let source = dir.join("evidence.md");
    let body = format!("1|{}", "重复内容".repeat(40));
    let pair = |id:&str| [
        json!({"role":"assistant","content":[{"type":"toolCall","name":"read","id":id,
            "arguments":{"path":source}}]}),
        finish(id,"read",text_outcome(body.clone(),false),&mut |_|{}),
    ];
    let mut raw = Vec::from(pair("first"));
    raw.extend(pair("second"));
    let load = || ContextWindow::load(dir,"prefix",200_000,0);
    let mut context = load();
    let mut projector = EvidenceView::default();
    let mut old = raw.clone();
    context.with_flow_folds(|ledger|projector.project(dir,&mut old,&[],ledger));
    assert_eq!(old,raw,"historical duplicates cannot be shortened retroactively");
    assert!(!context_path(dir,"prefix").exists());
    let next = pair("third");
    raw.extend(next.clone());
    let mut sent = raw.clone();
    context.with_flow_folds(|ledger|projector.project(dir,&mut sent,&next,ledger));
    assert_eq!(&sent[..4],old.as_slice());
    assert!(text_content(&sent[5]["content"]).contains("[Flow Learn]"));
    let ledger_file = std::fs::read_to_string(context_path(dir,"prefix")).unwrap();
    assert!(!ledger_file.contains("evidence.md") && !ledger_file.contains("重复内容"));
    let mut reopened = load();
    let mut retry = raw.clone();
    retry.push(user_message("new input",&[]));
    let other = dir.join("elsewhere");
    reopened.with_flow_folds(|ledger|EvidenceView::default().project(&other,&mut retry,&[],ledger));
    assert_eq!(&retry[..sent.len()],sent.as_slice());
    let mut evicted = raw[4..].to_vec();
    reopened.with_flow_folds(|ledger|projector.project(dir,&mut evicted,&[],ledger));
    assert_eq!(evicted,raw[4..]);
    let mut changed = raw.clone();
    changed[3]["content"][0]["text"] = json!("1|replacement");
    reopened.with_flow_folds(|ledger|projector.project(dir,&mut changed,&[],ledger));
    assert_eq!(changed[5],raw[5]);
}

#[tokio::test]
async fn provider_prefix_is_append_only_and_off_preserves_full_receipts() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let line = "exactly the same bytes from earlier.".repeat(9);
    std::fs::write(dir.join("proof.txt"),&line).unwrap();
    for (enabled,ctf) in [(true,false),(false,true),(false,false)] {
        let optimized = enabled || ctf;
        let mut s = if enabled {
            session(dir)
        } else {
            let mut s = test_session(String::new(), dir.to_path_buf());
            s.read_only = false;
            s.shell = Some(crate::lyra::prompt::detect_shell());
            s.tools.extend(tools::tool_set(false, false, false));
            s.ctf_enabled = ctf;
            if ctf { tools::upgrade_tools_for_ctf(&mut s.tools); }
            s
        };
        let data = tempfile::tempdir().unwrap();
        s.sessions_root = Some(data.path().to_owned());
        let read = |id:&str| Some(vec![json!({
            "choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"function":{
                "name":"read","arguments":json!({"path":"proof.txt","limit":match id { "one"=>2, "two"=>3, _=>4 }}).to_string()
            }}]},"finish_reason":"tool_calls"}]
        })]);
        let (url,bodies) = capturing_server(vec![read("one"),read("two"),read("three"),text_reply("ok")]).await;
        s.model.model.base_url=url;
        let out = run_turn(&mut s,Some(user_message("check",&[])),&mut |_|{}).await;
        assert!(out.error.is_none(),"{out:?}");
        let sent: Vec<Value> = bodies.lock().unwrap().iter().map(|b|serde_json::from_str(b).unwrap()).collect();
        assert_eq!(sent.len(),4);
        for pair in sent.windows(2) {
            let before = pair[0]["messages"].as_array().unwrap();
            let after = pair[1]["messages"].as_array().unwrap();
            assert!(after.starts_with(before));
            assert_eq!(pair[0]["tools"],pair[1]["tools"]);
        }
        let last = sent[3]["messages"].to_string();
        assert_eq!(last.matches(&line).count(),if optimized {1} else {3});
        if !optimized {
            assert!(!last.contains("Nova Learn"));
            assert!(!data.path().join(".scheduler-guide-v1").exists());
            assert!(!data.path().join(".flow-learn-v1").exists());
            assert!(!s.tools.iter().any(|t| matches!(t.name,"flow" | "ctf_flow")));
            assert!(s.tools.iter().find(|t|t.name=="read").unwrap().parameters["properties"].get("ranges").is_none());
            assert!(s.history.items().iter().all(|m|
                m["builtinSkillHints"]["ctf_evidence"].is_null() && m["builtinSkillHints"]["learn_package"].is_null()));
        }
        assert_eq!(last.matches("[CTF Learn]").count(),if ctf {2} else {0});
        assert_eq!(last.matches("[Flow Learn]").count(),if enabled {2} else {0});
        assert_eq!(s.history.items().iter().filter(|v|text_content(&v["content"]).contains(&line)).count(),3);
    }
}

#[tokio::test]
async fn native_chain_waits_past_background_threshold_and_does_not_reissue() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let wait = match s.shell.as_ref().unwrap().kind {
        crate::lyra::prompt::ShellKind::Bash => "sleep 11; echo yes",
        crate::lyra::prompt::ShellKind::PowerShell => "Start-Sleep -Seconds 11; Write-Output yes",
    };
    let mut calls = [
        ("test".into(),"bash".into(),json!({"command":wait,"timeout":30})),
        ("next".into(),"bash".into(),json!({"command":"echo flow-tail"})),
    ];
    let mut starts = Vec::new();
    let (results,_) = State::default().dispatch(&mut s,&mut calls,&mut |event| {
        if let TurnEvent::ToolStart { id,.. }=event {starts.push(id);}
    }).await;
    assert_eq!(starts,["test","next"]);
    assert_eq!(results[0]["details"]["exitCode"],0,"{results:?}");
    assert_eq!(results[1]["isError"],false);
    assert!(text_content(&results[1]["content"]).contains("flow-tail"));
    calls[0].2=json!({"command":"exit 7"});
    let (failed,_) = State::default().dispatch(&mut s,&mut calls,&mut |_|{}).await;
    assert_eq!(failed[0]["details"]["exitCode"],7);
    assert_eq!(failed[1]["details"]["flowSkipped"],true);
    assert!(!text_content(&failed[1]["content"]).contains("flow-tail"));
    assert!(tools::FLOW_WAIT_FOR_EXIT.try_with(|_| ()).is_err());
}
