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
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        assert_eq!(request["tools"][0]["function"]["name"], "flow");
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
async fn a_provider_cannot_bypass_flow_but_legacy_mode_keeps_native_writes() {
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
        assert_eq!(root.path().join("result").exists(), !selected);
        let request: Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        let declared = request["tools"].as_array().unwrap();
        assert_eq!(declared.iter().any(|v| v["function"]["name"] == "flow"), selected);
        assert_eq!(declared.iter().any(|v| v["function"]["name"] == "write"), !selected);
        let result = s.history.items().iter().find(|v| v["role"] == "toolResult").unwrap();
        assert_eq!(result["isError"], selected);
    }
}

#[tokio::test]
async fn mixed_batches_and_legacy_bindings_never_execute() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    let args = json!({"path":"out","content":"BAD"});
    let mut mixed = [
        ("a".into(), "flow".into(), json!({"action":"call","tool":"write","args":args})),
        ("b".into(), "write".into(), args),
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
    assert!(visible(&s.tools)[0].parameters["properties"].get("code").is_none());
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
