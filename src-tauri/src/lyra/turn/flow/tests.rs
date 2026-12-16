use super::*;
use crate::lyra::turn::tests::{capturing_server, test_session, text_reply};
use crate::lyra::{history::user_message, turn::{run_turn, ConfirmPolicy}};

fn session(root: &std::path::Path) -> Session {
    let mut s = test_session(String::new(), root.to_path_buf());
    s.read_only = false;
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.tools.extend(tools::tool_set(false, false, false));
    s
}

async fn invoke(state: &mut State, s: &mut Session, args: Value) -> Value {
    let mut pool = SpeculativePool::default();
    let calls = [("test".to_owned(), "flow".to_owned(), args)];
    let (mut replies, _) = state.dispatch(s, &calls, &mut pool, &mut |_| {}).await;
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
    assert_eq!(bodies.lock().unwrap().len(),2);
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
    assert_eq!(invoke(&mut state,&mut s,json!({"code":"return 1"})).await["isError"],true);
    assert!(!tools::tool_set(true,false,false).iter().any(|t| t.name=="flow"));
}

#[tokio::test]
async fn native_confirmation_is_not_an_answer_to_decide() {
    let root = tempfile::tempdir().unwrap();
    let mut s = session(root.path());
    let mut state = State::default();
    s.confirm_policy = ConfirmPolicy::McpPause {allow_session:false,approved_token:None};
    let mut pool = SpeculativePool::default();
    let calls = [("risk".to_owned(),"flow".to_owned(),json!({
        "code":"return await call('browser_act',{confirm:true,steps:[{op:'click'}]})",
        "allow":["browser_act"]
    }))];
    let (result, pause) = state.dispatch(&mut s,&calls,&mut pool,&mut |_| {}).await;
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
