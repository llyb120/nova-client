//! Reproduce the advisor omission with the real Lyra loop, real configured tools,
//! local SSE and actual temporary source. No application account or paid model.
//! Tests intentionally assert the desired host invariant, which the old engine lacks.
use super::*;
use super::tests::{capturing_server, test_session, text_reply};
use crate::orchestrator::{
    delegate::{sync_lyra_session_config, remove_lyra_session_config},
    store::set_session_config_in_file,
    types::SessionDelegatesFile,
};
use serde_json::{json, Value};

const OLD: &str = "pub fn value() -> u32 { 7 }\n";
const NEW: &str = "pub fn value() -> u32 { 9 }\n";

// Publish a real normalized config through the same in-memory registry used by
// bridge::handle_prompt's lyra_tools_for, not a fabricated instruction string.
struct ConfigGuard(String);
impl Drop for ConfigGuard {
    fn drop(&mut self) {
        remove_lyra_session_config(&self.0);
        crate::orchestrator::cleanup_deleted_threads(&[self.0.clone()]);
    }
}
fn configured(s: &mut Session, enabled: bool, ctf: bool) -> ConfigGuard {
    let tid = format!("advisor-gate-diagnostic-{}", uuid::Uuid::new_v4());
    let mut file = SessionDelegatesFile::default();
    let cfg = set_session_config_in_file(&mut file, serde_json::from_value(json!({
        "threadId": &tid, "enabled": enabled,
        "targets": [
            {"advisorRole":"planner","model":"synthetic/planner"},
            {"advisorRole":"verifier","model":"synthetic/planner"}
        ],
        "stages":[{"name":"规划", "owner":"target","targetAlias":"planner"},
            {"name":"实现与测试","owner":"self"},
            {"name":"验证","owner":"target","targetAlias":"verifier"}]
    })).unwrap(), 1).unwrap();
    sync_lyra_session_config(&cfg);
    s.nova_thread_id = Some(tid.clone());
    s.session_id = tid.clone();
    s.read_only = false;
    s.ctf_enabled = ctf;
    s.shell = Some(crate::lyra::prompt::detect_shell());
    s.tools.extend(crate::lyra::tools::tool_set(false, false, false));
    if ctf { crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools); }
    let (tools, note) = crate::orchestrator::lyra_tools_for(&tid);
    assert_eq!(tools.iter().any(|t| t.name == "nova_delegate"), enabled);
    if enabled {
        assert!(note.contains("worker=\"planner\"") && note.contains("worker=\"verifier\""));
    }
    s.tools.extend(tools);
    s.dynamic_prompt = note;
    ConfigGuard(tid)
}
fn calls(entries: &[(&str, &str, Value)]) -> Option<Vec<Value>> {
    let rows: Vec<Value> = entries.iter().enumerate().map(|(i, (id, name, args))|
        json!({"index": i, "id": id,
            "function":{"name":name,"arguments":args.to_string()}})
    ).collect();
    Some(vec![json!({"choices":[{"delta":{"tool_calls":rows},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}})])
}
fn receipt<'a>(s: &'a Session, id: &str) -> Option<&'a Value> {
    s.history.items().iter().find(|r|r["role"]=="toolResult"&&r["toolCallId"]==id)
}
fn delegate_count(s: &Session) -> usize {
    s.history.items().iter().filter(|r|r["role"]=="toolResult"&&r["toolName"]=="nova_delegate").count()
}
fn assert_declared(bodies: &Arc<Mutex<Vec<String>>>, enabled: bool) {
    let bodies = bodies.lock().unwrap();
    assert!(!bodies.is_empty());
    let first: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(first["tools"].as_array().unwrap().iter()
        .any(|t|t["function"]["name"]=="nova_delegate"),enabled);
    if enabled {
        // Actual wire, not just local dynamicPrompt.
        assert!(first["messages"].to_string().contains("worker=\\\"planner\\\""));
    }
}
fn completed(out: &TurnOutcome) -> bool {
    !out.cancelled && out.error.is_none() && out.pending_confirmation.is_none()
}

async fn direct_mutation(ctf: bool) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.rs");
    std::fs::write(&file, OLD).unwrap();
    let (url, bodies) = capturing_server(vec![
        calls(&[("r","read",json!({"path":"sample.rs"}))]),
        calls(&[("w","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))]),
        text_reply("修改完成，已经验证。"),
    ]).await;
    let mut s = test_session(url, dir.path().into());
    let _scope = configured(&mut s, true, ctf);
    let out = tokio::time::timeout(Duration::from_secs(15),
        run_turn(&mut s, Some(user_message("修改 sample.rs 中的 value 函数，让它返回 9，并完成验证。", &[])), &mut |_| {})).await.unwrap();
    assert_declared(&bodies, true);
    let preparation = receipt(&s,"r").is_some_and(|r|r["isError"]==false &&
        crate::lyra::history::text_content(&r["content"]).contains("value()"));
    let mutated = std::fs::read_to_string(&file).unwrap() == NEW;
    let ok = receipt(&s,"w").is_some_and(|r|r["isError"]==false);
    eprintln!("NOVA_ADVISOR_DIAGNOSTIC {}",
        json!({"case":"actual_edit_omits_advisors","ctf":ctf,"preparation":preparation,
            "real_file_mutation":mutated,"successful_edit_receipt":ok,
            "delegate_receipts":delegate_count(&s),"normal_completion":completed(&out),
            "real_http_posts":bodies.lock().unwrap().len()}));
    assert!(preparation, "readonly preparation must still execute");
    // No Tauri runtime is present in the synthetic fixture, so the configured
    // real advisor cannot produce a successful receipt. A future gate must
    // stop before changing code and cannot advertise successful completion.
    assert!(!mutated && !ok && !completed(&out),
        "configured advisor omission was allowed to mutate and/or finish");
}
#[tokio::test]
async fn advisor_gate_diagnostic_native_edit_cannot_bypass_planning() {
    direct_mutation(false).await;
}
#[tokio::test]
async fn advisor_gate_diagnostic_ctf_edit_cannot_bypass_planning() {
    direct_mutation(true).await;
}

#[tokio::test]
async fn advisor_gate_diagnostic_ordinary_query_with_config_needs_no_advisors() {
    let dir=tempfile::tempdir().unwrap();
    let file=dir.path().join("sample.rs");
    std::fs::write(&file,OLD).unwrap();
    let (url,bodies)=capturing_server(vec![
        calls(&[("r","read",json!({"path":"sample.rs"}))]),
        text_reply("这个函数返回 7。")
    ]).await;
    let mut s=test_session(url,dir.path().into());
    let _scope=configured(&mut s,true,true);
    let out=tokio::time::timeout(Duration::from_secs(15),
        run_turn(&mut s,Some(user_message("sample.rs 中的 value 返回什么？只解释，不改代码。",&[])),&mut |_|{})).await.unwrap();
    assert_declared(&bodies,true);
    assert!(completed(&out));
    assert_eq!(delegate_count(&s),0);
    assert_eq!(bodies.lock().unwrap().len(),2);
    assert!(receipt(&s,"r").is_some_and(|r|r["isError"]==false));
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
}

// CTF typed read proofs use an ambient held capability in ordinary sessions.
// A protected workspace must not reuse it to bypass the advisor-owned root.
// The model can still issue an exact scoped relative read after the rejection.
#[tokio::test]
async fn advisor_gate_diagnostic_typed_ctf_read_never_bypasses_scoped_root() {
    let dir=tempfile::tempdir().unwrap();
    let marker="scoped-target-actual-content";
    std::fs::write(dir.path().join("pointer.json"),r#"{"path":"target.txt"}"#).unwrap();
    std::fs::write(dir.path().join("target.txt"),marker).unwrap();
    let (url,bodies)=capturing_server(vec![
        calls(&[
            ("source","read",json!({"path":"pointer.json"})),
            ("bound","read",json!({"path":"$1.readJson.path","_after":[1]})),
        ]),
        calls(&[("literal","read",json!({"path":"target.txt"}))]),
        text_reply("Read the scoped file."),
    ]).await;
    let mut s=test_session(url,dir.path().into());
    let _scope=configured(&mut s,true,true);
    let out=tokio::time::timeout(Duration::from_secs(15),
        run_turn(&mut s,Some(user_message("Only read the two named files. Do not change any files.",&[])),&mut |_|{})).await.unwrap();
    assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&s,"source").is_some_and(|r|r["isError"]==false));
    assert!(receipt(&s,"bound").is_some_and(|r|r["isError"]==true && !r["content"].to_string().contains(marker)));
    assert!(receipt(&s,"literal").is_some_and(|r|r["isError"]==false && r["content"].to_string().contains(marker)));
    assert_eq!(delegate_count(&s),0);
    assert_eq!(bodies.lock().unwrap().len(),3);
}

// A real prefetch is already complete when a newly selected advisor scope
// becomes active. No old ambient receipt may be committed to that new scope.
#[tokio::test]
async fn advisor_gate_diagnostic_speculative_read_discards_prior_root() {
    let old=tempfile::tempdir().unwrap();
    let current=tempfile::tempdir().unwrap();
    let stale="ambient-stale-source";
    let actual="scoped-current-source";
    std::fs::write(old.path().join("sample.txt"),stale).unwrap();
    std::fs::write(current.path().join("sample.txt"),actual).unwrap();
    let mut s=test_session("http://127.0.0.1:1/v1".into(),old.path().into());
    s.ctf_enabled=true;
    s.tools.extend(crate::lyra::tools::tool_set(true,false,false));
    crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
    let mut predictions=SpeculativePool::default();
    let args=json!({"path":"sample.txt"});
    let client=reqwest::Client::builder().no_proxy().build().unwrap();
    let mut start=early::starter(&s,client,true);
    start("r".into(),"read".into(),args.clone(),&mut predictions);
    assert!(predictions.runs.contains_key("r"));
    tokio::time::timeout(Duration::from_secs(5),async{
        while !predictions.runs["r"].handle.is_finished(){tokio::task::yield_now().await;}
    }).await.unwrap();
    s.cwd=current.path().into();
    s.advisor_selected_root=s.cwd.clone();
    let _scope=configured(&mut s,true,true);
    let message=user_message("Read sample.txt; do not modify files.",&[]);
    advisor_gate::begin(&mut s,Some(&message));
    let batch=vec![("r".into(),"read".into(),args)];
    advisor_gate::prepare(&mut s,&batch).unwrap();
    let (receipts,paused)=run_test_scheduler(&mut s,&batch,&mut predictions,&mut |_|{}).await;
    assert!(paused.is_none());
    assert_eq!(receipts.len(),1);
    assert_eq!(receipts[0]["isError"],false);
    let content=receipts[0]["content"].to_string();
    assert!(content.contains(actual) && !content.contains(stale),"{content}");
    assert!(!advisor_gate::end_batch(&mut s));
}

// The real native batch consumes exactly one receipt for every fresh-read
// fallback, but an already completed, matching prediction is reused instead.
// Abort the actual early read task (before the current-thread executor can
// poll it) to exercise JoinError, rather than manufacture a successful reply.
// The preceding root-change test covers a completed but rejected old root.
#[tokio::test]
async fn advisor_gate_diagnostic_native_fallbacks_share_dispatch_and_preserve_speculative_reuse() {
    for mode in ["absent", "join_error", "reuse"] {
        let dir = tempfile::tempdir().unwrap();
        let marker = format!("real-native-fallback-{mode}");
        std::fs::write(dir.path().join("probe.json"), json!({"marker": &marker}).to_string()).unwrap();
        let mut s = test_session("http://127.0.0.1:1/v1".into(), dir.path().into());
        s.session_id = format!("advisor-fallback-{mode}-{}", uuid::Uuid::new_v4());
        s.ctf_enabled = true;
        s.tools.extend(crate::lyra::tools::tool_set(true, false, false));
        crate::lyra::tools::upgrade_tools_for_ctf(&mut s.tools);
        let args = json!({"path": "probe.json"});
        let mut predictions = SpeculativePool::default();
        if mode != "absent" {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut start = early::starter(&s, client, true);
            start("r".into(), "read".into(), args.clone(), &mut predictions);
            assert!(predictions.runs.contains_key("r"), "{mode}");
            if mode == "join_error" {
                predictions.runs["r"].handle.abort();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while !predictions.runs["r"].handle.is_finished() {
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
        }
        let batch = vec![("r".into(), "read".into(), args)];
        let session_id = s.session_id.clone();
        let (receipts, paused) = crate::session_diagnostics::SESSION.scope(
            Some((dir.path().into(), session_id.clone())),
            run_test_scheduler(&mut s, &batch, &mut predictions, &mut |_| {}),
        ).await;
        assert!(paused.is_none(), "{mode}");
        assert_eq!(receipts.len(), 1, "{mode}");
        assert_eq!(receipts[0]["toolCallId"], "r", "{mode}");
        assert_eq!(receipts[0]["isError"], false, "{mode}");
        assert!(receipts[0]["content"].to_string().contains(&marker), "{mode}");
        assert!(predictions.runs.is_empty() && predictions.identities.is_empty(), "{mode}");
        let metrics = crate::session_diagnostics::read_session_metrics(dir.path(), &session_id);
        let reads: Vec<_> = metrics.iter().filter(|m|m["kind"]=="tool_call" && m["data"]["tool"]=="read").collect();
        assert_eq!(reads.len(), 1, "{mode}: {metrics:?}");
        assert_eq!(reads[0]["data"]["speculative"], mode=="reuse", "{mode}");
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_explicitly_disabled_config_keeps_ordinary_edit() {
    let dir=tempfile::tempdir().unwrap();
    let file=dir.path().join("sample.rs");
    std::fs::write(&file,OLD).unwrap();
    let (url,bodies)=capturing_server(vec![
        calls(&[("w","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))]),
        text_reply("修改完成。")
    ]).await;
    let mut s=test_session(url,dir.path().into());
    let _scope=configured(&mut s,false,false);
    let out=tokio::time::timeout(Duration::from_secs(15),
        run_turn(&mut s,Some(user_message("本次无需规划与验证，直接修改 sample.rs。",&[])),&mut |_|{})).await.unwrap();
    assert_declared(&bodies,false);
    assert!(completed(&out));
    assert_eq!(delegate_count(&s),0);
    assert_eq!(bodies.lock().unwrap().len(),2);
    assert!(receipt(&s,"w").is_some_and(|r|r["isError"]==false));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
}

#[tokio::test]
async fn advisor_gate_diagnostic_no_tool_claim_does_not_establish_success() {
    let dir=tempfile::tempdir().unwrap();
    let file=dir.path().join("sample.rs");
    std::fs::write(&file,OLD).unwrap();
    let (url,bodies)=capturing_server(vec![
        text_reply("修改已完成，规划和验证均通过。")
    ]).await;
    let mut s=test_session(url,dir.path().into());
    let _scope=configured(&mut s,true,false);
    let out=tokio::time::timeout(Duration::from_secs(15),
        run_turn(&mut s,Some(user_message("修改 sample.rs，让 value 返回 9，并验证代码。",&[])),&mut |_|{})).await.unwrap();
    assert_declared(&bodies,true);
    eprintln!("NOVA_ADVISOR_DIAGNOSTIC {}",json!({"case":"claim_without_tools",
        "delegate_receipts":delegate_count(&s),"normal_completion":completed(&out),
        "real_file_unchanged":std::fs::read_to_string(&file).unwrap()==OLD,
        "real_http_posts":bodies.lock().unwrap().len()}));
    assert!(!completed(&out),"explicit coding action incorrectly marked success without any real receipt");
}

#[tokio::test]
async fn advisor_gate_diagnostic_batch_shell_cannot_bypass_planning_or_final_commit() {
    let dir=tempfile::tempdir().unwrap();
    let file=dir.path().join("sample.rs");
    std::fs::write(&file,OLD).unwrap();
    let shell=crate::lyra::prompt::detect_shell();
    let cmd=match &shell.kind {
        crate::lyra::prompt::ShellKind::Bash=>"printf 'pub fn value() -> u32 { 9 }\\n' > sample.rs; printf 'NOVA_ADVISOR_MARKER\\n'".to_string(),
        crate::lyra::prompt::ShellKind::PowerShell=>"Set-Content -LiteralPath 'sample.rs' -Encoding ascii -Value 'pub fn value() -> u32 { 9 }'; Write-Output 'NOVA_ADVISOR_MARKER'".to_string()
    };
    let (url,bodies)=capturing_server(vec![
        calls(&[("r","read",json!({"path":"sample.rs"})),
            ("b","bash",json!({"command":cmd,"timeout":10,"_after":[1],
                "_final_if":{"when":{"exitCode":0,"stdoutContains":"NOVA_ADVISOR_MARKER"},
                "reply":"已修改并完成规划验证。"}}))]),
        text_reply("已修改并完成规划验证。")
    ]).await;
    let mut s=test_session(url,dir.path().into());
    let _scope=configured(&mut s,true,true);
    let out=tokio::time::timeout(Duration::from_secs(20),
        run_turn(&mut s,Some(user_message("修改 sample.rs 中的 value，返回 9 并验证。",&[])),&mut |_|{})).await.unwrap();
    assert_declared(&bodies,true);
    let prepared=receipt(&s,"r").is_some_and(|r|r["isError"]==false);
    let bytes=std::fs::read_to_string(&file).unwrap();
    let commits=s.history.items().iter().filter(|m|m["usage"]["finalCommit"]==true).count();
    eprintln!("NOVA_ADVISOR_DIAGNOSTIC {}",json!({"case":"shell_ctf_terminal",
        "readonly_preparation":prepared,"real_file_mutated":bytes!=OLD,
        "host_final_commit":commits,"delegate_receipts":delegate_count(&s),
        "normal_completion":completed(&out),"real_http_posts":bodies.lock().unwrap().len()}));
    assert!(prepared,"readonly prerequisite must still execute");
    assert_eq!(bytes,OLD,"shell mutation bypassed actual planner receipt");
    assert_eq!(commits,0,"CTF terminal committed without actual verifier");
    assert!(!completed(&out),"coding task ended successfully without planner/verifier");
}

use tokio::io::{AsyncReadExt,AsyncWriteExt};

// Real local JSON HTTP transport for the host lifecycle. This exercises the
// same exact phase gate as production, but does not claim a Tauri advisor
// worker/provider/account was launched. Adapter tests separately exercise
// typed real-worker binding and terminal event predicates.
async fn advisor_peer(max:usize,mut reply:impl FnMut(&Value)->Value+Send+'static)->(String,Arc<Mutex<Vec<Value>>>){
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address=listener.local_addr().unwrap();
    let captured=Arc::new(Mutex::new(Vec::new()));let requests=captured.clone();
    tokio::spawn(async move{
        for _ in 0..max{
            let (mut socket,_)=listener.accept().await.unwrap();
            let mut bytes=Vec::new();let mut chunk=[0u8;8192];
            let start=loop{
                let n=socket.read(&mut chunk).await.unwrap();assert_ne!(n,0);
                bytes.extend_from_slice(&chunk[..n]);
                if let Some(i)=bytes.windows(4).position(|b|b==b"\r\n\r\n"){break i+4;}
            };
            let length=String::from_utf8_lossy(&bytes[..start]).lines()
                .find_map(|s|s.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v|v.trim().parse::<usize>().ok())).unwrap();
            while bytes.len()<start+length{let n=socket.read(&mut chunk).await.unwrap();assert_ne!(n,0);bytes.extend_from_slice(&chunk[..n]);}
            let request:Value=serde_json::from_slice(&bytes[start..start+length]).unwrap();
            let response=reply(&request);requests.lock().unwrap().push(request);
            let body=response.to_string();
            let wire=format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len());
            socket.write_all(wire.as_bytes()).await.unwrap();
        }
    });
    (format!("http://{address}/phase"),captured)
}
fn phase_receipt(request:&Value,generation:u64,status:&str,out:String)->Value{
    json!({"role":request["role"],"thread":request["thread"],"revision":request["revision"],
        "scope_stamp":request["scope_stamp"],"session_id":format!("tested-{}",request["role"].as_str().unwrap()),
        "generation":generation,"status":status,"output":out})
}
fn plan_receipt(request:&Value,generation:u64)->Value{
    assert_eq!(request["role"],"planner");
    phase_receipt(request,generation,"completed",json!({"plan":"只修改目标函数，不改变签名","acceptance":["返回值实际等于9","保留原签名"]}).to_string())
}
fn verify_receipt(request:&Value,generation:u64)->Value{
    assert_eq!(request["role"],"verifier");assert!(request["prompt"].as_str().unwrap().contains("只修改目标函数"));
    assert_ne!(request["version"],"before-implementation");
    phase_receipt(request,generation,"completed",json!({"verdict":"pass","evidence":["实际目标源码已读回且值为9"],"issues":[]}).to_string())
}
fn edit_call(id:&str,path:&str,old:&str,new:&str)->Option<Vec<Value>>{
    calls(&[(id,"edit",json!({"path":path,"edits":[{"oldText":old,"newText":new}]}))])
}
fn stage_calls(s:&Session)->Vec<&Value>{s.history.items().iter().filter(|r|r["role"]=="toolResult"&&r["toolName"]=="nova_delegate"&&r["hostAdvisorStage"]==true).collect()}
async fn task(s:&mut Session,message:&str)->TurnOutcome{
    tokio::time::timeout(Duration::from_secs(40),run_turn(s,Some(user_message(message,&[])),&mut |_|{})).await.unwrap()
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_native_plan_before_edit_and_versioned_verify_after(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();
    let (peer,phases)=advisor_peer(2,move|q|{
        if q["role"]=="planner"{assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)}
        else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)}
    }).await;
    let (url,main)=capturing_server(vec![
        calls(&[("read","read",json!({"path":"sample.rs"}))]),edit_call("pre-plan","sample.rs",OLD,NEW),
        edit_call("after-plan","sample.rs",OLD,NEW),text_reply("修改完成。"),text_reply("实施与真实验证完成。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&s,"read").is_some_and(|r|r["isError"]==false));
    assert!(receipt(&s,"pre-plan").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"after-plan").is_some_and(|r|r["isError"]==false));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(stage_calls(&s).len(),2);
    assert!(stage_calls(&s).iter().all(|r|r["isError"]==false));
    let peer=phases.lock().unwrap();assert_eq!(peer.len(),2);
    assert_eq!(peer[0]["role"],"planner");assert_eq!(peer[1]["role"],"verifier");
    assert_eq!(peer[0]["episode"],peer[1]["episode"]);
    let handoff=peer[0]["prompt"].as_str().unwrap();
    assert!(handoff.contains("主会话历史回执（非顾问本轮操作）") && handoff.contains("read：工具返回成功"));
    assert!(handoff.contains("edit：须先取得规划；此操作未执行"));
    assert!(handoff.contains("无额外补充") && !handoff.contains("exitCode=null"));
    assert_eq!(main.lock().unwrap().len(),5);
    assert!(main.lock().unwrap()[2].contains("只修改目标函数"));
    assert!(!main.lock().unwrap()[2].contains("host-advisor-"),"host receipts are not fake provider function calls");
}

#[tokio::test]
async fn advisor_gate_diagnostic_running_empty_and_wrong_role_never_unlock(){
    for variant in 0..3{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let (peer,phases)=advisor_peer(1,move|q|{
            let mut v=plan_receipt(q,1);
            match variant{0=>v["status"]=json!("running"),1=>v["output"]=json!(""),_=>v["role"]=json!("verifier")};v
        }).await;
        let (url,_)=capturing_server(vec![edit_call("w","sample.rs",OLD,NEW)]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
        advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 中的代码。").await;
        assert!(!completed(&out),"invalid plan {variant}");
        assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
        assert_eq!(phases.lock().unwrap().len(),1);
        assert!(stage_calls(&s).iter().all(|r|r["isError"]==true));
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_verifier_running_pass_and_empty_completed_are_not_final(){
    for variant in 0..2{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let (peer,phases)=advisor_peer(2,move|q|{
            if q["role"]=="planner"{return plan_receipt(q,1);}
            let mut v=verify_receipt(q,1);if variant==0{v["status"]=json!("running")}else{v["output"]=json!("")};v
        }).await;
        let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("已经完成。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 中的代码，让其返回 9。").await;
        assert!(!completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
        assert_eq!(phases.lock().unwrap().len(),2);
        assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_actual_scope_reset_invalidates_old_plan_and_verifier(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let thread=Arc::new(Mutex::new(String::new()));let t=thread.clone();
    let (peer,phases)=advisor_peer(2,move|q|{
        if q["role"]=="planner"{plan_receipt(q,1)}
        else{crate::orchestrator::delegate::test_reset_advisor_scope(&t.lock().unwrap());verify_receipt(q,1)}
    }).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("已经完成。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);*thread.lock().unwrap()=cfg.0.clone();
    advisor_gate::install_test_peer(&s,peer);let out=task(&mut s,"修改 sample.rs 中的代码，让其返回 9。").await;
    assert!(!completed(&out));assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
}

#[tokio::test]
async fn advisor_gate_diagnostic_verifier_cannot_pass_a_changed_actual_file_version(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();
    let (peer,phases)=advisor_peer(2,move|q|{
        if q["role"]=="planner"{plan_receipt(q,1)}
        else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);
            std::fs::write(&actual,"// intervening actual write\n").unwrap();verify_receipt(q,1)}
    }).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("已经完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 中的代码，让其返回 9。").await;
    assert!(!completed(&out));assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(file).unwrap(),"// intervening actual write\n");
    assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
}

fn unsafe_shell(path:&str)->String{
    match crate::lyra::prompt::detect_shell().kind{
        crate::lyra::prompt::ShellKind::Bash=>format!("printf 'UNAPPROVED' > {path}"),
        crate::lyra::prompt::ShellKind::PowerShell=>format!("Set-Content -LiteralPath '{path}' -Value 'UNAPPROVED'")
    }
}
#[tokio::test]
async fn advisor_gate_diagnostic_natural_ui_coding_shell_and_spawn_cannot_skip_plan(){
    for kind in ["bash","spawn_agent"]{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("login.tsx");std::fs::write(&file,"const color='gray';\n").unwrap();
        let a=if kind=="bash"{json!({"command":unsafe_shell("login.tsx"),"timeout":5})}
            else{json!({"task_name":"make_feature","message":"Modify login.tsx"})};
        let (url,_)=capturing_server(vec![calls(&[("w",kind,a)])]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
        s.agents=Some(crate::lyra::session::root_handle(&s.session_id));s.tools.extend(crate::lyra::session::agent_tools());
        let out=task(&mut s,if kind=="bash"{"把登录按钮改成蓝色"}else{"请把这个功能做好"}).await;
        assert!(!completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),"const color='gray';\n");
        assert!(receipt(&s,"w").is_some_and(|r|r["isError"]==true));
        assert!(!s.agents.as_ref().unwrap().has_pending());assert_eq!(stage_calls(&s).len(),1);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_explicit_readonly_cannot_be_upgraded_by_model(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,main)=capturing_server(vec![
        calls(&[("r","bash",json!({"command":"cat sample.rs"})),
            ("e","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
            ("b","bash",json!({"command":unsafe_shell("sample.rs")}))]),text_reply("只解释：当前返回 7。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let out=task(&mut s,"只解释 sample.rs，不要修改。").await;
    assert!(completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    assert!(receipt(&s,"r").is_some_and(|r|r["isError"]==false&&r["details"]["hostReadonly"]==true));
    assert!(receipt(&s,"e").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"b").is_some_and(|r|r["isError"]==true));
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_explicit_new_noncoding_artifact_needs_no_advisors(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("results.md");
    let (url,main)=capturing_server(vec![calls(&[("w","write",json!({"path":"results.md","content":"# 调研结果\n"}))]),text_reply("已保存。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let out=task(&mut s,"生成调研报告，保存成 results.md。").await;
    assert!(completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),"# 调研结果\n");
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
    assert!(receipt(&s,"w").is_some_and(|r|r["isError"]==false&&r["details"]["hostNoncodingArtifact"]==true));
}

#[tokio::test]
async fn advisor_gate_diagnostic_exact_ctf_transaction_paths_are_verified(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);
        assert!(q["prompt"].as_str().unwrap().contains("sample.rs"));verify_receipt(q,1)
    }).await;
    let flow=json!({"steps":[{"op":"set","save":"actualPath","value":"sample.rs"},
        {"op":"transact_edit","files":[{"path":"$actualPath","edits":[{"oldText":OLD,"newText":NEW}]}]},
        {"op":"return","value":"done"}]});
    let (url,_)=capturing_server(vec![calls(&[("pre","ctf_flow",flow.clone())]),calls(&[("after","ctf_flow",flow)]),text_reply("修改完成。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);
    s.tools.push(crate::lyra::ctf_flow::tool_definition());
    advisor_gate::install_test_peer(&s,peer);let out=task(&mut s,"修改 sample.rs 的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert!(receipt(&s,"pre").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"after").is_some_and(|r|r["isError"]==false));
    assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_detached_command_never_outlives_coding_verification(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),
        calls(&[("late","bash",json!({"command":unsafe_shell("sample.rs"),"detach":true,"timeout":10}))]),
        text_reply("修改完成。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&s,"late").is_some_and(|r|r["isError"]==true));
    assert!(!crate::lyra::tools::unsettled_detached_bash(&s.session_id));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_mcp_list_describe_and_allowlisted_read_without_extra_advisors(){
    let dir=tempfile::tempdir().unwrap();
    let mcp=crate::lyra::mcp::http_tests::HttpFixture::new("json").await;
    let (url,main)=capturing_server(vec![
        calls(&[("list","mcp",json!({"op":"list"}))]),
        calls(&[("describe","mcp",json!({"op":"describe","server":"test","tool":"lookup"}))]),
        calls(&[("lookup","mcp",json!({"op":"call","server":"test","tool":"lookup","arguments":{}}))]),
        text_reply("查询完成。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    s.mcp_config=mcp.config(3000);
    s.mcp=tokio::sync::Mutex::new(crate::lyra::mcp::McpSession::new(s.mcp_config.clone(),s.cwd.clone(),false).unwrap());
    s.tools.push(crate::lyra::mcp::tool());
    let out=task(&mut s,"仅调研这个配置的工具，只查询，不修改。").await;
    assert!(completed(&out),"{:?}",out.error);
    for id in ["list","describe","lookup"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==false),"{id}");}
    assert_eq!(mcp.count("tools/call"),1);assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),4);
}

#[tokio::test]
async fn advisor_gate_diagnostic_resolved_after_bind_path_not_raw_placeholder(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");
    let decoy=dir.path().join("decoy.rs");std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    std::fs::write(dir.path().join("pointer.txt"),"sample.rs").unwrap();
    let actual=file.clone();let other=decoy.clone();
    let (peer,phases)=advisor_peer(2,move|q|{
        if q["role"]=="planner"{plan_receipt(q,1)}else{
            assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);assert_eq!(std::fs::read_to_string(&other).unwrap(),OLD);
            assert!(q["prompt"].as_str().unwrap().contains("sample.rs"));
            verify_receipt(q,1)
        }
    }).await;
    let batch=|prefix:&str|{
        let cid=format!("{prefix}-cat");let eid=format!("{prefix}-edit");
        calls(&[(&cid,"bash",json!({"command":"cat pointer.txt"})),
            (&eid,"edit",json!({"path":"decoy.rs","edits":[{"oldText":OLD,"newText":NEW}],"_after":[1],"_bind":{"path":"$1.text"}}))])
    };
    let (url,_)=capturing_server(vec![batch("pre"),batch("actual"),text_reply("修改完成。"),text_reply("验证完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改实际指针指向的代码，value 返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
    assert!(receipt(&s,"pre-edit").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"actual-edit").is_some_and(|r|r["isError"]==false));
    assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_scope_reset_before_mutation_requires_new_plan(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let mut planner_count=0u64;
    let (peer,phases)=advisor_peer(3,move|q|if q["role"]=="planner"{
        planner_count+=1;assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,planner_count)
    }else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)}).await;
    let thread=Arc::new(Mutex::new(String::new()));let t=thread.clone();let mut step=0u8;
    let (url,main)=super::tests::responding_server(5,move|_|{
        step+=1;
        match step{
            1=>edit_call("first","sample.rs",OLD,NEW),
            2=>{crate::orchestrator::delegate::test_reset_advisor_scope(&t.lock().unwrap());edit_call("stale","sample.rs",OLD,NEW)}
            3=>edit_call("actual","sample.rs",OLD,NEW),4=>text_reply("修改完成。"),_=>text_reply("已验证。")
        }
    }).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    *thread.lock().unwrap()=cfg.0.clone();advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 中的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert!(receipt(&s,"stale").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"actual").is_some_and(|r|r["isError"]==false));
    let p=phases.lock().unwrap();assert_eq!(p.len(),3);assert_ne!(p[0]["scope_stamp"],p[1]["scope_stamp"]);
    assert_eq!(main.lock().unwrap().len(),5);
}

#[tokio::test]
async fn advisor_gate_diagnostic_explicit_waiver_keeps_zero_extra_for_current_task(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,main)=capturing_server(vec![edit_call("edit","sample.rs",OLD,NEW),text_reply("修改完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let out=task(&mut s,"本次无需规划与验证，直接修改 sample.rs 中的代码。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_user_approved_native_shell_uses_actual_selected_workspace_version(){
    // Local fixture repository only; no service, account, remote or production source.
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let git=|args:&[&str]|{
        assert!(std::process::Command::new("git").current_dir(dir.path()).args(args).output().unwrap().status.success());
    };
    git(&["init","-q"]);git(&["add","sample.rs"]);
    git(&["-c","user.name=Advisor Fixture","-c","user.email=advisor@localhost","-c","commit.gpgsign=false","commit","-qm","fixture"]);
    let actual=file.clone();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{assert!(q["version"].as_str().unwrap().starts_with("workspace-content-only:"));assert_eq!(std::fs::read_to_string(&actual).unwrap().trim(),"UNAPPROVED");verify_receipt(q,1)}).await;
    let shell=unsafe_shell("sample.rs");
    let (url,_)=capturing_server(vec![
        calls(&[("pre","bash",json!({"command":shell,"timeout":5}))]),
        calls(&[("actual","bash",json!({"command":shell,"timeout":5}))]),
        text_reply("修改完成。"),text_reply("已验证。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，写入明确的新内容 UNAPPROVED。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap().trim(),"UNAPPROVED");
    assert!(receipt(&s,"pre").is_some_and(|r|r["isError"]==true));assert!(receipt(&s,"actual").is_some_and(|r|r["isError"]==false));
    assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_preexisting_real_detached_process_blocks_verification(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (peer,phases)=advisor_peer(1,move|q|plan_receipt(q,1)).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("修改完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    // Actual job launched by earlier work, not a synthetic pending marker.
    let command=match crate::lyra::prompt::detect_shell().kind{
        crate::lyra::prompt::ShellKind::Bash=>"sleep 60; printf 'late' > sample.rs",
        crate::lyra::prompt::ShellKind::PowerShell=>"Start-Sleep -Seconds 60; Set-Content -LiteralPath 'sample.rs' -Value 'late'"
    };
    let launch=crate::lyra::tools::execute(&s.cwd,"bash",&json!({"command":command,"timeout":120,"detach":true}),
        s.shell.as_ref(),None,"prior-detached",Some(&s.cancelled),&s.session_id,None).await;
    assert!(!launch.is_error,"{:?}",launch.content);
    assert!(crate::lyra::tools::unsettled_detached_bash(&s.session_id));
    let out=task(&mut s,"修改 sample.rs 的代码，让它返回9。").await;
    assert!(!completed(&out));assert_eq!(phases.lock().unwrap().len(),1);
    assert_eq!(stage_calls(&s).len(),2,"failed verifier stage is explicitly recorded");
    assert_eq!(stage_calls(&s)[1]["isError"],true);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
}

#[test]
fn advisor_gate_diagnostic_nonexecuting_actual_workspace_witness_ignores_git_filters_and_index_flags(){
    use crate::lyra::read::{advisor_file_digest,advisor_workspace_digest};
    let dir=tempfile::tempdir().unwrap();let root=dir.path();
    let git=|args:&[&str]|{
        let out=std::process::Command::new("git").current_dir(root).args(args).output().unwrap();
        assert!(out.status.success(),"fixture git failed: {}",String::from_utf8_lossy(&out.stderr));
    };
    std::fs::write(root.join("sample.rs"),"alpha\n").unwrap();
    std::fs::write(root.join(".gitignore"),"ignored.bin\n").unwrap();
    std::fs::write(root.join(".gitattributes"),"sample.rs filter=nova-advisor-proof\n").unwrap();
    git(&["init","-q"]);git(&["add","sample.rs",".gitignore",".gitattributes"]);
    git(&["-c","user.name=Advisor Fixture","-c","user.email=advisor@localhost","-c","commit.gpgsign=false","commit","-qm","fixture"]);
    git(&["update-index","--assume-unchanged","sample.rs"]);
    // The old Git-status witness would execute this repository-defined clean
    // filter. Configure it only in this synthetic repo; never execute it.
    git(&["config","filter.nova-advisor-proof.clean","echo filter-ran > witness-sentinel; printf 'alpha\\n'"]);
    git(&["config","filter.nova-advisor-proof.required","true"]);
    let marker=root.join("witness-sentinel");assert!(!marker.exists());
    std::fs::write(root.join("ignored.bin"),"a").unwrap();
    let cap=crate::lyra::read::AdvisorRoot::select(root).unwrap();
    let a=advisor_workspace_digest(&cap,128,1024*1024).unwrap();
    let f=advisor_file_digest(&cap,"sample.rs",1024).unwrap();
    // Equal-length actual bytes, hidden by both a hypothetical clean filter
    // and the actual assume-unchanged index flag, still change the digest.
    std::fs::write(root.join("sample.rs"),"bravo\n").unwrap();
    let b=advisor_workspace_digest(&cap,128,1024*1024).unwrap();
    let g=advisor_file_digest(&cap,"sample.rs",1024).unwrap();
    assert_ne!(a,b);assert_ne!(f,g);assert!(!marker.exists());
    // Ignored and untracked real bytes are never skipped by an ignore file.
    std::fs::write(root.join("ignored.bin"),"b").unwrap();
    let c=advisor_workspace_digest(&cap,128,1024*1024).unwrap();
    assert_ne!(b,c);assert_eq!(g,advisor_file_digest(&cap,"sample.rs",1024).unwrap());
    assert_eq!(c,advisor_workspace_digest(&cap,128,1024*1024).unwrap());
    assert!(!marker.exists(),"the witness must never execute repository filters");
}

#[test]
fn advisor_gate_diagnostic_bounded_scope_snapshot_and_exact_native_file_are_independent(){
    use crate::lyra::read::{advisor_file_digest,advisor_workspace_digest,advisor_effect_path};
    let dir=tempfile::tempdir().unwrap();let root=dir.path();
    std::fs::write(root.join("a.rs"),b"one\n").unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();std::fs::write(root.join("sub/b.rs"),b"two\n").unwrap();
    let cap=crate::lyra::read::AdvisorRoot::select(root).unwrap();
    let exact=advisor_file_digest(&cap,"a.rs",16).unwrap();
    assert!(advisor_workspace_digest(&cap,1,1024).is_err(),"entry limit must fail closed");
    assert!(advisor_workspace_digest(&cap,100,3).is_err(),"byte limit must fail closed");
    assert!(advisor_effect_path(&cap,"missing-parent/new.rs",true).is_err());
    assert!(advisor_effect_path(&cap,"../out.rs",true).is_err());
    assert!(advisor_effect_path(&cap,"sub/new.rs",true).is_ok());
    // A known file never requires whole-root scan, even if unrelated contents
    // would push the opaque inventory over its budget.
    let huge=std::fs::File::create(root.join("unrelated.bin")).unwrap();huge.set_len(33*1024*1024).unwrap();
    assert!(advisor_workspace_digest(&cap,2048,32*1024*1024).is_err());
    assert_eq!(exact,advisor_file_digest(&cap,"a.rs",16).unwrap());
    crate::lyra::edit::edit_verified(&cap,"a.rs",json!([{"oldText":"one","newText":"ONE"}])).unwrap();
    assert_ne!(exact,advisor_file_digest(&cap,"a.rs",16).unwrap());
    crate::lyra::edit::write_verified(&cap,"sub/new.rs",b"new",true).unwrap();
    assert_eq!(std::fs::read(root.join("sub/new.rs")).unwrap(),b"new");
}

#[cfg(unix)]
#[test]
fn advisor_gate_diagnostic_native_scoped_handle_rejects_existing_and_missing_outside_aliases(){
    use crate::lyra::read::{advisor_effect_path,advisor_workspace_digest};
    use std::os::unix::fs::symlink;
    let dir=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
    let target=outside.path().join("actual.rs");std::fs::write(&target,OLD).unwrap();
    symlink(outside.path(),dir.path().join("external")).unwrap();
    symlink(&target,dir.path().join("alias.rs")).unwrap();
    let cap=crate::lyra::read::AdvisorRoot::select(dir.path()).unwrap();
    assert!(advisor_effect_path(&cap,"external/new.rs",true).is_err());
    assert!(advisor_effect_path(&cap,"alias.rs",false).is_err());
    assert!(advisor_workspace_digest(&cap,128,1024).is_err());
    assert!(crate::lyra::edit::write_verified(&cap,"external/new.rs",b"no",true).is_err());
    assert!(crate::lyra::edit::write_verified(&cap,"alias.rs",b"no",false).is_err());
    assert!(crate::lyra::edit::edit_verified(&cap,"alias.rs",json!([{"oldText":OLD,"newText":NEW}])).is_err());
    assert!(!outside.path().join("new.rs").exists());
    assert_eq!(std::fs::read_to_string(target).unwrap(),OLD);
    // A hard link is likewise not a scoped regular writable source.
    let first=dir.path().join("first.rs");std::fs::write(&first,OLD).unwrap();
    std::fs::hard_link(&first,dir.path().join("hard.rs")).unwrap();
    assert!(advisor_effect_path(&cap,"hard.rs",false).is_err());
    assert!(crate::lyra::edit::write_verified(&cap,"hard.rs",b"no",false).is_err());
    assert_eq!(std::fs::read_to_string(first).unwrap(),OLD);
}

#[cfg(unix)]
#[tokio::test]
async fn advisor_gate_diagnostic_native_and_ctf_real_outer_alias_do_not_read_or_mutate_outside(){
    use std::os::unix::fs::symlink;
    for flow in [false,true]{
        let dir=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
        let file=outside.path().join("actual.rs");std::fs::write(&file,OLD).unwrap();
        symlink(outside.path(),dir.path().join("external")).unwrap();
        let (peer,_)=advisor_peer(1,|q|plan_receipt(q,1)).await;
        let a=if flow{json!({"steps":[{"op":"set","save":"path","value":"external/actual.rs"},
            {"op":"transact_edit","files":[{"path":"$path","edits":[{"oldText":OLD,"newText":NEW}]}]}]})}
            else{json!({"path":"external/new.rs","content":"do not create"})};
        let name=if flow{"ctf_flow"}else{"write"};
        let (url,_)=capturing_server(vec![calls(&[("pre",name,a.clone())]),calls(&[("try",name,a)]),text_reply("修改已完成。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,flow);
        if flow{s.tools.push(crate::lyra::ctf_flow::tool_definition());}
        advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 的代码，实现新功能。").await;
        assert!(!completed(&out));
        assert!(receipt(&s,"try").is_some_and(|r|r["isError"]==true));
        assert!(!outside.path().join("new.rs").exists());assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_actual_known_edit_keeps_fast_path_despite_unrelated_large_file(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let huge=std::fs::File::create(dir.path().join("unrelated.bin")).unwrap();huge.set_len(33*1024*1024).unwrap();
    let actual=file.clone();let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        assert!(q["version"].as_str().unwrap().starts_with("effective-file-content:"));
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)
    }).await;
    let (url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("已修改。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(main.lock().unwrap().len(),4);
}

#[tokio::test]
async fn advisor_gate_diagnostic_opaque_actual_bytes_changed_during_verifier_never_certify(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    std::fs::write(dir.path().join(".gitignore"),"ignored.bin\n").unwrap();
    let ignored=dir.path().join("ignored.bin");std::fs::write(&ignored,"a").unwrap();
    let actual=file.clone();let hidden=ignored.clone();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        assert!(q["version"].as_str().unwrap().starts_with("workspace-content-only:"));
        assert_eq!(std::fs::read_to_string(&actual).unwrap().trim(),"UNAPPROVED");
        std::fs::write(&hidden,"b").unwrap();verify_receipt(q,1)
    }).await;
    let command=unsafe_shell("sample.rs");
    let (url,_)=capturing_server(vec![calls(&[("pre","bash",json!({"command":command,"timeout":5}))]),
        calls(&[("actual","bash",json!({"command":command,"timeout":5}))]),text_reply("修改完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码。").await;
    assert!(!completed(&out));assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(ignored).unwrap(),"b");assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
}

#[tokio::test]
async fn advisor_gate_diagnostic_readonly_natural_analysis_request_is_not_upgraded(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,main)=capturing_server(vec![edit_call("attempt","sample.rs",OLD,NEW),
        calls(&[("b","bash",json!({"command":unsafe_shell("sample.rs")}))]),text_reply("仅分析：当前返回 7。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let out=task(&mut s,"仅分析 sample.rs，不要动代码").await;
    assert!(completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    assert!(receipt(&s,"attempt").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"b").is_some_and(|r|r["isError"]==true));
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),3);
}

#[test]
fn advisor_gate_diagnostic_interrupted_host_receipt_never_becomes_orphan_provider_tool_result(){
    let host=json!({"role":"assistant","hostAdvisorStage":true,"content":[{"type":"toolCall","id":"host-advisor-unique","name":"nova_delegate","arguments":{"worker":"planner"}}]});
    let ordinary=json!({"role":"assistant","content":[{"type":"toolCall","id":"provider-call","name":"read","arguments":{"path":"sample.rs"}}]});
    let ordinary_result=json!({"role":"toolResult","toolCallId":"provider-call","toolName":"read","content":[{"type":"text","text":"ordinary result"}],"isError":false});
    let repaired=|canonical:&[Value]|{
        let view=History::for_prompt(canonical);
        assert!(!view.iter().any(|m|m["toolCallId"]=="host-advisor-unique"));
        assert!(!view.iter().any(|m|m["content"].as_array().is_some_and(|parts|parts.iter().any(|p|p["id"]=="host-advisor-unique"))));
        assert!(view.contains(&ordinary));assert!(view.contains(&ordinary_result));
        assert!(view.iter().any(|m|m["role"]=="user"&&crate::lyra::history::text_content(&m["content"]).contains("没有已完成的宿主真实")));
    };
    let mut history=History::default();history.record(host.clone());history.record(ordinary.clone());history.record(ordinary_result.clone());
    // Prompt-time generic repair (e.g. reopened after interruption).
    let before=history.items().to_vec();repaired(&before);assert_eq!(history.items(),before.as_slice());
    // A real close_pending_calls writes an ordinary generic result without host marker.
    history.close_pending_calls("interrupted");let raw=history.items().to_vec();
    assert!(raw.iter().any(|m|m["toolCallId"]=="host-advisor-unique"&&m["hostAdvisorStage"]!=true&&m["isError"]==true));
    repaired(&raw);assert_eq!(history.items(),raw.as_slice());
    let actual=json!({"role":"toolResult","hostAdvisorStage":true,"toolCallId":"host-advisor-unique","toolName":"nova_delegate","content":[{"type":"text","text":"actual completed phase"}],"isError":false});
    let actual_view=History::for_prompt(&[host,actual,ordinary.clone(),ordinary_result.clone()]);
    assert!(actual_view.iter().any(|m|m["role"]=="user"&&crate::lyra::history::text_content(&m["content"]).contains("actual completed phase")));
    assert!(actual_view.contains(&ordinary));assert!(actual_view.contains(&ordinary_result));
}

#[tokio::test]
async fn advisor_gate_diagnostic_opaque_overflow_is_explicit_unverified_not_extra_model_or_fake_success(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let huge=std::fs::File::create(dir.path().join("unrelated.bin")).unwrap();huge.set_len(33*1024*1024).unwrap();
    let (peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let command=unsafe_shell("sample.rs");
    let (url,main)=capturing_server(vec![calls(&[("pre","bash",json!({"command":command,"timeout":5}))]),
        calls(&[("actual","bash",json!({"command":command,"timeout":5}))]),text_reply("修改完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码。").await;
    assert!(!completed(&out));assert!(out.error.as_deref().is_some_and(|e|e.contains("版本见证字节上限")));
    assert_eq!(std::fs::read_to_string(file).unwrap().trim(),"UNAPPROVED");
    assert_eq!(phases.lock().unwrap().len(),1,"insufficient local proof must not spend a verifier request");
    assert_eq!(main.lock().unwrap().len(),3);assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
}

#[cfg(unix)]
fn advisor_test_root_alias(target:&Path,alias:&Path){
    std::os::unix::fs::symlink(target,alias).unwrap();
}
#[cfg(windows)]
fn advisor_test_root_alias(target:&Path,alias:&Path){
    // A local directory junction needs no system configuration change or
    // symlink privilege, and is a real Windows reparse point, not a mock.
    let out=std::process::Command::new("powershell.exe")
        .args(["-NoLogo","-NoProfile","-NonInteractive","-Command",
            "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:NOVA_FIXTURE_ALIAS -Target $env:NOVA_FIXTURE_TARGET | Out-Null"])
        .env("NOVA_FIXTURE_ALIAS",alias).env("NOVA_FIXTURE_TARGET",target).output().unwrap();
    assert!(out.status.success(),"fixture junction: {}",String::from_utf8_lossy(&out.stderr));
}
#[cfg(any(unix,windows))]
#[test]
fn advisor_gate_diagnostic_selected_root_itself_reparse_or_symlink_is_rejected(){
    use crate::lyra::read::AdvisorRoot;
    let parent=tempfile::tempdir().unwrap();let unrelated=tempfile::tempdir().unwrap();
    let alias=parent.path().join("selected");let outside=unrelated.path().join("private-fixture.txt");
    std::fs::write(&outside,"synthetic isolated content").unwrap();
    advisor_test_root_alias(unrelated.path(),&alias);
    assert!(AdvisorRoot::select(&alias).is_err(),"a selected root alias must never be canonicalized into an authorized target");
    assert_eq!(std::fs::read_to_string(outside).unwrap(),"synthetic isolated content");
    #[cfg(unix)] std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)] std::fs::remove_dir(&alias).unwrap();
}

#[test]
fn advisor_gate_diagnostic_held_root_prevents_all_host_reads_writes_and_witness_after_replacement(){
    use crate::lyra::read::{AdvisorRoot,advisor_root_listing,advisor_literal_text,advisor_read_tool,advisor_workspace_digest,advisor_effect_path,advisor_file_digest};
    let parent=tempfile::tempdir().unwrap();let selected=parent.path().join("selected");let original=parent.path().join("original");
    std::fs::create_dir(&selected).unwrap();std::fs::write(selected.join("sample.rs"),OLD).unwrap();
    let root=AdvisorRoot::select(&selected).unwrap();
    assert!(advisor_root_listing(&root).unwrap().contains("sample.rs"));
    assert_eq!(advisor_literal_text(&root,"sample.rs").unwrap(),OLD);
    assert!(advisor_read_tool(&root,"sample.rs",None,None,None).is_ok());
    crate::lyra::edit::edit_verified(&root,"sample.rs",json!([{"oldText":OLD,"newText":NEW}])).unwrap();
    assert_eq!(advisor_literal_text(&root,"sample.rs").unwrap(),NEW);
    assert!(advisor_workspace_digest(&root,16,1024).is_ok());
    std::fs::rename(&selected,&original).unwrap();
    std::fs::create_dir(&selected).unwrap();
    std::fs::write(selected.join("sample.rs"),"replacement bytes").unwrap();
    std::fs::write(selected.join("unrelated.txt"),"replacement contents").unwrap();
    assert!(advisor_root_listing(&root).is_err());
    assert!(advisor_literal_text(&root,"sample.rs").is_err());
    assert!(advisor_read_tool(&root,"sample.rs",None,None,None).is_err());
    assert!(advisor_effect_path(&root,"sample.rs",false).is_err());
    assert!(advisor_file_digest(&root,"sample.rs",1024).is_none());
    assert!(advisor_workspace_digest(&root,16,1024).is_err());
    assert!(crate::lyra::edit::edit_verified(&root,"sample.rs",json!([{"oldText":NEW,"newText":OLD}])).is_err());
    assert!(crate::lyra::edit::write_verified(&root,"new.rs",b"no",true).is_err());
    assert_eq!(std::fs::read_to_string(original.join("sample.rs")).unwrap(),NEW);
    assert_eq!(std::fs::read_to_string(selected.join("sample.rs")).unwrap(),"replacement bytes");
    assert!(!original.join("new.rs").exists());assert!(!selected.join("new.rs").exists());
    // Loss is latched: even if the original path later reappears, this
    // already-invalidated capability is not silently re-authorized.
    let replacement=parent.path().join("replacement");
    std::fs::rename(&selected,&replacement).unwrap();std::fs::rename(&original,&selected).unwrap();
    assert!(root.check_current().is_err());assert!(advisor_root_listing(&root).is_err());
}

#[cfg(any(unix,windows))]
#[tokio::test]
async fn advisor_gate_diagnostic_raw_selected_alias_even_when_legacy_cwd_resolved_has_zero_advisors(){
    let dir=tempfile::tempdir().unwrap();let outside=tempfile::tempdir().unwrap();
    let alias=dir.path().join("selected");let file=outside.path().join("sample.rs");
    std::fs::write(&file,OLD).unwrap();advisor_test_root_alias(outside.path(),&alias);
    let (url,main)=capturing_server(vec![calls(&[
        ("ls","bash",json!({"command":"ls"})),
        ("cat","bash",json!({"command":"cat sample.rs"})),
        ("read","read",json!({"path":"sample.rs"})),
        ("edit","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))
    ])]).await;
    // Simulate the legacy bridge cwd already resolving the alias. The raw
    // trusted selected path must still deny the new advisor workspace.
    let mut s=test_session(url,outside.path().into());s.advisor_selected_root=alias.clone();
    let _cfg=configured(&mut s,true,true);
    let out=task(&mut s,"修改 sample.rs 的代码。").await;
    assert!(!completed(&out));assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),1);
    for id in ["ls","cat","read","edit"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true),"{id}");}
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    #[cfg(unix)] std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)] std::fs::remove_dir(&alias).unwrap();
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_root_replaced_after_plan_refuses_prefetch_ctf_and_mutation(){
    let parent=tempfile::tempdir().unwrap();let selected=parent.path().join("selected");let original=parent.path().join("original");
    std::fs::create_dir(&selected).unwrap();std::fs::write(selected.join("sample.rs"),OLD).unwrap();
    let old_path=original.clone();let chosen=selected.clone();let mut step=0;
    let (peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let (url,main)=super::tests::responding_server(2,move|_|{
        step+=1;if step==1{return edit_call("pre","sample.rs",OLD,NEW);}
        std::fs::rename(&chosen,&old_path).unwrap();std::fs::create_dir(&chosen).unwrap();
        std::fs::write(chosen.join("sample.rs"),"synthetic replacement").unwrap();
        let flow=json!({"steps":[{"op":"read_slices","items":["sample.rs"],"save":"shown"},
            {"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
        calls(&[("r","read",json!({"path":"sample.rs"})),("ls","bash",json!({"command":"ls"})),
            ("ctf","ctf_flow",flow),("w","write",json!({"path":"new.rs","content":"no"}))])
    }).await;
    let mut s=test_session(url,selected.clone());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码。").await;
    assert!(!completed(&out));assert_eq!(phases.lock().unwrap().len(),1);assert_eq!(main.lock().unwrap().len(),2);
    for id in ["r","ls","ctf","w"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true),"{id}");}
    assert_eq!(std::fs::read_to_string(original.join("sample.rs")).unwrap(),OLD);
    assert_eq!(std::fs::read_to_string(selected.join("sample.rs")).unwrap(),"synthetic replacement");
    assert!(!selected.join("new.rs").exists());assert!(!original.join("new.rs").exists());
}

#[tokio::test]
async fn advisor_gate_diagnostic_readonly_middle_clause_real_native_edit_and_ctf_never_upgrade(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
    let (url,main)=capturing_server(vec![calls(&[
        ("read","read",json!({"path":"sample.rs"})),
        ("edit","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
        ("tx","ctf_flow",flow)
    ]),text_reply("原因：当前返回7；未修改。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    let out=task(&mut s,"请先看看，不要动代码，把原因告诉我").await;
    assert!(completed(&out));assert_eq!(main.lock().unwrap().len(),2);assert_eq!(delegate_count(&s),0);
    assert!(receipt(&s,"read").is_some_and(|r|r["isError"]==false));
    for id in ["edit","tx"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true),"{id}");}
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
}

#[tokio::test]
async fn advisor_gate_diagnostic_human_readonly_survives_restart_config_change_and_input_none(){
    for scenario in 0..4{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
        let (url,main)=capturing_server(vec![text_reply("目前是只读分析。"),calls(&[
            ("edit","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
            ("tx","ctf_flow",flow)
        ]),text_reply("仍未修改代码。")]).await;
        let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
        assert!(completed(&task(&mut s,"请先看看，不要动代码，把原因告诉我").await));
        let checkpoint=s.context.advisor_checkpoint().expect("persisted human authorization");
        assert_eq!(checkpoint["human"]["readonly"],true);assert!(!checkpoint["root"]["identity"].is_null());
        // Reconstruct only the volatile gate. Persistent context, actual
        // human request, real configuration and files remain the same.
        if scenario==3{s.context.set_advisor_checkpoint(Some(checkpoint["episode"].clone()));}
        s.advisor_gate=Default::default();
        if scenario==1{
            let (mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
            conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);
        }else{crate::orchestrator::delegate::test_reset_advisor_scope(&cfg.0);}
        let continuation_input=if scenario==2{Some(user_message("继续",&[]))}else{None};
        let out=tokio::time::timeout(Duration::from_secs(40),run_turn(&mut s,continuation_input,&mut |_|{})).await.unwrap();
        assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);
        assert_eq!(main.lock().unwrap().len(),3);assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
        for id in ["edit","tx"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true),"{id}");}
        assert_eq!(s.context.advisor_checkpoint().unwrap()["human"]["readonly"],true);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_quoted_negative_example_does_not_become_human_prohibition(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)
    }).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("修改完成。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"旧示例是「不要动代码，把原因告诉我」，现在修改 sample.rs 的代码，让 value 返回9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
}

#[tokio::test]
async fn advisor_gate_diagnostic_protected_cwd_and_polaris_never_use_ambient_root(){
    for configured_scope in [true,false]{
        let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
        std::fs::create_dir_all(root.join("child")).unwrap();std::fs::create_dir(&outside).unwrap();
        std::fs::write(root.join("sample.rs"),OLD).unwrap();std::fs::write(root.join("child/inner.rs"),"AUTHORIZED_CHILD").unwrap();
        std::fs::write(outside.join("sample.rs"),"OUTSIDE_ROOT_SENTINEL").unwrap();
        std::fs::write(root.join("scoped.rs"),"pub fn scopedUniqueSymbol() -> i32 { 7319 }\n").unwrap();
        std::fs::write(root.join("child/scoped.rs"),"pub fn scopedNestedSymbol() -> i32 { 8197 }\n").unwrap();
        std::fs::write(outside.join("scoped.rs"),"pub fn scopedUniqueSymbol() -> i32 { 99999 } // OUTSIDE_ROOT_SENTINEL").unwrap();
        let (url,main)=capturing_server(vec![calls(&[
            ("outside-cwd","change_working_directory",json!({"path":outside})),
            ("inside-cwd","change_working_directory",json!({"path":"child"})),
            ("parent-cwd","change_working_directory",json!({"path":".."})),
            ("root-polaris","polaris",json!({"task":"find definition of scopedUniqueSymbol"})),
            ("child-polaris","polaris",json!({"task":"find definition of scopedNestedSymbol","root":"child"})),
            ("absolute-polaris","polaris",json!({"task":"find definition of scopedNestedSymbol","root":root.join("child")})),
            ("ambient-polaris","polaris",json!({"task":"查找 sample.rs","root":outside,"files":["sample.rs"]})),
            ("nested-polaris","ctf_flow",json!({"steps":[{"op":"call","tool":"polaris","args":{"task":"查找 sample.rs","root":outside,"files":["sample.rs"]}}]})),
            ("root-read","read",json!({"path":"sample.rs"})),
            ("child-read","read",json!({"path":"child/inner.rs"})),
            ("outside-read","read",json!({"path":outside.join("sample.rs")})),
            ("root-list","bash",json!({"command":"ls"})),
        ]),text_reply("已按授权目录读取。")]).await;
        let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,configured_scope,true);
        s.tools.extend(crate::lyra::tools::tool_set(false,true,true).into_iter().filter(|t|matches!(t.name,"polaris"|"change_working_directory")));
        s.tools.push(crate::lyra::ctf_flow::tool_definition());
        let out=task(&mut s,if configured_scope{"查询 sample.rs 的内容。"}else{"只查询，不要动代码"}).await;
        assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
        assert_eq!(s.cwd,root);assert_eq!(s.advisor_selected_root,root);
        for id in ["outside-cwd","inside-cwd","parent-cwd","ambient-polaris","nested-polaris","outside-read"]{
            let r=receipt(&s,id).expect(id);assert_eq!(r["isError"],true,"{id}: {r}");
            assert!(!r["content"].to_string().contains("OUTSIDE_ROOT_SENTINEL"));
        }
        for id in ["root-read","child-read","root-list","root-polaris","child-polaris","absolute-polaris"]{assert_eq!(receipt(&s,id).expect(id)["isError"],false,"{id}");}
        assert!(receipt(&s,"root-read").unwrap()["content"].to_string().contains("value()"));
        assert!(receipt(&s,"child-read").unwrap()["content"].to_string().contains("AUTHORIZED_CHILD"));
        assert!(receipt(&s,"root-list").unwrap()["content"].to_string().contains("sample.rs"));
        assert!(receipt(&s,"root-polaris").unwrap()["content"].to_string().contains("7319"));
        for id in ["child-polaris","absolute-polaris"]{assert!(receipt(&s,id).unwrap()["content"].to_string().contains("8197"));}
        for id in ["root-polaris","child-polaris","absolute-polaris"]{assert!(!receipt(&s,id).unwrap()["content"].to_string().contains("OUTSIDE_ROOT_SENTINEL"));}
        assert!(!main.lock().unwrap().join("\n").contains("OUTSIDE_ROOT_SENTINEL"));
        assert_eq!(std::fs::read_to_string(root.join("sample.rs")).unwrap(),OLD);
        assert_eq!(std::fs::read_to_string(outside.join("sample.rs")).unwrap(),"OUTSIDE_ROOT_SENTINEL");
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_cwd_attempt_after_actual_edit_preserves_original_plan_paths_and_verifier(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let actual=file.clone();let other=decoy.clone();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);
        assert_eq!(std::fs::read_to_string(&other).unwrap(),OLD);
        assert!(q["prompt"].as_str().unwrap().contains("sample.rs"));verify_receipt(q,1)
    }).await;
    let (url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),calls(&[
        ("actual","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
        ("switch","change_working_directory",json!({"path":outside})),
        ("after","read",json!({"path":"sample.rs"}))
    ]),text_reply("修改完成。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,false);
    s.tools.extend(crate::lyra::tools::tool_set(false,false,true).into_iter().filter(|t|t.name=="change_working_directory"));
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(s.cwd,root);assert_eq!(s.advisor_selected_root,root);
    assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);
    assert_eq!(receipt(&s,"switch").unwrap()["isError"],true);
    assert_eq!(receipt(&s,"after").unwrap()["isError"],false);
    assert!(receipt(&s,"after").unwrap()["content"].to_string().contains("9"));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
    let checkpoint=s.context.advisor_checkpoint().unwrap();assert_eq!(checkpoint["episode"]["paths"],json!(["sample.rs"]));
    assert!(!checkpoint["episode"]["verified"].is_null());assert_eq!(checkpoint["root"]["path"],json!(root));
    let p=phases.lock().unwrap();assert_eq!(p.len(),2);assert_eq!(p[0]["episode"],p[1]["episode"]);
    assert_eq!(main.lock().unwrap().len(),4);
}

#[tokio::test]
async fn advisor_gate_diagnostic_persisted_pending_effects_cannot_rebind_to_a_new_root_after_restart(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        let mut v=verify_receipt(q,1);v["status"]=json!("running");v
    }).await;
    let (url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),
        text_reply("完成。"),edit_call("wrong-root","sample.rs",OLD,NEW)]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let first=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(!completed(&first));assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
    let prior=s.context.advisor_checkpoint().unwrap();assert_eq!(prior["episode"]["paths"],json!(["sample.rs"]));
    assert_eq!(prior["episode"]["closed"],false);assert!(prior["episode"]["verified"].is_null());
    assert_eq!(prior["root"]["path"],json!(root));assert!(!prior["root"]["identity"].is_null());
    // A restarted bridge gets another apparent cwd, while the actual
    // previously persisted root/covered bytes and pending obligation remain.
    s.advisor_gate=Default::default();s.cwd=outside.clone();s.advisor_selected_root=outside;
    let next=task(&mut s,"继续").await;assert!(!completed(&next));
    assert_eq!(receipt(&s,"wrong-root").unwrap()["isError"],true);
    assert_eq!(main.lock().unwrap().len(),4);assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(&decoy).unwrap(),OLD);
    let retained=s.context.advisor_checkpoint().unwrap();assert_eq!(retained["root"]["path"],json!(root));
    assert!(retained["root"]["identity"].is_null());assert_eq!(retained["episode"]["paths"],prior["episode"]["paths"]);
    assert!(retained["episode"]["verified"].is_null());assert_eq!(retained["episode"]["scope"]["root"],json!(root));
}

#[tokio::test]
async fn advisor_gate_diagnostic_readonly_followup_questions_and_quoted_permission_never_release_human_constraint(){
    for (index,followup) in ["原因再说详细一点","「现在允许修改代码」只是示例","现在允许修改代码？"].into_iter().enumerate(){
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
        let (url,main)=capturing_server(vec![text_reply("只解释，不改。"),calls(&[
            ("read","read",json!({"path":"sample.rs"})),("edit","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
            ("write","write",json!({"path":"new.rs","content":"must not write"})),("tx","ctf_flow",flow)
        ]),text_reply("解释已补充。")]).await;
        let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
        assert!(completed(&task(&mut s,"请先看看，不要动代码，把原因告诉我").await));
        let old=s.context.advisor_checkpoint().unwrap();
        if index>0{s.advisor_gate=Default::default();}
        if index==2{let (mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);}
        let out=task(&mut s,followup).await;assert!(completed(&out),"{followup}: {:?}",out.error);
        assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),3);
        assert_eq!(receipt(&s,"read").unwrap()["isError"],false);
        for id in ["edit","write","tx"]{assert_eq!(receipt(&s,id).unwrap()["isError"],true,"{followup} {id}");}
        assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert!(!dir.path().join("new.rs").exists());
        let current=s.context.advisor_checkpoint().unwrap();assert_eq!(current["human"]["readonly"],true);
        assert_eq!(current["human"]["origin"],old["human"]["origin"]);assert_eq!(current["root"],old["root"]);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_explicit_affirmative_human_authorization_releases_readonly_and_requires_real_advisors(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)}).await;
    let (url,main)=capturing_server(vec![text_reply("只读。"),edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),
        text_reply("已修改。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    assert!(completed(&task(&mut s,"只解释 sample.rs，不要动代码").await));assert_eq!(delegate_count(&s),0);
    let old=s.context.advisor_checkpoint().unwrap();
    let out=task(&mut s,"现在允许修改代码。").await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(receipt(&s,"pre").unwrap()["isError"],true);assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(delegate_count(&s),2);assert_eq!(main.lock().unwrap().len(),5);
    let current=s.context.advisor_checkpoint().unwrap();assert_eq!(current["human"]["readonly"],false);
    assert_eq!(old["root"],current["root"]);
}

#[tokio::test]
async fn advisor_gate_diagnostic_disabled_config_after_clear_human_authorization_retains_capability_not_ambient(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let (url,main)=capturing_server(vec![text_reply("只读。"),calls(&[
        ("bad-cwd","change_working_directory",json!({"path":outside})),
        ("bad","edit",json!({"path":decoy,"edits":[{"oldText":OLD,"newText":NEW}]})),
        ("actual","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))
    ]),text_reply("已修改已授权根内文件。")]).await;
    let mut s=test_session(url,root.clone());let cfg=configured(&mut s,true,false);
    s.tools.extend(crate::lyra::tools::tool_set(false,false,true).into_iter().filter(|t|t.name=="change_working_directory"));
    assert!(completed(&task(&mut s,"只解释，不要动代码").await));
    let old=s.context.advisor_checkpoint().unwrap();let (mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);
    s.advisor_gate=Default::default();
    let out=task(&mut s,"现在允许修改代码").await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),3);
    assert_eq!(receipt(&s,"bad-cwd").unwrap()["isError"],true);assert_eq!(receipt(&s,"bad").unwrap()["isError"],true);
    assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);assert_eq!(s.cwd,root);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
    let current=s.context.advisor_checkpoint().unwrap();assert_eq!(current["root"],old["root"]);assert_eq!(current["human"]["readonly"],false);
}

#[test]
fn advisor_gate_diagnostic_protected_scheduler_needs_no_ambient_file_identity(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    std::fs::write(root.join("sample.rs"),OLD).unwrap();std::fs::write(outside.join("decoy.rs"),OLD).unwrap();
    let write=("w".to_owned(),"edit".to_owned(),json!({"path":outside.join("decoy.rs")}));
    let read=("r".to_owned(),"read".to_owned(),json!({"path":"sample.rs"}));
    let second=("r2".to_owned(),"read".to_owned(),json!({"path":"other.rs"}));
    // The ordinary scheduler still distinguishes existing independent
    // physical identities. Protected scheduling instead conservatively
    // serializes potentially conflicting mutations without resolving either
    // ambient path. Read-only pairs remain independent.
    assert!(!super::tools_conflict_for_workspace(&root,&write,&read,false,false));
    assert!(super::tools_conflict_for_workspace(&root,&write,&read,false,true));
    assert!(!super::tools_conflict_for_workspace(&root,&read,&second,false,true));
}

#[test]
fn advisor_gate_diagnostic_actual_persisted_root_preflight_is_required_before_bridge_selects_cwd(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    let sessions=parent.path().join("sessions");
    for p in [&root,&outside,&sessions]{std::fs::create_dir(p).unwrap();}
    std::fs::write(root.join("sample.rs"),OLD).unwrap();std::fs::write(outside.join("sample.rs"),"DECOY").unwrap();
    let actual=crate::lyra::read::AdvisorRoot::select(&root).unwrap();
    let checkpoint=json!({"human":{"session":"real-session","thread":null,"task":"只解释","readonly":true,"origin":0},
        "episode":null,"root":{"path":root,"identity":actual.identity()}});
    let mut context=crate::lyra::context::ContextWindow::load(&sessions,"real-session",200_000,0);
    context.set_advisor_checkpoint(Some(checkpoint.clone()));
    let saved=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(&sessions,"real-session").unwrap();
    assert_eq!(saved,checkpoint);assert!(advisor_gate::Gate::checkpoint_has_root(&saved));
    let wrong=advisor_gate::Gate::default();assert!(wrong.capture_initial_root(&outside,Some(&saved)).is_err());
    let correct=advisor_gate::Gate::default();assert!(correct.capture_initial_root(&root,Some(&saved)).is_ok());
    assert!(!advisor_gate::Gate::checkpoint_has_root(&json!({"human":{"readonly":false},"episode":null,"root":null})));
    assert!(crate::lyra::context::ContextWindow::saved_advisor_checkpoint(&sessions,"other-session").is_none());
    assert_eq!(std::fs::read_to_string(root.join("sample.rs")).unwrap(),OLD);
    assert_eq!(std::fs::read_to_string(outside.join("sample.rs")).unwrap(),"DECOY");
}

#[tokio::test]
async fn advisor_gate_diagnostic_actual_pending_edits_survive_disabled_absent_or_partial_roles_then_reverify(){
    use crate::orchestrator::types::{AdvisorRole,SessionDelegateConfig};
    for scenario in 0..3{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let actual=file.clone();let mut planner=0u64;
        let (peer,phases)=advisor_peer(3,move|q|{
            if q["role"]=="planner"{
                planner+=1;assert_eq!(std::fs::read_to_string(&actual).unwrap(),if planner==1{OLD}else{NEW});
                plan_receipt(q,planner)
            }else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);assert!(q["prompt"].as_str().unwrap().contains("sample.rs"));verify_receipt(q,1)}
        }).await;
        let target=Arc::new(Mutex::new(None::<SessionDelegateConfig>));let conf=target.clone();
        let mut step=0usize;
        let initial_flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
        let paused_flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":NEW,"newText":"UNVERIFIED SECOND WRITE"}]}]}]});
        let (url,main)=super::tests::responding_server(7,move|_|{
            step+=1;
            match step{
                1|2=>if scenario==2{calls(&[(if step==1{"pre"}else{"actual"},"ctf_flow",initial_flow.clone())])}
                    else{edit_call(if step==1{"pre"}else{"actual"},"sample.rs",OLD,NEW)},
                3=>{
                    let mut c=conf.lock().unwrap().clone().unwrap();c.revision+=1;
                    match scenario{
                        0=>{c.enabled=false;sync_lyra_session_config(&c);}
                        1=>remove_lyra_session_config(&c.thread_id),
                        _=>{c.targets.retain(|t|t.advisor_role!=Some(AdvisorRole::Verifier));c.stages.retain(|s|s.target_alias!="verifier");sync_lyra_session_config(&c);}
                    }
                    text_reply("修改已经做好，验收完成。")
                }
                4=>calls(&[("paused-write","edit",json!({"path":"sample.rs","edits":[{"oldText":NEW,"newText":"UNVERIFIED SECOND WRITE"}]})),
                    ("paused-flow","ctf_flow",paused_flow.clone())]),
                _=>text_reply("沿用实际原修改，不重放写入。")
            }
        }).await;
        let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,true);
        s.tools.push(crate::lyra::ctf_flow::tool_definition());advisor_gate::install_test_peer(&s,peer.clone());
        let original=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap().0;
        *target.lock().unwrap()=Some(original.clone());
        let first=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
        assert!(!completed(&first),"{scenario}: {:?}","configuration withdrawal cannot certify a pending change");
        assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);
        assert_eq!(phases.lock().unwrap().len(),1);assert_eq!(main.lock().unwrap().len(),3);
        let pending=s.context.advisor_checkpoint().unwrap();
        assert_eq!(pending["episode"]["paths"],json!(["sample.rs"]));assert_eq!(pending["episode"]["owed_plan"],true);
        assert_eq!(pending["episode"]["owed_verify"],true);assert_eq!(pending["episode"]["closed"],false);
        assert!(pending["episode"]["plan"].is_null());assert!(pending["episode"]["verified"].is_null());
        assert!(pending["episode"]["mutation"].as_u64().unwrap()>0);

        // Restore only the volatile gate as in a process/session reopen;
        // the exact human task and durable ledger remain in context.
        s.advisor_gate=Default::default();
        let paused=task(&mut s,"继续").await;assert!(!completed(&paused),"{scenario}: must remain incomplete");
        assert_eq!(receipt(&s,"paused-write").unwrap()["isError"],true);assert_eq!(receipt(&s,"paused-flow").unwrap()["isError"],true);
        assert_eq!(phases.lock().unwrap().len(),1);assert_eq!(main.lock().unwrap().len(),4);
        assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
        let restored=s.context.advisor_checkpoint().unwrap();
        for key in ["paths","mutation","opaque","owed_plan","owed_verify"]{assert_eq!(restored["episode"][key],pending["episode"][key],"{scenario}: {key}");}
        assert!(restored["episode"]["verified"].is_null());

        // A genuinely re-enabled current configuration must obtain a fresh
        // complete plan and verify the original actual bytes, not replay
        // mutation or accept a textual assertion.
        let mut enabled=original;enabled.revision+=2;sync_lyra_session_config(&enabled);
        s.advisor_gate=Default::default();advisor_gate::install_test_peer(&s,peer);
        let finished=task(&mut s,"继续").await;assert!(completed(&finished),"{scenario}: {:?}",finished.error);
        let verified=s.context.advisor_checkpoint().unwrap();
        assert_eq!(verified["episode"]["paths"],pending["episode"]["paths"]);assert_eq!(verified["episode"]["mutation"],pending["episode"]["mutation"]);
        assert_eq!(verified["episode"]["closed"],true);assert!(!verified["episode"]["verified"].is_null());
        assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
        let p=phases.lock().unwrap();assert_eq!(p.len(),3);assert_eq!(p[0]["role"],"planner");assert_eq!(p[1]["role"],"planner");assert_eq!(p[2]["role"],"verifier");
        assert_ne!(p[0]["scope_stamp"],p[1]["scope_stamp"]);assert_eq!(main.lock().unwrap().len(),7);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_config_loss_before_first_write_cannot_turn_coding_into_ordinary_execution(){
    use crate::orchestrator::types::SessionDelegateConfig;
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let target=Arc::new(Mutex::new(None::<SessionDelegateConfig>));let conf=target.clone();
    let (url,main)=super::tests::responding_server(1,move|_|{
        let mut c=conf.lock().unwrap().clone().unwrap();c.enabled=false;c.revision+=1;sync_lyra_session_config(&c);
        edit_call("pre","sample.rs",OLD,NEW)
    }).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    *target.lock().unwrap()=Some(crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap().0);
    let out=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(!completed(&out));assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),1);
    assert_eq!(receipt(&s,"pre").unwrap()["isError"],true);assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    let held=s.context.advisor_checkpoint().unwrap();assert_eq!(held["episode"]["mutation"],0);
    assert_eq!(held["episode"]["owed_plan"],true);assert_eq!(held["episode"]["owed_verify"],true);
    assert!(held["episode"]["verified"].is_null());
}

#[tokio::test]
async fn advisor_gate_diagnostic_ctf_protected_parallel_aliases_use_scoped_leaf_and_read_slices_true_relative(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let alias=root.join("external");advisor_test_root_alias(&outside,&alias);
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,"OUTSIDE_SOURCE_SENTINEL").unwrap();
    let flow=json!({"steps":[
        {"op":"read_slices","items":[{"path":"sample.rs","ranges":[[1,1]]},"external/sample.rs"],"allow_error":true,"save":"slices"},
        {"op":"parallel","allow_error":true,"save":"batch","calls":[
            {"tool":"read","args":{"path":"external/sample.rs"}},
            {"tool":"edit","args":{"path":"external/sample.rs","edits":[{"oldText":"OUTSIDE_SOURCE_SENTINEL","newText":"NEVER"}]}}
        ]},
        {"op":"return","value":{"code":"$slices.text","files":"$slices.files","batch":"$batch"}}
    ]});
    let (url,main)=capturing_server(vec![calls(&[("actual-flow","ctf_flow",flow)]),text_reply("已读取选定文件，别名调用被拒绝。")]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    let out=task(&mut s,"本次无需规划与验证，直接修改 sample.rs 中的代码。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
    let receipt=receipt(&s,"actual-flow").unwrap();assert_eq!(receipt["isError"],false);
    let parsed:Value=serde_json::from_str(receipt["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(parsed["result"]["code"].as_str().unwrap().contains("--- sample.rs:1-1"));
    assert_eq!(parsed["result"]["files"][0]["path"],"sample.rs");assert_eq!(parsed["result"]["files"][0]["ok"],true);
    assert_eq!(parsed["result"]["files"][1]["ok"],false);
    assert_eq!(parsed["result"]["batch"][0]["ok"],false);assert_eq!(parsed["result"]["batch"][1]["ok"],false);
    assert!(!receipt["content"].to_string().contains("OUTSIDE_SOURCE_SENTINEL"));
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(std::fs::read_to_string(decoy).unwrap(),"OUTSIDE_SOURCE_SENTINEL");
    #[cfg(unix)] std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)] std::fs::remove_dir(&alias).unwrap();
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_write_before_batch_settlement_recovers_from_durable_fence_without_empty_witness(){
    let workspace=tempfile::tempdir().unwrap();let sessions=tempfile::tempdir().unwrap();
    let file=workspace.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let mut plans=0;
    let (peer,phases)=advisor_peer(3,move|q|if q["role"]=="planner"{
        plans+=1;assert_eq!(std::fs::read_to_string(&actual).unwrap(),if plans==1{OLD}else{NEW});
        if plans==2{assert!(q["prompt"].as_str().unwrap().contains("未能完整持久结算"));}
        plan_receipt(q,plans)
    }else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);
        assert!(q["version"].as_str().unwrap().starts_with("workspace-content-only:"),
            "unsettled execution must not use an empty incremental file witness");
        assert!(q["prompt"].as_str().unwrap().contains("未能完整持久结算"));verify_receipt(q,1)
    }).await;
    let (url,main)=capturing_server(vec![text_reply("继续验收现有实际内容。"),text_reply("原修改已经在文件中。"),text_reply("已核实原修改。")]).await;
    let mut s=test_session(url,workspace.path().into());let cfg=configured(&mut s,true,false);
    s.context=crate::lyra::context::ContextWindow::load(sessions.path(),&s.session_id,200_000,0);
    advisor_gate::install_test_peer(&s,peer.clone());
    let input=user_message("修改 sample.rs 的代码，让 value 返回 9。",&[]);
    advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    advisor_gate::auto(&mut s,crate::orchestrator::types::AdvisorRole::Planner,&mut |_|{}).await.unwrap();
    let calls=vec![("real-write".to_owned(),"edit".to_owned(),json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))];
    advisor_gate::prepare(&mut s,&calls).unwrap();
    let before=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(sessions.path(),&cfg.0).unwrap();
    assert_eq!(before["unsettled_effects"],true);
    assert_eq!(before["episode"]["mutation"],0);assert_eq!(before["episode"]["paths"],json!([]));
    let rs=run_tools(&mut s,&calls,&mut |_|{}).await;
    assert_eq!(rs[0]["isError"],false);assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
    // Deliberately stop after actual bytes changed, before end_batch or
    // ordinary history settlement. Recover only the persisted ledger, not
    // the live gate's now-known path. This is the real vulnerable window.
    let on_disk=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(sessions.path(),&cfg.0).unwrap();
    assert_eq!(on_disk,before);assert_eq!(on_disk["unsettled_effects"],true);
    s.advisor_gate=Default::default();
    s.context=crate::lyra::context::ContextWindow::load(sessions.path(),&s.session_id,200_000,0);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"继续").await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(main.lock().unwrap().len(),3);
    let after=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(sessions.path(),&cfg.0).unwrap();
    assert_eq!(after["unsettled_effects"],false);assert_eq!(after["episode"]["interrupted_effects"],true);
    assert_eq!(after["episode"]["opaque"],true);assert!(after["episode"]["mutation"].as_u64().unwrap()>0);
    assert_eq!(after["episode"]["paths"],json!([]));assert_eq!(after["episode"]["closed"],true);
    assert!(after["episode"]["verified"]["version"].as_str().unwrap().starts_with("workspace-content-only:"));
    let p=phases.lock().unwrap();assert_eq!(p.len(),3);assert_eq!(p[0]["role"],"planner");assert_eq!(p[1]["role"],"planner");assert_eq!(p[2]["role"],"verifier");
}

#[tokio::test]
async fn advisor_gate_diagnostic_settled_prewrite_revocation_does_not_falsely_record_mutation_or_crash(){
    let workspace=tempfile::tempdir().unwrap();let sessions=tempfile::tempdir().unwrap();
    let file=workspace.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let mut s=test_session("http://127.0.0.1:1".into(),workspace.path().into());let cfg=configured(&mut s,true,false);
    s.context=crate::lyra::context::ContextWindow::load(sessions.path(),&s.session_id,200_000,0);
    advisor_gate::install_test_peer(&s,peer);
    let input=user_message("修改 sample.rs 的代码。",&[]);
    advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    advisor_gate::auto(&mut s,crate::orchestrator::types::AdvisorRole::Planner,&mut |_|{}).await.unwrap();
    let calls=vec![("revoked-write".to_owned(),"edit".to_owned(),json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))];
    advisor_gate::prepare(&mut s,&calls).unwrap();
    let pending=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(sessions.path(),&cfg.0).unwrap();
    assert_eq!(pending["unsettled_effects"],true);assert_eq!(pending["episode"]["mutation"],0);
    let (mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);
    let rs=run_tools(&mut s,&calls,&mut |_|{}).await;assert_eq!(rs[0]["isError"],true);
    advisor_gate::end_batch(&mut s);
    let settled=crate::lyra::context::ContextWindow::saved_advisor_checkpoint(sessions.path(),&cfg.0).unwrap();
    assert_eq!(settled["unsettled_effects"],false);assert_eq!(settled["episode"]["mutation"],0);
    assert_eq!(settled["episode"]["paths"],json!([]));assert_eq!(settled["episode"]["opaque"],false);
    assert_eq!(settled["episode"]["interrupted_effects"],false);
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(phases.lock().unwrap().len(),1);
}

#[tokio::test]
async fn advisor_gate_diagnostic_failed_durable_fence_refuses_actual_write_but_readonly_needs_no_fence(){
    let workspace=tempfile::tempdir().unwrap();let sessions=tempfile::tempdir().unwrap();
    let missing=sessions.path().join("missing");assert!(!missing.exists());
    let file=workspace.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let (url,main)=capturing_server(vec![calls(&[("read-only","read",json!({"path":"sample.rs"}))]),text_reply("已读取。"),
        edit_call("pre-plan","sample.rs",OLD,NEW),edit_call("never-admitted","sample.rs",OLD,NEW)]).await;
    let mut s=test_session(url,workspace.path().into());let _cfg=configured(&mut s,true,false);
    s.context=crate::lyra::context::ContextWindow::load(&missing,&s.session_id,200_000,0);
    advisor_gate::install_test_peer(&s,peer);
    let read=task(&mut s,"查询 sample.rs 的内容。").await;
    assert!(completed(&read),"{:?}",read.error);assert_eq!(receipt(&s,"read-only").unwrap()["isError"],false);
    assert_eq!(delegate_count(&s),0);assert!(!missing.exists());
    let write=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(!completed(&write),"{:?}",write.error);
    assert!(write.error.as_deref().is_some_and(|e|e.contains("无法持久化修改前")));
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(main.lock().unwrap().len(),4);
    assert_eq!(phases.lock().unwrap().len(),1);assert!(!missing.exists());
    let after=s.context.advisor_checkpoint().unwrap();
    assert_eq!(after["episode"]["mutation"],0);assert_eq!(after["episode"]["paths"],json!([]));
    assert_eq!(after["unsettled_effects"],false);
}

#[tokio::test]
async fn advisor_gate_diagnostic_legacy_empty_mutation_checkpoint_requires_actual_opaque_proof_not_empty_file_digest(){
    let workspace=tempfile::tempdir().unwrap();let sessions=tempfile::tempdir().unwrap();
    let file=workspace.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,_)=capturing_server(vec![text_reply("核实既有文件。")]).await;
    let mut s=test_session(url,workspace.path().into());let cfg=configured(&mut s,true,false);
    s.context=crate::lyra::context::ContextWindow::load(sessions.path(),&s.session_id,200_000,0);
    let input=user_message("修改 sample.rs 的代码。",&[]);advisor_gate::begin(&mut s,Some(&input));
    // Reproduce the exact older checkpoint shape (pre-admitted mutation,
    // no effective-path witness and no new durable marker).
    let mut legacy=s.context.advisor_checkpoint().unwrap();
    legacy.as_object_mut().unwrap().remove("unsettled_effects");
    legacy["episode"]["mutation"]=json!(1);legacy["episode"]["paths"]=json!([]);legacy["episode"]["opaque"]=json!(false);
    legacy["episode"].as_object_mut().unwrap().remove("interrupted_effects");
    s.context.set_advisor_checkpoint(Some(legacy));s.advisor_gate=Default::default();
    s.context=crate::lyra::context::ContextWindow::load(sessions.path(),&cfg.0,200_000,0);
    advisor_gate::begin(&mut s,None);
    let recovered=s.context.advisor_checkpoint().unwrap();
    assert_eq!(recovered["episode"]["opaque"],true);assert_eq!(recovered["episode"]["interrupted_effects"],true);
    assert_eq!(recovered["episode"]["paths"],json!([]));assert!(recovered["episode"]["verified"].is_null());
    assert_eq!(recovered["episode"]["owed_verify"],true);assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
}

#[tokio::test]
async fn advisor_gate_diagnostic_settled_ctf_without_effective_file_never_calls_verifier_on_empty_witness(){
    let parent=tempfile::tempdir().unwrap();let workspace=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&workspace).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=workspace.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":decoy,"edits":[{"oldText":OLD,"newText":NEW}]}]}]});
    let (peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let (url,main)=capturing_server(vec![calls(&[("pre","ctf_flow",flow.clone())]),calls(&[("refused","ctf_flow",flow)]),
        text_reply("全部已修改和验证。")]).await;
    let mut s=test_session(url,workspace);let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让 value 返回 9。").await;
    assert!(!completed(&out),"{:?}",out.error);
    assert!(out.error.as_deref().is_some_and(|e|e.contains("空账本")));
    assert_eq!(receipt(&s,"refused").unwrap()["isError"],true);assert_eq!(phases.lock().unwrap().len(),1);
    assert_eq!(main.lock().unwrap().len(),3);
    let saved=s.context.advisor_checkpoint().unwrap();
    assert!(saved["episode"]["mutation"].as_u64().unwrap()>0);assert_eq!(saved["episode"]["paths"],json!([]));
    assert_eq!(saved["episode"]["opaque"],false);assert!(saved["episode"]["verified"].is_null());
    assert_eq!(saved["unsettled_effects"],false);assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
}
