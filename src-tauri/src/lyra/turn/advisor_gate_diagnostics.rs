//! Reproduce the advisor omission with the real Lyra loop, real configured tools,
//! local SSE and actual temporary source. No application account or paid model.
//! Tests cover lightweight actual consultations, ordinary native tool authority,
//! and the separately trusted, explicitly restricted advisor capability.
//! The former mandatory whole-workspace version witnesses, prewrite durable fences,
//! forced-role retention after explicit disabling and opaque shell prohibitions are
//! intentionally retired behavior, not weakened versions of the new assertions.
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
fn restricted(s:&mut Session){
    s.advisor_guarded_child=true;
    s.read_only=true;
    s.shell=None;
    s.advisor_gate.capture_initial_root(&s.advisor_selected_root,None).unwrap();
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
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(2,|q|phase_receipt(q,1,"completed",r#"{"status":"failed","error":"fixture role unavailable"}"#.into())).await;
    let (url,bodies)=capturing_server(vec![
        calls(&[("r","read",json!({"path":"sample.rs"}))]),edit_call("pre","sample.rs",OLD,NEW),
        edit_call("w","sample.rs",OLD,NEW),text_reply("实际修改已完成。"),text_reply("两项顾问均未取得有效意见；仅报告实际修改。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _scope=configured(&mut s,true,ctf);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 中的 value 函数，让它返回 9，并完成验证。").await;
    assert_declared(&bodies,true);
    assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&s,"r").is_some_and(|r|r["isError"]==false&&crate::lyra::history::text_content(&r["content"]).contains("value()")));
    assert!(receipt(&s,"pre").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"w").is_some_and(|r|r["isError"]==false));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(stage_calls(&s).len(),2);assert!(stage_calls(&s).iter().all(|r|r["isError"]==true));
    let saved=s.context.advisor_checkpoint().unwrap();
    assert!(saved["episode"]["plan"].is_null());assert!(saved["episode"]["verified"].is_null());
    assert_eq!(bodies.lock().unwrap().len(),5);
}
#[tokio::test]
async fn advisor_gate_diagnostic_native_edit_after_missing_advisors_remains_authorized() {
    direct_mutation(false).await;
}
#[tokio::test]
async fn advisor_gate_diagnostic_ctf_edit_after_missing_advisors_remains_authorized() {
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
async fn advisor_gate_diagnostic_typed_ctf_read_preserves_native_and_restricted_boundaries() {
    for is_restricted in [false,true]{
        let dir=tempfile::tempdir().unwrap();let marker="scoped-target-actual-content";
        std::fs::write(dir.path().join("pointer.json"),r#"{"path":"target.txt"}"#).unwrap();
        std::fs::write(dir.path().join("target.txt"),marker).unwrap();
        let (url,bodies)=capturing_server(vec![
            calls(&[("source","read",json!({"path":"pointer.json"})),("bound","read",json!({"path":"$1.readJson.path","_after":[1]}))]),
            calls(&[("literal","read",json!({"path":"target.txt"}))]),text_reply("Read the named file.")
        ]).await;
        let mut s=test_session(url,dir.path().into());let _scope=configured(&mut s,true,true);
        if is_restricted{restricted(&mut s);}
        let out=task(&mut s,"Only read the two named files. Do not change any files.").await;
        assert!(completed(&out),"{:?}",out.error);assert!(receipt(&s,"source").is_some_and(|r|r["isError"]==false));
        let bound=receipt(&s,"bound").unwrap();
        assert_eq!(bound["isError"],is_restricted,"{bound}");
        assert_eq!(bound["content"].to_string().contains(marker),!is_restricted);
        assert!(receipt(&s,"literal").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains(marker)));
        assert_eq!(delegate_count(&s),0);assert_eq!(bodies.lock().unwrap().len(),3);
    }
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
    restricted(&mut s);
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
async fn advisor_gate_diagnostic_no_actual_write_does_not_force_consultation() {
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
    assert!(completed(&out),"no actual changes must not force consultation");
    assert_eq!(delegate_count(&s),0);assert_eq!(std::fs::read_to_string(&file).unwrap(),OLD);
}



use tokio::io::{AsyncReadExt,AsyncWriteExt};

// Real local JSON HTTP transport for the host lifecycle. This exercises the
// same exact phase gate as production, but does not claim a Tauri advisor
// worker/provider/account was launched. Adapter tests separately exercise
// typed real-worker binding and terminal event predicates.
async fn advisor_peer(max:usize,reply:impl FnMut(&Value)->Value+Send+'static)->(String,Arc<Mutex<Vec<Value>>>){
    delayed_peer(max,Duration::ZERO,reply).await
}
async fn delayed_peer(max:usize,delay:Duration,mut reply:impl FnMut(&Value)->Value+Send+'static)->(String,Arc<Mutex<Vec<Value>>>){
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
            if request["role"]=="planner" && !delay.is_zero(){tokio::time::sleep(delay).await;}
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
    phase_receipt(request,generation,"completed","只修改目标函数，不改变签名。验收：返回值实际等于9，保留原签名。".to_owned())
}
fn verify_receipt(request:&Value,generation:u64)->Value{
    assert_eq!(request["role"],"verifier");assert_eq!(request["version"],"participation");
    phase_receipt(request,generation,"completed","实际目标源码已读回且值为9。".to_owned())
}
fn edit_call(id:&str,path:&str,old:&str,new:&str)->Option<Vec<Value>>{
    calls(&[(id,"edit",json!({"path":path,"edits":[{"oldText":old,"newText":new}]}))])
}
fn stage_calls(s:&Session)->Vec<&Value>{s.history.items().iter().filter(|r|r["role"]=="toolResult"&&r["toolName"]=="nova_delegate"&&r["hostAdvisorStage"]==true).collect()}
async fn task(s:&mut Session,message:&str)->TurnOutcome{
    tokio::time::timeout(Duration::from_secs(40),run_turn(s,Some(user_message(message,&[])),&mut |_|{})).await.unwrap()
}

fn unsafe_shell(path:&str)->String{
    match crate::lyra::prompt::detect_shell().kind{
        crate::lyra::prompt::ShellKind::Bash=>format!("printf 'UNAPPROVED' > {path}"),
        crate::lyra::prompt::ShellKind::PowerShell=>format!("Set-Content -LiteralPath '{path}' -Value 'UNAPPROVED'")
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_native_plan_before_edit_and_plain_verify_after(){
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
    assert!(handoff.contains("edit：先补一次规划咨询；此操作未执行"));
    assert!(handoff.contains("无额外补充") && !handoff.contains("exitCode=null"));
    assert_eq!(main.lock().unwrap().len(),5);
    assert!(main.lock().unwrap()[2].contains("只修改目标函数"));
    assert!(!main.lock().unwrap()[2].contains("host-advisor-"),"host receipts are not fake provider function calls");
}

#[tokio::test]
async fn advisor_gate_diagnostic_running_empty_and_wrong_role_are_not_valid_plan_receipts(){
    for variant in 0..3{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let (peer,phases)=advisor_peer(2,move|q|{
            if q["role"]=="verifier"{return verify_receipt(q,1);}
            let mut v=plan_receipt(q,1);match variant{0=>v["status"]=json!("running"),1=>v["output"]=json!(""),_=>v["role"]=json!("verifier")};v
        }).await;
        let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("实际修改已完成。"),text_reply("规划没有有效回执，已另取得核查意见。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 中的代码。").await;assert!(completed(&out),"{:?}",out.error);
        assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(phases.lock().unwrap().len(),2);
        assert_eq!(receipt(&s,"pre").unwrap()["isError"],true);assert_eq!(receipt(&s,"w").unwrap()["isError"],false);
        assert_eq!(stage_calls(&s)[0]["isError"],true);assert_eq!(stage_calls(&s)[1]["isError"],false);
        let saved=s.context.advisor_checkpoint().unwrap();assert!(saved["episode"]["plan"].is_null());assert!(!saved["episode"]["verified"].is_null());
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_verifier_running_and_empty_completed_do_not_fabricate_verification(){
    for variant in 0..2{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let (peer,phases)=advisor_peer(2,move|q|{
            if q["role"]=="planner"{return plan_receipt(q,1);}
            let mut v=verify_receipt(q,1);if variant==0{v["status"]=json!("running")}else{v["output"]=json!("")};v
        }).await;
        let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("已经修改。"),text_reply("未取得有效验证意见。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 中的代码，让其返回 9。").await;
        assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
        assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
        assert!(s.context.advisor_checkpoint().unwrap()["episode"]["verified"].is_null());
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
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("w","sample.rs",OLD,NEW),text_reply("已经修改。"),text_reply("核查意见来自已失效配置，不能算当前验证。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);*thread.lock().unwrap()=cfg.0.clone();
    advisor_gate::install_test_peer(&s,peer);let out=task(&mut s,"修改 sample.rs 中的代码，让其返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),2);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
    assert!(s.context.advisor_checkpoint().unwrap()["episode"]["verified"].is_null());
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
    restricted(&mut s);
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
    assert!(receipt(&s,"w").is_some_and(|r|r["isError"]==false&&r["details"]["hostNoncodingArtifact"]!=true));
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
    // The binding transfers stdout verbatim. PowerShell's cat alias formats
    // a line and appends CRLF even if the pointer file has no newline. Ask
    // the actual native shell to emit the exact fixture bytes on both OSes.
    let shell=crate::lyra::prompt::detect_shell();
    let read_pointer=match &shell.kind {
        crate::lyra::prompt::ShellKind::Bash=>"cat pointer.txt",
        crate::lyra::prompt::ShellKind::PowerShell=>"[Console]::Out.Write([IO.File]::ReadAllText((Join-Path (Get-Location) 'pointer.txt')))",
    };
    let batch=|prefix:&str|{
        let cid=format!("{prefix}-cat");let eid=format!("{prefix}-edit");
        calls(&[(&cid,"bash",json!({"command":read_pointer})),
            (&eid,"edit",json!({"path":"decoy.rs","edits":[{"oldText":OLD,"newText":NEW}],"_after":[1],"_bind":{"path":"$1.text"}}))])
    };
    let (url,_)=capturing_server(vec![batch("pre"),batch("actual"),text_reply("修改完成。"),text_reply("验证完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);s.shell=Some(shell);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改实际指针指向的代码，value 返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);
    for id in ["pre-cat","actual-cat"]{
        let r=receipt(&s,id).expect("actual native pointer stdout receipt");
        assert_eq!(r["isError"],false,"{id}: {r}");
        assert_eq!(r["details"]["exitCode"],0,"{id}: {r}");
        assert_eq!(r["content"][0]["text"].as_str(),Some("sample.rs"),"{id}: {r}");
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
    assert!(receipt(&s,"pre-edit").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"actual-edit").is_some_and(|r|r["isError"]==false));
    assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_scope_reset_before_mutation_preserves_native_authority(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)}).await;
    let thread=Arc::new(Mutex::new(String::new()));let t=thread.clone();let mut step=0u8;
    let (url,main)=super::tests::responding_server(4,move|_|{
        step+=1;match step{
            1=>edit_call("first","sample.rs",OLD,NEW),
            2=>{crate::orchestrator::delegate::test_reset_advisor_scope(&t.lock().unwrap());edit_call("actual","sample.rs",OLD,NEW)}
            3=>text_reply("实际修改完成。"),_=>text_reply("已取得当前验证意见，旧配置规划不算当前有效。")
        }
    }).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);*thread.lock().unwrap()=cfg.0.clone();advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 中的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(receipt(&s,"first").unwrap()["isError"],true);assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);
    let p=phases.lock().unwrap();assert_eq!(p.len(),2);assert_ne!(p[0]["scope_stamp"],p[1]["scope_stamp"]);
    let saved=s.context.advisor_checkpoint().unwrap();assert!(saved["episode"]["plan"].is_null());assert!(!saved["episode"]["verified"].is_null());
    assert_eq!(main.lock().unwrap().len(),4);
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
async fn advisor_gate_diagnostic_preexisting_real_detached_process_blocks_verification(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (peer,phases)=advisor_peer(1,move|q|plan_receipt(q,1)).await;
    let (url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("修改完成。"),text_reply("仍有原后台命令运行，本轮没有最终核查意见。")]).await;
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
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),1);
    assert_eq!(stage_calls(&s).len(),2,"failed verifier stage is explicitly recorded");
    assert!(s.context.advisor_checkpoint().unwrap()["episode"]["verified"].is_null());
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
        let a=if flow{json!({"steps":[{"op":"set","save":"path","value":"external/actual.rs"},
            {"op":"transact_edit","files":[{"path":"$path","edits":[{"oldText":OLD,"newText":NEW}]}]}]})}
            else{json!({"path":"external/new.rs","content":"do not create"})};
        let name=if flow{"ctf_flow"}else{"write"};
        let (url,_)=capturing_server(vec![calls(&[("pre",name,a.clone())]),calls(&[("try",name,a)]),text_reply("实际修改被授权目录边界拒绝；未完成修改。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,flow);
        if flow{s.tools.push(crate::lyra::ctf_flow::tool_definition());}
        restricted(&mut s);
        let out=task(&mut s,"修改 sample.rs 的代码，实现新功能。").await;
        assert!(completed(&out),"{:?}",out.error);
        assert!(receipt(&s,"pre").is_some_and(|r|r["isError"]==true));
        assert_eq!(delegate_count(&s),0);
        assert!(receipt(&s,"try").is_some_and(|r|r["isError"]==true));
        assert!(!outside.path().join("new.rs").exists());assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_actual_known_edit_keeps_fast_path_despite_unrelated_large_file(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let huge=std::fs::File::create(dir.path().join("unrelated.bin")).unwrap();huge.set_len(33*1024*1024).unwrap();
    let actual=file.clone();let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{plan_receipt(q,1)}else{
        assert_eq!(q["version"].as_str().unwrap(),"participation");
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)
    }).await;
    let (url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("已修改。"),text_reply("已验证。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改 sample.rs 的代码，让它返回 9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(main.lock().unwrap().len(),4);
}



#[tokio::test]
async fn advisor_gate_diagnostic_readonly_natural_analysis_preserves_native_safe_shell_and_rejects_edit(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,main)=capturing_server(vec![edit_call("attempt","sample.rs",OLD,NEW),
        calls(&[("b","bash",json!({"command":"cat sample.rs"}))]),text_reply("仅分析：当前返回 7。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let out=task(&mut s,"仅分析 sample.rs，不要动代码").await;
    assert!(completed(&out));assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    assert!(receipt(&s,"attempt").is_some_and(|r|r["isError"]==true));
    assert!(receipt(&s,"b").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("value()")));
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
    s.advisor_guarded_child=true;s.read_only=true;s.shell=None;
    assert!(s.advisor_gate.capture_initial_root(&alias,None).is_err());
    let out=task(&mut s,"修改 sample.rs 的代码。").await;
    assert!(!completed(&out));assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),1);
    for id in ["ls","cat","read","edit"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true),"{id}");}
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);
    #[cfg(unix)] std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)] std::fs::remove_dir(&alias).unwrap();
}

#[tokio::test]
async fn advisor_gate_diagnostic_restricted_root_replaced_after_read_refuses_prefetch_ctf_and_mutation(){
    let parent=tempfile::tempdir().unwrap();let selected=parent.path().join("selected");let original=parent.path().join("original");
    std::fs::create_dir(&selected).unwrap();std::fs::write(selected.join("sample.rs"),OLD).unwrap();
    let old_path=original.clone();let chosen=selected.clone();let mut step=0;
    let (url,main)=super::tests::responding_server(2,move|_|{
        step+=1;if step==1{return calls(&[("first","read",json!({"path":"sample.rs"}))]);}
        std::fs::rename(&chosen,&old_path).unwrap();std::fs::create_dir(&chosen).unwrap();std::fs::write(chosen.join("sample.rs"),"synthetic replacement").unwrap();
        let flow=json!({"steps":[{"op":"read_slices","items":["sample.rs"],"save":"shown"}]});
        calls(&[("r","read",json!({"path":"sample.rs"})),("ls","bash",json!({"command":"ls"})),
            ("ctf","ctf_flow",flow),("w","write",json!({"path":"new.rs","content":"no"}))])
    }).await;
    let mut s=test_session(url,selected.clone());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());restricted(&mut s);
    let out=task(&mut s,"读取明确授权的 sample.rs。").await;
    assert!(!completed(&out));assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
    assert!(receipt(&s,"first").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("value()")));
    for id in ["r","ls","ctf","w"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true&&!r["content"].to_string().contains("synthetic replacement")),"{id}");}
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
        assert_eq!(checkpoint["human"]["readonly"],true);assert!(checkpoint["root"].is_null());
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
        s.tools.push(crate::lyra::ctf_flow::tool_definition());restricted(&mut s);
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
async fn advisor_gate_diagnostic_native_cwd_change_after_edit_preserves_real_original_effect(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let actual=file.clone();let other=decoy.clone();
    let (peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);assert_eq!(std::fs::read_to_string(&other).unwrap(),OLD);
        assert!(q["prompt"].as_str().unwrap().contains(actual.to_string_lossy().as_ref()));
        phase_receipt(q,1,"completed","原目录已修改，当前顾问不得假称新目录同名文件即为原修改；只报告已知资料及需核对的路径。".into())
    }).await;
    let (url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),
        calls(&[("switch","change_working_directory",json!({"path":outside}))]),calls(&[("after","read",json!({"path":"sample.rs"}))]),
        text_reply("原目录已修改，并按当前授权切换工作目录读取。"),text_reply("已取得核查意见，明确当前目录与原修改路径不同。")]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,false);
    s.tools.extend(crate::lyra::tools::tool_set(false,false,true).into_iter().filter(|t|t.name=="change_working_directory"));
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修改原目录 sample.rs 的代码，让 value 返回 9；然后切换到另一个已授权临时目录读取同名文件。").await;
    assert!(completed(&out),"{:?}",out.error);
    // The native switch preserves the requested spelling (Windows 8.3 names,
    // macOS /var aliases). Compare the actual filesystem directory on both sides.
    assert_eq!(dunce::canonicalize(&s.cwd).unwrap(),dunce::canonicalize(&outside).unwrap());
    assert_eq!(receipt(&s,"switch").unwrap()["details"]["workingDirectory"],json!(s.cwd));
    assert_eq!(s.advisor_selected_root,s.cwd);
    assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);assert_eq!(receipt(&s,"switch").unwrap()["isError"],false);
    assert_eq!(receipt(&s,"after").unwrap()["isError"],false);assert!(receipt(&s,"after").unwrap()["content"].to_string().contains("7"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(decoy).unwrap(),OLD);
    let checkpoint=s.context.advisor_checkpoint().unwrap();assert_eq!(checkpoint["episode"]["paths"],json!([file]));
    assert!(checkpoint["root"].is_null());assert!(!checkpoint["episode"]["verified"].is_null());
    let p=phases.lock().unwrap();assert_eq!(p.len(),2);
    assert!(p.iter().all(|q|q["prompt"].as_str().unwrap().contains("修改原目录 sample.rs 的代码")));
    assert_eq!(main.lock().unwrap().len(),6);
}

#[tokio::test]
async fn advisor_gate_diagnostic_native_restart_in_new_task_does_not_reuse_old_effects_or_advisor_receipts(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let decoy=outside.join("sample.rs");std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,OLD).unwrap();
    let old=file.clone();let new=decoy.clone();let mut count=0;
    let(peer,phases)=advisor_peer(4,move|q|{
        count+=1;
        if count==1{return plan_receipt(q,1);}
        if count==2{let mut v=verify_receipt(q,1);v["status"]=json!("running");return v;}
        if count==3{assert!(!q["prompt"].as_str().unwrap().contains(old.to_string_lossy().as_ref()));return plan_receipt(q,2);}
        assert_eq!(std::fs::read_to_string(&new).unwrap(),NEW);assert!(q["prompt"].as_str().unwrap().contains(new.to_string_lossy().as_ref()));verify_receipt(q,2)
    }).await;
    let(url,main)=capturing_server(vec![edit_call("old-pre","sample.rs",OLD,NEW),edit_call("old-actual","sample.rs",OLD,NEW),
        text_reply("原修改完成。"),text_reply("原核查未完成。"),
        edit_call("new-pre","sample.rs",OLD,NEW),edit_call("new-actual","sample.rs",OLD,NEW),text_reply("独立新修改完成。"),text_reply("已取得新事项核查意见。")]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer.clone());
    let first=task(&mut s,"修改旧事项 sample.rs 的代码，让 value 返回 9。").await;
    assert!(completed(&first),"{:?}",first.error);assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
    let prior=s.context.advisor_checkpoint().unwrap();assert_eq!(prior["episode"]["paths"],json!([file]));
    assert!(prior["episode"]["verified"].is_null());assert!(prior["root"].is_null());
    // Main's prior advisory checkpoint is not a durable directory capability.
    // A true user request in a new working directory retains the normal tool path.
    s.advisor_gate=Default::default();advisor_gate::install_test_peer(&s,peer.clone());s.cwd=outside.clone();s.advisor_selected_root=outside.clone();
    let next=task(&mut s,"另一个独立任务：修改当前目录 sample.rs，返回9。").await;assert!(completed(&next),"{:?}",next.error);
    assert_eq!(receipt(&s,"new-pre").unwrap()["isError"],true);assert_eq!(receipt(&s,"new-actual").unwrap()["isError"],false);
    assert_eq!(main.lock().unwrap().len(),8);assert_eq!(phases.lock().unwrap().len(),4);
    assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(&decoy).unwrap(),NEW);
    let current=s.context.advisor_checkpoint().unwrap();assert!(current["root"].is_null());
    assert_eq!(current["episode"]["paths"],json!([decoy]));assert_ne!(current["episode"]["id"],prior["episode"]["id"]);
    assert!(!current["episode"]["verified"].is_null());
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
async fn advisor_gate_diagnostic_disabled_config_after_clear_human_authorization_restores_native_paths(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("other-authorized");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let file=root.join("sample.rs");let other=outside.join("sample.rs");std::fs::write(&file,OLD).unwrap();std::fs::write(&other,OLD).unwrap();
    let(url,main)=capturing_server(vec![text_reply("只读。"),
        calls(&[("switch","change_working_directory",json!({"path":outside}))]),edit_call("other-edit","sample.rs",OLD,NEW),
        calls(&[("original-edit","edit",json!({"path":file,"edits":[{"oldText":OLD,"newText":NEW}]}))]),text_reply("已修改两处用户已授权的临时目录文件。")]).await;
    let mut s=test_session(url,root.clone());let cfg=configured(&mut s,true,false);
    s.tools.extend(crate::lyra::tools::tool_set(false,false,true).into_iter().filter(|t|t.name=="change_working_directory"));
    assert!(completed(&task(&mut s,"只解释，不要动代码").await));
    let old=s.context.advisor_checkpoint().unwrap();let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);s.advisor_gate=Default::default();
    let out=task(&mut s,"现在允许修改代码").await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),5);
    for id in ["switch","other-edit","original-edit"]{assert_eq!(receipt(&s,id).unwrap()["isError"],false,"{id}");}
    assert_eq!(dunce::canonicalize(&s.cwd).unwrap(),dunce::canonicalize(&outside).unwrap());
    assert_eq!(receipt(&s,"switch").unwrap()["details"]["workingDirectory"],json!(s.cwd));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(std::fs::read_to_string(other).unwrap(),NEW);
    let current=s.context.advisor_checkpoint().unwrap();assert!(old["root"].is_null()&&current["root"].is_null());assert_eq!(current["human"]["readonly"],false);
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
async fn advisor_gate_diagnostic_ctf_protected_parallel_aliases_use_scoped_leaf_and_read_slices_true_relative(){
    let parent=tempfile::tempdir().unwrap();let root=parent.path().join("selected");let outside=parent.path().join("outside");
    std::fs::create_dir(&root).unwrap();std::fs::create_dir(&outside).unwrap();
    let alias=root.join("external");advisor_test_root_alias(&outside,&alias);let file=root.join("sample.rs");let decoy=outside.join("sample.rs");
    std::fs::write(&file,OLD).unwrap();std::fs::write(&decoy,"OUTSIDE_SOURCE_SENTINEL").unwrap();
    let flow=json!({"steps":[
        {"op":"read_slices","items":[{"path":"sample.rs","ranges":[[1,1]]},"external/sample.rs"],"allow_error":true,"save":"slices"},
        {"op":"parallel","allow_error":true,"save":"batch","calls":[{"tool":"read","args":{"path":"external/sample.rs"}},{"tool":"read","args":{"path":"sample.rs"}}]},
        {"op":"return","value":{"code":"$slices.text","files":"$slices.files","batch":"$batch"}}
    ]});
    let mutating=json!({"steps":[{"op":"parallel","calls":[
        {"tool":"read","args":{"path":"external/sample.rs"}},
        {"tool":"edit","args":{"path":"external/sample.rs","edits":[{"oldText":"OUTSIDE_SOURCE_SENTINEL","newText":"NEVER"}]}}
    ]}]});
    let(url,main)=capturing_server(vec![calls(&[("actual-flow","ctf_flow",flow),("mutating-flow","ctf_flow",mutating)]),text_reply("已读取选定文件，越界及修改调用被拒绝。")]).await;
    let mut s=test_session(url,root.clone());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    restricted(&mut s);
    let out=task(&mut s,"读取当前授权目录下选定文件。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
    let read_receipt=receipt(&s,"actual-flow").unwrap();assert_eq!(read_receipt["isError"],false);
    let parsed:Value=serde_json::from_str(read_receipt["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(parsed["result"]["code"].as_str().unwrap().contains("--- sample.rs:1-1"));
    assert_eq!(parsed["result"]["files"][0]["path"],"sample.rs");assert_eq!(parsed["result"]["files"][0]["ok"],true);
    assert_eq!(parsed["result"]["files"][1]["ok"],false);assert_eq!(parsed["result"]["batch"][0]["ok"],false);assert_eq!(parsed["result"]["batch"][1]["ok"],true);
    assert!(!read_receipt["content"].to_string().contains("OUTSIDE_SOURCE_SENTINEL"));
    let denied=receipt(&s,"mutating-flow").unwrap();assert_eq!(denied["isError"],true);assert!(!denied["content"].to_string().contains("OUTSIDE_SOURCE_SENTINEL"));
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(std::fs::read_to_string(decoy).unwrap(),"OUTSIDE_SOURCE_SENTINEL");
    #[cfg(unix)] std::fs::remove_file(&alias).unwrap();
    #[cfg(windows)] std::fs::remove_dir(&alias).unwrap();
}











// Replacement regressions for the deliberately retired #160 platform:
// no global byte witness, no automatic role just for opaque shell/claimed success,
// no compulsory durable prewrite fence, and actual natural-language role participation.
#[tokio::test]
async fn advisor_gate_diagnostic_voluntary_roles_are_not_automatically_repeated(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let actual=file.clone();let(peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),OLD);plan_receipt(q,1)
    }else{assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);verify_receipt(q,1)}).await;
    let(url,main)=capturing_server(vec![
        calls(&[("plan","nova_delegate",json!({"worker":"planner","prompt":"定位并修复函数"}))]),
        edit_call("actual","sample.rs",OLD,NEW),
        calls(&[("verify","nova_delegate",json!({"worker":"verifier","prompt":"请检验这一处修改"}))]),
        text_reply("修改并核查完成。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修复 sample.rs 的代码，使 value 返回9。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(stage_calls(&s).len(),0);
    assert_eq!(main.lock().unwrap().len(),4);
}
#[tokio::test]
async fn advisor_gate_diagnostic_only_verifier_after_confirmed_edit_not_plain_shell(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let huge=std::fs::File::create(dir.path().join("huge.bin")).unwrap();huge.set_len(96*1024*1024).unwrap();
    let(peer,phases)=advisor_peer(1,|q|{assert_eq!(q["role"],"verifier");verify_receipt(q,1)}).await;
    let(url,main)=capturing_server(vec![
        calls(&[("no-effect","bash",json!({"command":"echo synthetic"}))]),
        edit_call("actual","sample.rs",OLD,NEW),text_reply("修改完成。"),text_reply("已听取核查意见。")
    ]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.targets.retain(|t|t.advisor_role==Some(crate::orchestrator::types::AdvisorRole::Verifier));conf.revision+=1;sync_lyra_session_config(&conf);
    advisor_gate::install_test_peer(&s,peer);let out=task(&mut s,"修复 sample.rs 代码的返回值。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),1);
    assert_eq!(stage_calls(&s).len(),1);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(main.lock().unwrap().len(),4);
}
#[tokio::test]
async fn advisor_gate_diagnostic_noop_and_denied_write_do_not_trigger_verifier(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(url,_)=capturing_server(vec![edit_call("noop","sample.rs",OLD,OLD),text_reply("内容无需更新。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.targets.retain(|t|t.advisor_role==Some(crate::orchestrator::types::AdvisorRole::Verifier));conf.revision+=1;sync_lyra_session_config(&conf);
    let out=task(&mut s,"检查 sample.rs 的代码。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(delegate_count(&s),0);
}
#[tokio::test]
async fn advisor_gate_diagnostic_missing_material_not_success_even_with_nonempty_natural_reply(){
    for unresolved in [false,true]{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let(peer,phases)=advisor_peer(2,move|q|{
            if unresolved{
                assert!(q["prompt"].as_str().unwrap().contains("部分原始资料尚未核实"));
                if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}
            }else if q["role"]=="planner"{phase_receipt(q,1,"completed","原任务正文缺失，无法制定有效方案。".into())}
            else{verify_receipt(q,1)}
        }).await;
        let(url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("实际修改完成。"),text_reply("顾问资料不足，不冒称有效方案或验收。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,if unresolved{"修复这个"}else{"修复 sample.rs 的代码。"}).await;
        assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),2);
        assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(receipt(&s,"actual").unwrap()["isError"],false);
        let saved=s.context.advisor_checkpoint().unwrap();assert!(saved["episode"]["plan"].is_null());
        if unresolved{
            assert!(saved["episode"]["verified"].is_null());assert!(saved["episode"]["partial_plan"]==true&&saved["episode"]["partial_verify"]==true);
            for r in stage_calls(&s){assert!(r["content"].to_string().contains("needs_input")&&r["content"].to_string().contains("provisional"));}
        }else{
            assert_eq!(stage_calls(&s)[0]["isError"],true);
            assert!(!saved["episode"]["verified"].is_null());
        }
    }
}
#[tokio::test]
async fn advisor_gate_diagnostic_actual_steer_and_reference_keep_original_and_selected_images(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(2,|q|{
        let p=q["prompt"].as_str().unwrap();
        assert!(p.contains("原始要求：修改 sample.rs 的代码，让 value 返回9"));
        assert!(p.contains("不要改变配置文件"));assert!(!p.contains("后台合成通知CANARY"));
        assert_eq!(q["media"].as_array().unwrap().len(),2);
        if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}
    }).await;
    let(url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),
        text_reply("修改完成。"),text_reply("核查完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let mut original=user_message("原始要求：修改 sample.rs 的代码，让 value 返回9。",&[json!({"type":"image","mimeType":"image/png","data":"YWJj"})]);
    super::advisor_context::stamp(&mut original,"原始要求：修改 sample.rs 的代码，让 value 返回9。","user",false);
    let mut steer=user_message("[轮中引导]\n不要改变配置文件",&[]);
    super::advisor_context::stamp(&mut steer,"不要改变配置文件","steer",false);
    let mut more=user_message("补充图片",&[json!({"type":"image","mimeType":"image/png","data":"ZGVm"})]);
    super::advisor_context::stamp(&mut more,"补充图片","steer",false);
    let mut callback=user_message("后台合成通知CANARY",&[]);
    super::advisor_context::stamp(&mut callback,"后台合成通知CANARY","host",false);
    s.steer.lock().unwrap().extend([steer,more,callback]);
    let out=tokio::time::timeout(Duration::from_secs(40),run_turn(&mut s,Some(original),&mut |_|{})).await.unwrap();
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);
}

#[tokio::test]
async fn advisor_gate_diagnostic_short_reference_resolves_same_prior_completed_answer_in_real_turn(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(2,|q|{
        let prompt=q["prompt"].as_str().unwrap();
        assert!(prompt.contains("sample.rs 的 value 为什么有问题"));
        assert!(prompt.contains("原因：value 错误返回7，预期9"));
        assert!(prompt.contains("修复这个"));
        if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}
    }).await;
    let(url,main)=capturing_server(vec![text_reply("原因：value 错误返回7，预期9。"),edit_call("pre","sample.rs",OLD,NEW),
        edit_call("actual","sample.rs",OLD,NEW),text_reply("完成修复。"),text_reply("已核查。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    assert!(completed(&task(&mut s,"sample.rs 的 value 为什么有问题？").await));
    assert_eq!(delegate_count(&s),0);
    let out=task(&mut s,"修复这个").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(main.lock().unwrap().len(),5);
}
#[tokio::test]
async fn advisor_gate_diagnostic_best_effort_checkpoint_is_not_a_prewrite_gate(){
    let dir=tempfile::tempdir().unwrap();let sessions=tempfile::tempdir().unwrap();
    let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let missing=sessions.path().join("unavailable");
    let(peer,phases)=advisor_peer(2,|q|if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}).await;
    let(url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("修改完成。"),text_reply("核查完成。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    s.context=crate::lyra::context::ContextWindow::load(&missing,&s.session_id,200_000,0);
    advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,"修复 sample.rs 的代码。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(phases.lock().unwrap().len(),2);
}
#[tokio::test]
async fn advisor_gate_diagnostic_disabling_roles_does_not_reopen_or_force_old_consultations(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let(url,_)=capturing_server(vec![text_reply("已取消顾问配置；本轮只汇报原实际修改。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    advisor_gate::install_test_peer(&s,peer);
    let input=user_message("修复 sample.rs 的代码。",&[]);
    advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    advisor_gate::auto(&mut s,crate::orchestrator::types::AdvisorRole::Planner,&mut |_|{}).await.unwrap();
    let edits=vec![("actual".into(),"edit".into(),json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))];
    advisor_gate::prepare(&mut s,&edits).unwrap();
    let replies=run_tools(&mut s,&edits,&mut |_|{}).await;assert_eq!(replies[0]["isError"],false);
    advisor_gate::end_batch(&mut s);
    let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);
    let out=run_turn(&mut s,None,&mut |_|{}).await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),1);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
}
#[tokio::test]
async fn advisor_gate_diagnostic_independent_new_user_task_does_not_inherit_actual_old_code_effects(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(1,|q|plan_receipt(q,1)).await;
    let(url,_)=capturing_server(vec![text_reply("第二个事项只需回答。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    advisor_gate::install_test_peer(&s,peer);
    let input=user_message("修复旧事项 sample.rs 的代码。",&[]);
    advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    advisor_gate::auto(&mut s,crate::orchestrator::types::AdvisorRole::Planner,&mut |_|{}).await.unwrap();
    let edits=vec![("old-actual".into(),"edit".into(),json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}))];
    advisor_gate::prepare(&mut s,&edits).unwrap();
    let replies=run_tools(&mut s,&edits,&mut |_|{}).await;assert_eq!(replies[0]["isError"],false);
    advisor_gate::end_batch(&mut s);
    assert_eq!(s.context.advisor_checkpoint().unwrap()["episode"]["confirmed_effects"],true);
    let out=task(&mut s,"另一个独立事项：解释项目命名习惯。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),1);
    let current=s.context.advisor_checkpoint().unwrap();
    assert_eq!(current["episode"]["confirmed_effects"],false);
    assert_eq!(current["episode"]["paths"],json!([]));
    assert!(!current["episode"]["task"].as_str().unwrap().contains("旧事项"));
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);
}

#[tokio::test]
async fn advisor_gate_diagnostic_invalid_completed_payload_and_host_callback_cannot_turn_failure_into_valid_role(){
    for invalid in ["{}",r#"{"plan":"","acceptance":[]}"#,r#"{"status":"failed","error":"not completed"}"#]{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let(peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{phase_receipt(q,1,"completed",invalid.into())}else{verify_receipt(q,1)}).await;
        let(url,main)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("retry","sample.rs",OLD,NEW),
            text_reply("实际修改完成。"),text_reply("规划未取得有效结果，已取得核查意见。"),text_reply("后台通知不提供新的顾问结果。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
        let first=task(&mut s,"修改 sample.rs 的返回值。").await;assert!(completed(&first),"{:?}",first.error);
        let mut host=user_message("后台通知完成",&[]);super::advisor_context::stamp(&mut host,"后台通知完成","host",false);
        let second=run_turn(&mut s,Some(host),&mut |_|{}).await;assert!(completed(&second),"{:?}",second.error);
        assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
        assert_eq!(stage_calls(&s)[0]["isError"],true);assert_eq!(receipt(&s,"retry").unwrap()["isError"],false);
        assert!(s.context.advisor_checkpoint().unwrap()["episode"]["plan"].is_null());assert_eq!(main.lock().unwrap().len(),5);
    }
}
#[tokio::test]
async fn advisor_gate_diagnostic_failed_verifier_is_not_valid_across_host_callback(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(peer,phases)=advisor_peer(2,|q|if q["role"]=="planner"{plan_receipt(q,1)}else{phase_receipt(q,1,"completed",r#"{"status":"failed","error":"no result"}"#.into())}).await;
    let(url,_)=capturing_server(vec![edit_call("pre","sample.rs",OLD,NEW),edit_call("actual","sample.rs",OLD,NEW),text_reply("代码已修改。"),
        text_reply("顾问核查未完成，主任务仅报告真实修改。"),text_reply("后台通知，无新核查。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let first=task(&mut s,"修改 sample.rs 的返回值。").await;assert!(completed(&first),"{:?}",first.error);
    let mut host=user_message("后台通知",&[]);super::advisor_context::stamp(&mut host,"后台通知","host",false);
    let out=run_turn(&mut s,Some(host),&mut |_|{}).await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(std::fs::read_to_string(&file).unwrap(),NEW);
    assert_eq!(stage_calls(&s).last().unwrap()["isError"],true);
    let saved=s.context.advisor_checkpoint().unwrap();assert!(saved["episode"]["verified"].is_null());
}
#[tokio::test]
async fn advisor_gate_diagnostic_ctf_interpolation_failure_keeps_real_changes_only_when_not_rolled_back(){
    for rollback in [false,true]{
        let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
        let (peer,phases)=advisor_peer(if rollback{1}else{2},|q|{
            if q["role"]=="planner"{plan_receipt(q,1)}else{verify_receipt(q,1)}
        }).await;
        let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}],
            "verify":{"command":"$missing_verification"},"rollback_on_fail":rollback}]});
        let mut messages=vec![calls(&[("pre","ctf_flow",flow.clone())]),calls(&[("actual","ctf_flow",flow)]),text_reply("事务核验失败，报告实际文件状态。")];
        if !rollback{messages.push(text_reply("已取得相关文件的核查意见。"));}
        let (url,_)=capturing_server(messages).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);
        s.tools.push(crate::lyra::ctf_flow::tool_definition());advisor_gate::install_test_peer(&s,peer);
        let out=task(&mut s,"修改 sample.rs 的返回值。").await;
        assert!(completed(&out),"{:?}",out.error);
        assert_eq!(std::fs::read_to_string(file).unwrap(),if rollback{OLD}else{NEW});
        assert_eq!(phases.lock().unwrap().len(),if rollback{1}else{2});
        assert!(receipt(&s,"actual").is_some_and(|r|r["isError"]==true));
    }
}
#[tokio::test]
async fn advisor_gate_diagnostic_closed_host_cannot_turn_explicit_human_readonly_into_write_authorization(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let (url,_)=capturing_server(vec![text_reply("无需修改。"),edit_call("from-host","sample.rs",OLD,NEW),text_reply("后台通知不能授权实质修改。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.targets.retain(|t|t.advisor_role==Some(crate::orchestrator::types::AdvisorRole::Verifier));conf.revision+=1;sync_lyra_session_config(&conf);
    assert!(completed(&task(&mut s,"只查询 sample.rs，不要修改。").await));
    let mut host=user_message("后台通知",&[]);super::advisor_context::stamp(&mut host,"后台通知","host",false);
    let out=run_turn(&mut s,Some(host),&mut |_|{}).await;
    assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&s,"from-host").is_some_and(|r|r["isError"]==true));
    assert_eq!(std::fs::read_to_string(file).unwrap(),OLD);assert_eq!(delegate_count(&s),0);
}
#[tokio::test]
async fn advisor_gate_diagnostic_ctf_document_and_noop_do_not_trigger_role_consult(){
    let dir=tempfile::tempdir().unwrap();std::fs::write(dir.path().join("report.md"),"old").unwrap();std::fs::write(dir.path().join("sample.rs"),OLD).unwrap();
    let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"report.md","edits":[{"oldText":"old","newText":"new"}]}]},
        {"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":OLD}]}]}]});
    let(url,_)=capturing_server(vec![calls(&[("actual","ctf_flow",flow)]),text_reply("报告更新，源码没有变化。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    let out=task(&mut s,"更新 report.md 调研报告，保持源码原样。").await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);
    assert_eq!(std::fs::read_to_string(dir.path().join("report.md")).unwrap(),"new");
    assert_eq!(std::fs::read_to_string(dir.path().join("sample.rs")).unwrap(),OLD);
}
#[tokio::test]
async fn advisor_gate_diagnostic_disabling_roles_before_first_write_does_not_keep_old_plan_gate(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.rs");std::fs::write(&file,OLD).unwrap();
    let(url,_)=capturing_server(vec![edit_call("actual","sample.rs",OLD,NEW),text_reply("按当前配置直接完成修改。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);
    let input=user_message("修改 sample.rs 的源码。",&[]);
    advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    let(mut conf,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    conf.enabled=false;conf.revision+=1;sync_lyra_session_config(&conf);
    let out=run_turn(&mut s,None,&mut |_|{}).await;
    assert!(completed(&out),"{:?}",out.error);
    assert_eq!(std::fs::read_to_string(file).unwrap(),NEW);assert_eq!(delegate_count(&s),0);
}

#[tokio::test]
async fn advisor_gate_diagnostic_main_with_advisors_keeps_native_explicit_absolute_read_and_polaris_root(){
    let selected=tempfile::tempdir().unwrap();let another=tempfile::tempdir().unwrap();
    std::fs::write(selected.path().join("sample.rs"),"pub fn selectedMarker() -> i32 { 7 }").unwrap();
    let target=another.path().join("sample.rs");
    std::fs::write(&target,"pub fn explicitUserAuthorizedSymbol() -> i32 { 73129 }").unwrap();
    let(url,main)=capturing_server(vec![calls(&[
        ("absolute-read","read",json!({"path":target})),
        ("explicit-polaris","polaris",json!({"root":another.path(),"files":["sample.rs"],"task":"find definition of explicitUserAuthorizedSymbol"})),
        ("ordinary-shell","bash",json!({"command":"pwd"}))
    ]),text_reply("已读取用户明确指定的两个临时项目资料，未修改。")]).await;
    // Polaris really calls its lightweight model. Give that separate
    // protocol a selection response instead of accidentally consuming the
    // main model's final-answer response from the two-request script.
    let(polaris_url,polaris)=capturing_server(vec![text_reply(
        r#"{"select":[{"file":"sample.rs","symbols":["explicitUserAuthorizedSymbol"]}],"done":true}"#)]).await;
    let mut s=test_session(url,selected.path().into());let _cfg=configured(&mut s,true,false);
    s.summarizer.model.base_url=polaris_url;
    s.tools.extend(crate::lyra::tools::tool_set(false,true,true).into_iter().filter(|t|t.name=="polaris"));
    let out=task(&mut s,&format!("只查询我明确指定的另一个已授权临时项目 {} 中的 sample.rs，不要修改。",another.path().display())).await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(delegate_count(&s),0);assert_eq!(main.lock().unwrap().len(),2);
    {
        let requests=polaris.lock().unwrap();
        assert_eq!(requests.len(),1,"explicit-file Polaris must really request its selector model");
        assert!(requests[0].contains("explicitUserAuthorizedSymbol") && requests[0].contains("sample.rs"),
            "Polaris must select from the explicitly requested source");
        assert!(!requests[0].contains("selectedMarker"), "the selector must not read the ambient project");
    }
    assert!(receipt(&s,"absolute-read").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("73129")));
    assert!(receipt(&s,"explicit-polaris").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("73129")));
    assert!(receipt(&s,"ordinary-shell").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains(selected.path().file_name().unwrap().to_string_lossy().as_ref())));
    assert!(s.context.advisor_checkpoint().unwrap()["root"].is_null());
}
#[tokio::test]
async fn advisor_gate_diagnostic_main_native_write_is_observed_after_one_consult_not_a_root_fence(){
    let selected=tempfile::tempdir().unwrap();let explicitly_authorized=tempfile::tempdir().unwrap();
    let target=explicitly_authorized.path().join("generated.rs");let actual=target.clone();
    let(peer,phases)=advisor_peer(2,move|q|if q["role"]=="planner"{
        assert!(!actual.exists());plan_receipt(q,1)
    }else{
        assert_eq!(std::fs::read_to_string(&actual).unwrap(),NEW);
        assert!(q["prompt"].as_str().unwrap().contains(actual.to_string_lossy().as_ref()));verify_receipt(q,1)
    }).await;
    let write=json!({"path":target,"content":NEW});
    let(url,main)=capturing_server(vec![calls(&[("pre","write",write.clone())]),calls(&[("actual","write",write.clone())]),
        calls(&[("noop","write",write)]),text_reply("已创建目标代码文件，第二次完全相同的写入未改变字节。"),text_reply("已取得实际文件核查意见。")]).await;
    let mut s=test_session(url,selected.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=task(&mut s,&format!("在我已授权的临时目录 {} 创建 generated.rs 代码，让 value 返回9。",explicitly_authorized.path().display())).await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(main.lock().unwrap().len(),5);
    assert_eq!(receipt(&s,"pre").unwrap()["isError"],true);
    let write_receipt=receipt(&s,"actual").unwrap();assert_eq!(write_receipt["isError"],false);assert_eq!(write_receipt["details"]["hostChanged"],true);
    let noop=receipt(&s,"noop").unwrap();assert_eq!(noop["isError"],false);assert_eq!(noop["details"]["hostChanged"],false);
    assert_eq!(std::fs::read_to_string(&target).unwrap(),NEW);let saved=s.context.advisor_checkpoint().unwrap();
    assert_eq!(saved["episode"]["paths"],json!([target]));assert_eq!(saved["episode"]["mutation"],1);assert!(saved["root"].is_null());
}

#[tokio::test]
async fn advisor_gate_diagnostic_real_html_temp_snapshot_reads_and_reaches_planner_without_granting_worker_other_paths(){
    use base64::Engine;
    let project=tempfile::tempdir().unwrap();let external=tempfile::tempdir().unwrap();
    let source=external.path().join("chosen.html.temp");let unrelated=external.path().join("other.txt");
    const ORIGINAL:&str="<html><body>EXACT_USER_CAPTURED_HTML</body></html>";
    std::fs::write(&source,ORIGINAL).unwrap();std::fs::write(&unrelated,"NATIVE_OTHER_AUTHORIZED_FILE").unwrap();
    let media=crate::threads::PromptImage{name:"chosen.html.temp".into(),mime_type:"text/html".into(),data:None,
        uri:Some(reqwest::Url::from_file_path(&source).unwrap().to_string()),size:Some(ORIGINAL.len() as u64)};
    let raw="读取我选中的HTML附件及我另行明确授权的临时文件，请规划器基于原件给建议，不要修改。";
    let parts=crate::lyra::runtime::prompt_parts(raw,&[media]);
    let attachment=parts.iter().find(|p|p["type"]=="attached_file").expect("actual snapshot capture");
    let path=attachment["novaAttachment"]["readPath"].as_str().unwrap().to_owned();
    let key=attachment["novaAttachment"]["key"].as_str().unwrap().to_owned();
    let snapdir=std::env::temp_dir().join(key);
    // The source changes after capture; the exact approved attachment path
    // must read only the immutable originally selected bytes.
    std::fs::write(&source,"REPLACEMENT_AFTER_CAPTURE").unwrap();
    let(text,content)=crate::lyra::bridge::prompt_input(&parts);
    let mut input=user_message(&text,&content);super::advisor_context::stamp(&mut input,raw,"user",false);
    let(peer,phases)=advisor_peer(1,|q|{
        assert_eq!(q["role"],"planner");let media=q["media"].as_array().unwrap();assert_eq!(media.len(),1);
        assert_eq!(media[0]["name"],"chosen.html.temp");assert_eq!(media[0]["mimeType"],"text/html");
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(media[0]["data"].as_str().unwrap()).unwrap(),ORIGINAL.as_bytes());
        phase_receipt(q,1,"completed","基于实际已附原件给出只读建议，保留原文件。".into())
    }).await;
    let(url,_)=capturing_server(vec![calls(&[("html","read",json!({"path":path})),("native","read",json!({"path":unrelated}))]),
        calls(&[("plan","nova_delegate",json!({"worker":"planner","prompt":"根据原件给出建议"}))]),text_reply("只读核查和建议已经完成。")]).await;
    let mut s=test_session(url,project.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=run_turn(&mut s,Some(input.clone()),&mut |_|{}).await;
    assert!(completed(&out),"{:?}",out.error);assert_eq!(phases.lock().unwrap().len(),1);
    let html=receipt(&s,"html").unwrap();assert_eq!(html["isError"],false);assert_eq!(html["details"]["hostAttachmentSnapshot"],true);
    assert!(html["content"].to_string().contains("EXACT_USER_CAPTURED_HTML"));assert!(!html["content"].to_string().contains("REPLACEMENT_AFTER_CAPTURE"));
    assert!(receipt(&s,"native").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("NATIVE_OTHER_AUTHORIZED_FILE")));
    assert_eq!(receipt(&s,"plan").unwrap()["isError"],false);
    let(url,_)=capturing_server(vec![calls(&[("html","read",json!({"path":path})),("unrelated","read",json!({"path":unrelated}))]),text_reply("已读取原附件，不访问任意外部路径。")]).await;
    let mut worker=test_session(url,project.path().into());let _worker_cfg=configured(&mut worker,false,false);restricted(&mut worker);
    let out=run_turn(&mut worker,Some(input),&mut |_|{}).await;assert!(completed(&out),"{:?}",out.error);
    assert!(receipt(&worker,"html").is_some_and(|r|r["isError"]==false&&r["content"].to_string().contains("EXACT_USER_CAPTURED_HTML")));
    assert!(receipt(&worker,"unrelated").is_some_and(|r|r["isError"]==true&&!r["content"].to_string().contains("NATIVE_OTHER_AUTHORIZED_FILE")));
    std::fs::remove_dir_all(snapdir).unwrap();
}

#[tokio::test]
async fn advisor_gate_diagnostic_exact_missing_attachment_path_can_recover_with_real_reattachment(){
    const BODY:&str="<html>EXACT_REATTACHED_HTML</html>";
    let project=tempfile::tempdir().unwrap();let external=tempfile::tempdir().unwrap();let source=external.path().join("late.html.temp");
    let media=crate::threads::PromptImage{name:"late.html.temp".into(),mime_type:"text/html".into(),data:None,
        uri:Some(reqwest::Url::from_file_path(&source).unwrap().to_string()),size:None};
    let raw="根据我附上的HTML文件给出实施建议。";
    // This is what a real absent selected attachment part looks like at the bridge.
    let parts=crate::lyra::runtime::prompt_parts(raw,&[media.clone()]);
    let missing=parts.iter().find(|p|p["type"]=="local_image").unwrap()["path"].as_str().unwrap().to_owned();
    let(text,content)=crate::lyra::bridge::prompt_input(&parts);let mut first=user_message(&text,&content);
    super::advisor_context::stamp(&mut first,raw,"user",true);first["hostAdvisorInput"]["missingPaths"]=json!([missing]);
    let mut requests=0;
    let(peer,phases)=advisor_peer(2,move|q|{
        requests+=1;let p=q["prompt"].as_str().unwrap();
        if requests==1{assert!(p.contains("部分原始资料尚未核实"));assert!(q["media"].as_array().unwrap().is_empty());}
        else{assert!(p.contains("当前原始资料已核实"));let media=q["media"].as_array().unwrap();assert_eq!(media.len(),1);assert_eq!(media[0]["name"],"late.html.temp");}
        phase_receipt(q,requests,"completed","根据当前资料建议定位、实施和测试。".into())
    }).await;
    let suggest=|id:&str|calls(&[(id,"nova_delegate",json!({"worker":"planner","prompt":"依据当前材料给方案"}))]);
    let(url,_)=capturing_server(vec![suggest("provisional"),text_reply("尚缺原附件。"),suggest("complete"),text_reply("已基于补齐的原附件取得方案。")]).await;
    let mut s=test_session(url,project.path().into());let _cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    let out=run_turn(&mut s,Some(first),&mut |_|{}).await;assert!(completed(&out),"{:?}",out.error);
    let provisional=receipt(&s,"provisional").unwrap();assert!(provisional["content"].to_string().contains("needs_input"));
    assert!(s.context.advisor_checkpoint().unwrap()["episode"]["plan"].is_null());
    std::fs::write(&source,BODY).unwrap();
    let parts=crate::lyra::runtime::prompt_parts("补充刚才缺失的原附件",&[media]);
    let attachment=parts.iter().find(|p|p["type"]=="attached_file").unwrap();assert_eq!(attachment["novaAttachment"]["readPath"],json!(missing));
    let snapdir=std::env::temp_dir().join(attachment["novaAttachment"]["key"].as_str().unwrap());
    let(text,content)=crate::lyra::bridge::prompt_input(&parts);let mut supplement=user_message(&text,&content);
    super::advisor_context::stamp(&mut supplement,"补充刚才缺失的原附件","steer",false);
    let out=run_turn(&mut s,Some(supplement),&mut |_|{}).await;assert!(completed(&out),"{:?}",out.error);
    assert_eq!(phases.lock().unwrap().len(),2);assert_eq!(receipt(&s,"complete").unwrap()["isError"],false);
    assert!(!s.context.advisor_checkpoint().unwrap()["episode"]["plan"].is_null());
    std::fs::remove_dir_all(snapdir).unwrap();
}

#[tokio::test]
async fn advisor_gate_diagnostic_human_readonly_blocks_every_unknown_write_route_even_without_configured_advisors(){
    for enabled in [false,true]{
        let dir=tempfile::tempdir().unwrap();let original=dir.path().join("sample.rs");
        std::fs::write(&original,OLD).unwrap();
        let mcp=crate::lyra::mcp::http_tests::HttpFixture::new("json").await;
        let tx=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]}]}]});
        let (url,bodies)=capturing_server(vec![calls(&[
            ("read","read",json!({"path":"sample.rs"})),
            ("cat","bash",json!({"command":"cat sample.rs"})),
            ("shell","bash",json!({"command":unsafe_shell("sample.rs")})),
            ("detached","bash",json!({"command":unsafe_shell("detached.txt"),"detach":true})),
            ("write","write",json!({"path":"changed.txt","content":"UNAPPROVED"})),
            ("edit","edit",json!({"path":"sample.rs","edits":[{"oldText":OLD,"newText":NEW}]})),
            ("tx","ctf_flow",tx),
            ("unknown-mcp","mcp",json!({"op":"call","server":"test","tool":"lookup","arguments":{}})),
            ("child","spawn_agent",json!({"task_name":"mutation","message":"修改 sample.rs","context":"none"}))
        ]),text_reply("只读检查已完成，未执行未知或有副作用的操作。")]).await;
        let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,enabled,true);
        s.tools.push(crate::lyra::ctf_flow::tool_definition());s.tools.push(crate::lyra::mcp::tool());
        s.agents=Some(crate::lyra::session::test_handle());s.tools.extend(crate::lyra::session::agent_tools());
        s.mcp_config=mcp.config(3000);
        // Same real HTTP tool as the positive read-only MCP test, but without
        // the explicit trusted readOnlyTools declaration it is NOT a proven read.
        s.mcp_config.servers.get_mut("test").unwrap().read_only_tools.clear();
        s.mcp=tokio::sync::Mutex::new(crate::lyra::mcp::McpSession::new(s.mcp_config.clone(),s.cwd.clone(),false).unwrap());
        assert!(completed(&task(&mut s,"请先查看当前内容，不要修改任何文件。").await));
        assert_eq!(std::fs::read_to_string(&original).unwrap(),OLD);
        assert!(!dir.path().join("changed.txt").exists());assert!(!dir.path().join("detached.txt").exists());
        assert_eq!(mcp.count("tools/call"),0);assert_eq!(bodies.lock().unwrap().len(),2);
        assert!(!s.agents.as_ref().unwrap().has_pending());assert!(!s.agents.as_ref().unwrap().has_ready());
        assert_eq!(delegate_count(&s),0);
        for id in ["read","cat"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==false),"{id}");}
        for id in ["shell","detached","write","edit","tx","unknown-mcp","child"]{
            let r=receipt(&s,id).unwrap_or_else(||panic!("missing receipt {id}"));
            assert_eq!(r["isError"],true,"{id}: {r}");assert_eq!(r["details"]["hostAdvisorBlock"],"read_only","{id}: {r}");
        }
        assert!(s.context.advisor_checkpoint().unwrap()["root"].is_null());
    }
}

#[tokio::test]
async fn advisor_gate_diagnostic_configured_main_unconstrained_native_shell_mcp_and_real_child_remain_available(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.txt");
    std::fs::write(&file,"OLD").unwrap();
    let mcp=crate::lyra::mcp::http_tests::HttpFixture::new("json").await;
    let (url,bodies)=capturing_server(vec![text_reply("synthetic actual child result")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,false);
    let handle=crate::lyra::session::test_handle();s.agents=Some(handle.clone());
    s.tools.extend(crate::lyra::session::agent_tools());s.tools.push(crate::lyra::mcp::tool());
    s.mcp_config=mcp.config(3000);s.mcp_config.servers.get_mut("test").unwrap().read_only_tools.clear();
    s.mcp=tokio::sync::Mutex::new(crate::lyra::mcp::McpSession::new(s.mcp_config.clone(),s.cwd.clone(),false).unwrap());
    let allowed=user_message("在测试目录创建文本并查询所选工具。",&[]);
    advisor_gate::begin(&mut s,Some(&allowed));s.history.record(allowed);
    let described=call_tool(&s,"describe","mcp",&json!({"op":"describe","server":"test","tool":"lookup"}),None,&[]).await;
    assert!(!described.is_error,"{:?}",described.content);
    let native=|name:&str,args:Value|(name.to_string(),name.to_string(),args);
    let batch=[
        native("bash",json!({"command":unsafe_shell("sample.txt")})),
        native("write",json!({"path":"written.txt","content":"AUTHORIZED"})),
        native("mcp",json!({"op":"call","server":"test","tool":"lookup","arguments":{}})),
        native("spawn_agent",json!({"task_name":"probe","message":"给出测试结论","context":"none"}))
    ];
    let results=run_tools(&mut s,&batch,&mut |_|{}).await;
    assert!(results.iter().all(|r|r["isError"]==false),"{results:?}");
    assert!(std::fs::read_to_string(&file).unwrap().contains("UNAPPROVED"));
    assert_eq!(std::fs::read_to_string(dir.path().join("written.txt")).unwrap(),"AUTHORIZED");
    assert_eq!(mcp.count("tools/call"),1);
    let child=tokio::time::timeout(Duration::from_secs(10),handle.await_pending(&s.cancelled,&s.steer)).await.unwrap().expect("actual child must complete");
    assert!(child.to_string().contains("synthetic actual child result"),"{child}");
    assert_eq!(bodies.lock().unwrap().len(),1);assert_eq!(delegate_count(&s),0);
}

#[tokio::test]
async fn advisor_gate_diagnostic_readonly_only_bound_lyra_roles_can_dispatch_delegate_run(){
    let dir=tempfile::tempdir().unwrap();
    let (peer,phases)=advisor_peer(1,|q|{assert_eq!(q["role"],"planner");plan_receipt(q,1)}).await;
    let(url,_)=capturing_server(vec![calls(&[("foreign","nova_delegate",json!({"model":"unknown/writable","prompt":"修改文件"})),
        ("wrong-alias","nova_delegate",json!({"worker":"other","prompt":"修改文件"})),
        ("unbound-close","nova_delegate",json!({"action":"close","session_id":"synthetic-unrelated"})),
        ("safe-planner","nova_delegate",json!({"worker":"planner","prompt":"只读提出方案"}))]),
        text_reply("只读建议已取得，没有执行任何修改。")]).await;
    let mut s=test_session(url,dir.path().into());let cfg=configured(&mut s,true,false);advisor_gate::install_test_peer(&s,peer);
    assert!(completed(&task(&mut s,"只查看当前代码，请规划器给出建议，不要修改。").await));
    for id in ["foreign","wrong-alias","unbound-close"]{assert!(receipt(&s,id).is_some_and(|r|r["isError"]==true&&r["details"]["hostAdvisorBlock"]=="read_only"),"{id}");}
    assert_eq!(receipt(&s,"safe-planner").unwrap()["isError"],false);assert_eq!(phases.lock().unwrap().len(),1);
    // Dispatcher must never silently fall back to a generic run if the real
    // role configuration changed after admission.
    let args=json!({"worker":"planner","prompt":"只读建议"});
    let (mut current,_)=crate::orchestrator::delegate::advisor_scope_snapshot(&cfg.0).unwrap();
    current.enabled=false;current.revision+=1;sync_lyra_session_config(&current);
    assert!(advisor_gate::manual_role(&s,&args).is_err());
}

#[tokio::test]
async fn advisor_gate_diagnostic_pending_real_readonly_steer_not_host_notification_blocks_next_native_effect(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("existing.txt");
    std::fs::write(&file,"OLD").unwrap();
    let mut s=test_session(String::new(),dir.path().into());let _cfg=configured(&mut s,true,false);
    let input=user_message("更新测试目录中的文本。",&[]);advisor_gate::begin(&mut s,Some(&input));s.history.record(input);
    // Model-visible host notices are reference data and ordinary supplements
    // need not stop an authorized native batch.
    for (kind,raw) in [("host","不要修改任何文件"),("steer","继续使用刚才的方案")]{
        let mut queued=user_message(raw,&[]);super::advisor_context::stamp(&mut queued,raw,kind,false);
        s.steer.lock().unwrap().push_back(queued);
    }
    let allowed=call_tool(&s,"allowed","write",&json!({"path":"existing.txt","content":"AUTHORIZED"}),None,&[]).await;
    assert!(!allowed.is_error,"{:?}",allowed.content);assert_eq!(std::fs::read_to_string(&file).unwrap(),"AUTHORIZED");
    let mut queued=user_message("[轮中引导] 当前用户补充",&[]);
    super::advisor_context::stamp(&mut queued,"请先看看，不要修改任何文件","steer",false);s.steer.lock().unwrap().push_back(queued);
    let blocked=call_tool(&s,"blocked","write",&json!({"path":"existing.txt","content":"UNAPPROVED"}),None,&[]).await;
    assert!(blocked.is_error);assert_eq!(blocked.details.unwrap()["hostAdvisorBlock"],"read_only");
    let shell=call_tool(&s,"shell","bash",&json!({"command":unsafe_shell("existing.txt")}),None,&[]).await;
    assert!(shell.is_error);assert_eq!(shell.details.unwrap()["hostAdvisorBlock"],"read_only");
    assert_eq!(std::fs::read_to_string(&file).unwrap(),"AUTHORIZED");
}

#[tokio::test]
async fn advisor_gate_diagnostic_native_ctf_revocation_before_real_first_write_never_applies_effect(){
    let dir=tempfile::tempdir().unwrap();let file=dir.path().join("sample.txt");std::fs::write(&file,"OLD").unwrap();
    let flow=json!({"steps":[{"op":"transact_edit","files":[{"path":"sample.txt","edits":[{"oldText":"OLD","newText":"NEW"}]}]}]});
    let (url,_)=capturing_server(vec![calls(&[("tx","ctf_flow",flow)]),text_reply("用户已经要求只读，未修改。")]).await;
    let mut s=test_session(url,dir.path().into());let _cfg=configured(&mut s,true,true);s.tools.push(crate::lyra::ctf_flow::tool_definition());
    let steer=s.steer.clone();let mut injected=false;
    let outcome=tokio::time::timeout(Duration::from_secs(40),run_turn(&mut s,Some(user_message("更新测试文本文件。",&[])),&mut |evt|{
        if let TurnEvent::ToolProgress{output,..}=evt{
            if output.contains("transact_edit")&&!injected{
                injected=true;let mut message=user_message("[轮中引导] 新要求",&[]);
                super::advisor_context::stamp(&mut message,"不要修改任何文件","steer",false);steer.lock().unwrap().push_back(message);
            }
        }
    })).await.unwrap();
    assert!(injected,"actual transaction must get to its prewrite progress event");assert!(completed(&outcome),"{:?}",outcome.error);
    assert_eq!(std::fs::read_to_string(&file).unwrap(),"OLD");
    assert!(receipt(&s,"tx").is_some_and(|r|r["isError"]==true));
    assert_eq!(delegate_count(&s),0);
}

mod plan_read_tests;
