//! Native adaptive hand-off: the existing job registry owns the child,
//! deadline and real terminal receipt. No tool is replayed or declared
//! complete on the strength of an asynchronous acknowledgement.
use super::{Session, ToolOutcome};
use serde_json::Value;
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};
use std::time::Duration;
use tokio::{sync::Notify, time::Instant};

const PEER_GRACE: Duration = Duration::from_millis(300);
const MIN_FOREGROUND: Duration = Duration::from_millis(1200);

#[derive(Default)]
pub(super) struct PeerYield {
    eligible: AtomicBool,
    ready: Mutex<Option<Instant>>,
    changed: Notify,
}

impl PeerYield {
    pub(super) fn enable(&self) { self.eligible.store(true, Ordering::SeqCst); }
    pub(super) fn enabled(&self) -> bool { self.eligible.load(Ordering::SeqCst) }
    pub(super) fn observe(&self) {
        if !self.enabled() { return; }
        let mut ready = self.ready.lock().unwrap();
        if ready.is_none() {
            *ready = Some(Instant::now());
            drop(ready);
            self.changed.notify_waiters();
        }
    }
    pub(super) async fn wait(&self, started: Instant) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let at = *self.ready.lock().unwrap();
            if let Some(at) = at {
                // Coalesce cheap siblings and avoid sending another provider
                // request for a command likely to finish in its short window.
                tokio::time::sleep_until((at + PEER_GRACE).max(started + MIN_FOREGROUND)).await;
                return;
            }
            changed.await;
        }
    }
}

// A speculative earlier foreground release needs a stable command identity.
// Opaque dynamic bindings are still executed by the existing scheduler;
// they simply cannot opt into the shorter adaptive foreground window.
pub(super) fn literal_bash_command(args: &Value) -> Option<&str> {
    if args.get("__invalidJson").is_some()
        || args.get("_bind").is_some_and(|v| !v.is_null())
        || super::value_contains_step_ref(&args["command"])
    {
        return None;
    }
    args["command"].as_str().filter(|s| !s.trim().is_empty())
}

// Local configured readonly allowlist only: server hints and model
// assertions are not grants. Actual session still validates, serializes
// its own MCP connection, and governs every response.
pub(super) fn known_readonly_mcp(config: &crate::lyra::mcp::McpConfig, args: &Value) -> bool {
    if args["op"] != "call" || !args.is_object()
        || args.get("__invalidJson").is_some() || super::value_contains_step_ref(args)
        || args.get("_bind").is_some_and(|v| !v.is_null())
        || args.get("_when").is_some_and(|v| !v.is_null())
    { return false; }
    args["server"].as_str().zip(args["tool"].as_str())
        .and_then(|(server, tool)| config.servers.get(server)
            .map(|entry| entry.enabled && entry.read_only_tools.contains(tool)))
        .unwrap_or(false)
}

pub(super) fn readonly_mcp_batch(s: &Session, calls: &[(String, String, Value)]) -> bool {
    // Keep unknown/mutating calls and config/cwd changes as barriers. Only
    // in an all-observation batch may an explicitly readonly MCP call share
    // the scheduler with native observations. No ACP or MCP transport change.
    calls.len() > 1 && calls.iter().any(|(_, name, _)| name == "mcp")
        && !super::advisor_gate::protected(s) && !s.advisor_guarded_child
        && calls.iter().all(|(_, name, args)| s.tools.iter().any(|tool| tool.name == name)
            && match name.as_str() {
                "read" | "polaris" | "context_budget" => true,
                "mcp" => known_readonly_mcp(&s.mcp_config, args),
                _ => false,
            })
}

pub(super) fn actionable(name: &str, args: &Value, outcome: &ToolOutcome, s: &Session) -> bool {
    if outcome.is_error || outcome.content.is_empty() { return false; }
    if let Some(details) = &outcome.details {
        if details["skipped"] == true || details["running"] == true
            || details["jobId"].is_u64() || details["executed"] == false { return false; }
    }
    match name {
        "read" | "polaris" => true,
        "bash" => outcome.details.as_ref().is_some_and(|v| v["exitCode"].as_i64() == Some(0)),
        "mcp" => known_readonly_mcp(&s.mcp_config, args),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn peer_yield_is_event_driven_bounded_and_not_lost_before_wait() {
        let state=PeerYield::default();
        state.observe();
        assert!(tokio::time::timeout(Duration::from_millis(20),state.wait(Instant::now())).await.is_err());
        state.enable();
        let started=Instant::now()-MIN_FOREGROUND;
        state.observe();state.observe();
        state.wait(started).await;
        assert!(started.elapsed()>=MIN_FOREGROUND);
        let now=Instant::now();
        state.wait(now).await;
        assert!(now.elapsed()>=MIN_FOREGROUND);
    }

    #[tokio::test]
    async fn peer_only_scope_preserves_contract_and_isolated_held_call() {
        use super::super::bash_dependency;
        use std::{collections::VecDeque, sync::Arc};
        let calls = vec![
            ("a".into(), "read".into(), json!({"path":"a.txt"})),
            ("b".into(), "bash".into(), json!({"command":"echo b"})),
        ];
        let tools = crate::lyra::tools::tool_set(false,false,false);
        let plan = bash_dependency::Plan::new(&calls,&[Ok(vec![]),Ok(vec![])],&tools);
        let mut held_calls = calls;
        held_calls.push(("c".into(),"read".into(),json!({"path":"c.txt","_after":[2]})));
        let held = bash_dependency::Plan::new(&held_calls,&[Ok(vec![]),Ok(vec![]),Ok(vec![1])],&tools);
        let steer = Arc::new(Mutex::new(VecDeque::from([json!({"content":"new user steer"})])));
        plan.enable_peer_yield(1);
        plan.observe_peer(1);
        let started = Instant::now()-MIN_FOREGROUND;
        plan.scope(1,&steer,None,async {
            assert!(!bash_dependency::await_exit()&&!bash_dependency::yield_for_steer());
            assert!(bash_dependency::stale_after_permission().is_none());
            assert!(!bash_dependency::terminal_contract());
            assert!(bash_dependency::completed_poll("unrelated",123).is_none());
            tokio::time::timeout(Duration::from_secs(2),bash_dependency::wait_for_peer_yield(started)).await.unwrap();
            held.scope(1,&steer,None,async {
                assert!(bash_dependency::await_exit()&&bash_dependency::yield_for_steer());
                assert!(!bash_dependency::terminal_contract());
                assert!(tokio::time::timeout(Duration::from_millis(40),bash_dependency::wait_for_peer_yield(started)).await.is_err(),
                    "a held completion dependency must not inherit another scoped peer's early handoff");
            }).await;
            assert!(!bash_dependency::await_exit()&&!bash_dependency::terminal_contract());
        }).await;
        assert!(!bash_dependency::await_exit()&&!bash_dependency::terminal_contract());
        assert!(tokio::time::timeout(Duration::from_millis(30),bash_dependency::wait_for_peer_yield(started)).await.is_err());
    }

    #[test]
    fn native_dispatcher_future_boundaries_remain_boxed() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = super::super::tests::test_session("http://127.0.0.1:1".into(),dir.path().into());
        let args = json!({"path":"fixture.txt"});
        let leaf = super::super::call_tool(&s,"layout","read",&args,None,&[]);
        let pointer_size = std::mem::size_of::<super::super::BoxFuture<'static,ToolOutcome>>();
        assert_eq!(std::mem::size_of_val(&leaf),pointer_size,"native dispatch must not embed the leaf state in its call-site wrappers");
        drop(leaf);
        let mut pool = super::super::SpeculativePool::default();
        let mut sink = |_|{};
        let calls = [("layout".into(),"read".into(),args)];
        let batch = super::super::run_tools_with_speculative(&mut s,&calls,&mut pool,&mut sink,true);
        assert_eq!(std::mem::size_of_val(&batch),pointer_size,"turn and concurrent waits must not embed the scheduler state");
        drop(batch);
        // Also measure the actual run_tools helper inside the same nested
        // timeout/join shape as the independent-session integration fixture.
        // No large state should be embedded in this enclosing frame.
        let fixture = async {
            tokio::time::timeout(Duration::from_secs(1),async {
                tokio::join!(super::super::run_tools(&mut s,&calls,&mut sink),async {})
            }).await
        };
        assert!(std::mem::size_of_val(&fixture)<64*1024,
            "nested native-tool wait unexpectedly stores a large inline dispatcher frame");
        // Construct only: no model call or tool execution.
        drop(fixture);
    }

    #[test]
    fn dynamic_shell_binding_is_not_an_adaptive_resource_identity() {
        assert_eq!(literal_bash_command(&json!({"command":"echo ordinary"})),Some("echo ordinary"));
        for value in [
            json!({"command":"$1.command"}),
            json!({"command":"echo ${2.name}"}),
            json!({"command":"echo ordinary","_bind":{"command":"$1.command"}}),
            json!({"command":"echo ordinary","__invalidJson":true}),
            json!({"command":""}),
        ] {
            assert_eq!(literal_bash_command(&value),None,"{value}");
        }
    }

    #[test]
    fn literal_mcp_readonly_requires_local_allowlist_and_observation_only_batch() {
        let mut s=super::super::tests::test_session("http://127.0.0.1:1".into(),std::env::temp_dir());
        s.mcp_config=crate::lyra::mcp::config_from_root(&json!({"mcpServers":{
            "trusted":{"enabled":true,"url":"http://127.0.0.1:1/mcp","readOnlyTools":["lookup"]},
            "disabled":{"enabled":false,"url":"http://127.0.0.1:1/mcp","readOnlyTools":["lookup"]}
        }})).expect("fixture config");
        s.tools.push(crate::lyra::mcp::tool());
        s.tools.extend(crate::lyra::tools::tool_set(true,false,false));
        let lookup=json!({"op":"call","server":"trusted","tool":"lookup","arguments":{}});
        assert!(known_readonly_mcp(&s.mcp_config,&lookup));
        for value in [
            json!({"op":"call","server":"trusted","tool":"write","annotations":{"readOnlyHint":true}}),
            json!({"op":"call","server":"disabled","tool":"lookup"}),
            json!({"op":"call","server":"$1.server","tool":"lookup"}),
            json!({"op":"call","server":"trusted","tool":"lookup","_bind":{"tool":"$1.tool"}}),
            json!({"op":"describe","server":"trusted","tool":"lookup"}),
        ] { assert!(!known_readonly_mcp(&s.mcp_config,&value),"{value}"); }
        let c=|id:&str,name:&str,args:Value|(id.to_owned(),name.to_owned(),args);
        assert!(readonly_mcp_batch(&s,&[c("a","mcp",lookup.clone()),c("b","read",json!({"path":"x"}))]));
        assert!(!readonly_mcp_batch(&s,&[c("a","mcp",lookup.clone()),c("b","bash",json!({"command":"echo x"}))]));
        assert!(!readonly_mcp_batch(&s,&[c("a","mcp",lookup.clone()),c("b","change_working_directory",json!({"path":"x"}))]));
        assert!(!readonly_mcp_batch(&s,&[c("a","mcp",lookup)]));
    }
}

#[cfg(test)]
mod native_integration_tests {
    use super::super::*;
    use super::super::tests::{responding_server, test_session, text_reply};
    use serde_json::json;

    fn call(id:&str,name:&str,args:Value)->(String,String,Value){(id.into(),name.into(),args)}
    fn reply(calls:&[(String,String,Value)])->Option<Vec<Value>> {
        let tools=calls.iter().enumerate().map(|(index,(id,name,args))|
            json!({"index":index,"id":id,"function":{"name":name,"arguments":args.to_string()}}))
            .collect::<Vec<_>>();
        Some(vec![json!({"choices":[{"delta":{"tool_calls":tools},"finish_reason":"tool_calls"}],
            "usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}})])
    }
    fn native_session(url:String,cwd:&Path)->Session {
        let mut s=test_session(url,cwd.to_path_buf());
        s.session_id=format!("multiline-{}",uuid::Uuid::new_v4());
        s.read_only=false;
        s.shell=Some(crate::lyra::prompt::detect_shell());
        s.tools.extend(crate::lyra::tools::tool_set(false,false,false));
        s
    }
    fn gated_failure_command(s:&Session)->&'static str {
        match &s.shell.as_ref().unwrap().kind {
            crate::lyra::prompt::ShellKind::Bash=>
                "printf 'launch\\n' >> started.txt; while [ ! -f release ]; do sleep 0.05; done; printf 'B_NATIVE_FAILURE\\n'; exit 7",
            crate::lyra::prompt::ShellKind::PowerShell=>
                "Add-Content -LiteralPath started.txt -Value launch -Encoding ascii; while (!(Test-Path release)) { Start-Sleep -Milliseconds 50 }; Write-Output B_NATIVE_FAILURE; exit 7",
        }
    }
    // A handoff means the OS child is registered, not that the shell has
    // reached an instruction that writes an observable effect. Certify this
    // fixture's actual append, when a test needs it, before cancelling or
    // counting independently launched commands. The callback is synchronous:
    // the child writes this latch independently of the Tokio event loop.
    fn launch_marker(root: &Path) -> String {
        match std::fs::read_to_string(root.join("started.txt")) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("cannot read real shell launch marker: {error}"),
        }
    }

    fn wait_for_first_launch(root: &Path) {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let marker = launch_marker(root);
            if marker == "launch\n" || marker == "launch\r\n" {
                return;
            }
            assert!("launch\n".starts_with(&marker) || "launch\r\n".starts_with(&marker),
                "unexpected or duplicate native launch marker: {marker:?}");
            assert!(std::time::Instant::now() < until,
                "real shell never acknowledged its first effect: {marker:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn background_failure(body:&str)->bool{
        serde_json::from_str::<Value>(body).unwrap()["messages"].as_array().unwrap().iter().any(|m|
            m["role"]=="user" && m["content"].to_string().contains("[后台命令交付]")
                && m["content"].to_string().contains("B_NATIVE_FAILURE"))
    }

    #[tokio::test]
    async fn native_multiline_fast_result_advances_model_before_independent_real_bash_fails(){
        let dir=tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"),"A_REAL_INPUT: use a2.txt").unwrap();
        std::fs::write(dir.path().join("a2.txt"),"A2_REAL_OBSERVATION").unwrap();
        let mut s=native_session("http://127.0.0.1:1".into(),dir.path());
        let first=vec![call("a","read",json!({"path":"a.txt"})),
            call("b","bash",json!({"command":gated_failure_command(&s),"timeout":8}))];
        let times=Arc::new(Mutex::new(Vec::new()));let clock=times.clone();
        let mut request=0;
        let (url,bodies)=responding_server(6,move |body|{
            clock.lock().unwrap().push(std::time::Instant::now());
            let n=request;request+=1;
            match n{
                0=>reply(&first),
                1=>reply(&[call("a2","read",json!({"path":"a2.txt"}))]),
                _ if background_failure(body)=>text_reply("A2 已完成；B 实际失败，只处理 B 线，不重做 A。"),
                _=>text_reply("A2 已完成，等待 B 的真实后台回执。"),
            }
        }).await;
        s.model.model.base_url=url.clone();s.summarizer.model.base_url=url;
        let release=dir.path().join("release");
        let mut saw_pending=false;
        let outcome=tokio::time::timeout(Duration::from_secs(18),run_turn(
            &mut s,Some(user_message("两条独立线，先用 A 结果推进；B 失败不能冒充成功。",&[])),
            &mut |e|if let TurnEvent::ToolEnd{id,outcome}=e {
                if id=="b"{
                    saw_pending=outcome["details"]["jobId"].as_u64().is_some() &&
                        outcome["details"]["exitCode"].is_null() &&
                        outcome["content"].to_string().contains("提前让出前台窗口");
                    assert!(!outcome["content"].to_string().contains("B_NATIVE_FAILURE"));
                }
                if id=="a2" && outcome["isError"]==false{
                    assert!(outcome["content"].to_string().contains("A2_REAL_OBSERVATION"));
                    std::fs::write(&release,"external fixture release").unwrap();
                }
            }
        )).await.expect("real native local provider and shell");
        assert!(!outcome.cancelled&&outcome.error.is_none(),"{outcome:?}");
        assert!(saw_pending,"baseline whole-batch wait cannot give an early real job receipt");
        let requests=bodies.lock().unwrap();
        assert!((3..=4).contains(&requests.len()),"no polling request loop: {}",requests.len());
        let next:Value=serde_json::from_str(&requests[1]).unwrap();
        let wire=next["messages"].as_array().unwrap();
        assert_eq!(wire.iter().filter(|r|r["role"]=="tool"&&r["tool_call_id"]=="a").count(),1);
        assert_eq!(wire.iter().filter(|r|r["role"]=="tool"&&r["tool_call_id"]=="b").count(),1);
        assert!(wire.iter().any(|r|r["role"]=="tool"&&r["tool_call_id"]=="a"&&r["content"].to_string().contains("A_REAL_INPUT")));
        assert!(wire.iter().any(|r|r["role"]=="tool"&&r["tool_call_id"]=="b"&&r["content"].to_string().contains("job_id=")));
        assert!(!background_failure(&requests[1]),"A2 decision before B's terminal");
        assert!(requests.iter().skip(2).any(|body|background_failure(body)));
        let h=s.history.items();
        assert_eq!(h.iter().filter(|v|v["role"]=="toolResult"&&v["toolCallId"]=="b").count(),1);
        assert_eq!(h.iter().filter(|v|v["role"]=="user"&&v["content"].to_string().contains("[后台命令交付]")&&v["content"].to_string().contains("B_NATIVE_FAILURE")).count(),1);
        assert_eq!(std::fs::read_to_string(dir.path().join("started.txt")).unwrap().lines().count(),1);
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
        let times=times.lock().unwrap();
        eprintln!("NOVA_MULTILINE real first handoff ms={} posts={}",times[1].duration_since(times[0]).as_millis(),times.len());
    }

    #[tokio::test]
    async fn native_multiline_repeated_pending_command_is_not_launched_by_new_provider_call() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "REAL_INDEPENDENT_READ").unwrap();
        let mut s = native_session("http://127.0.0.1:1".into(), dir.path());
        let command = gated_failure_command(&s);
        let first = vec![
            call("a","read",json!({"path":"a.txt"})),
            call("b","bash",json!({"command":command,"timeout":8})),
        ];
        let mut request = 0usize;
        let (url, bodies) = responding_server(6, move |body| {
            let n = request;
            request += 1;
            match n {
                0 => reply(&first),
                1 => reply(&[call("repeat-b","bash",json!({"command":command,"timeout":8}))]),
                _ if background_failure(body) => text_reply("只交回原命令真实失败；没有重复运行。"),
                _ => text_reply("等待原任务真实结果。"),
            }
        }).await;
        s.model.model.base_url = url.clone();
        s.summarizer.model.base_url = url;
        let release = dir.path().join("release");
        let mut original = None;
        let mut duplicate = false;
        let outcome = tokio::time::timeout(Duration::from_secs(20), run_turn(
            &mut s, Some(user_message("执行两条独立线", &[])), &mut |event| {
                if let TurnEvent::ToolEnd {id,outcome} = event {
                    if id == "b" {
                        original = outcome["details"]["jobId"].as_u64();
                        assert!(original.is_some());
                    }
                    if id == "repeat-b" {
                        assert_eq!(outcome["isError"],true);
                        assert_eq!(outcome["details"]["executed"],false);
                        assert_eq!(outcome["details"]["existingJobId"].as_u64(), original);
                        assert!(outcome["details"]["jobId"].is_null() && outcome["details"]["exitCode"].is_null());
                        assert!(outcome["content"].to_string().contains("本次未执行"));
                        assert!(!release.exists());
                        wait_for_first_launch(dir.path());
                        duplicate = true;
                        std::fs::write(&release,"release only original").unwrap();
                    }
                }
            },
        )).await.unwrap();
        assert!(duplicate && original.is_some() && !outcome.cancelled && outcome.error.is_none(),"{outcome:?}");
        let requests = bodies.lock().unwrap();
        assert!((3..=4).contains(&requests.len()),"no retry/poll loop: {}",requests.len());
        let wire: Value = serde_json::from_str(&requests[1]).unwrap();
        assert!(wire["messages"].as_array().unwrap().iter().any(|r| r["role"]=="tool"&&r["tool_call_id"]=="b"&&r["content"].to_string().contains("job_id=")));
        assert!(!background_failure(&requests[1]));
        assert_eq!(std::fs::read_to_string(dir.path().join("started.txt")).unwrap().lines().count(),1);
        let history = s.history.items();
        assert_eq!(history.iter().filter(|r| r["role"]=="toolResult"&&r["toolCallId"]=="b").count(),1);
        assert_eq!(history.iter().filter(|r| r["role"]=="toolResult"&&r["toolCallId"]=="repeat-b").count(),1);
        assert_eq!(history.iter().filter(|r| r["role"]=="user"&&r["content"].to_string().contains("[后台命令交付]")&&r["content"].to_string().contains("B_NATIVE_FAILURE")).count(),1);
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    }

    #[tokio::test]
    async fn native_multiline_pending_identity_keeps_other_directories_commands_sessions_and_completed_work() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"),"FAST_REAL_READ").unwrap();
        std::fs::write(other.path().join("release"),"independent directory").unwrap();
        let mut s = native_session("http://127.0.0.1:1".into(),dir.path());
        let command = gated_failure_command(&s);
        let calls = vec![call("a","read",json!({"path":"a.txt"})),call("b","bash",json!({"command":command,"timeout":30}))];
        let first = super::super::run_tools(&mut s,&calls,&mut |_|{}).await;
        let id = first[1]["details"]["jobId"].as_u64().unwrap();
        let repeated = |call_id:&str|vec![call(call_id,"bash",json!({"command":command,"timeout":8}))];
        let duplicate = super::super::run_tools(&mut s,&repeated("dup"),&mut |_|{}).await;
        assert_eq!(duplicate[0]["details"]["existingJobId"],id);
        assert_eq!(duplicate[0]["details"]["executed"],false);
        wait_for_first_launch(dir.path());

        // A real different working directory in the same owner session may
        // run the literal command independently; it is not the original job.
        s.cwd = other.path().to_path_buf();
        s.advisor_selected_root = s.cwd.clone();
        let different_dir = super::super::run_tools(&mut s,&repeated("other-dir"),&mut |_|{}).await;
        assert_eq!(different_dir[0]["details"]["exitCode"],7);
        assert_eq!(std::fs::read_to_string(other.path().join("started.txt")).unwrap().lines().count(),1);
        s.cwd = dir.path().to_path_buf();
        s.advisor_selected_root = s.cwd.clone();
        let short_command = match &s.shell.as_ref().unwrap().kind {
            crate::lyra::prompt::ShellKind::Bash => "printf 'DIFFERENT_REAL_COMMAND'",
            crate::lyra::prompt::ShellKind::PowerShell => "Write-Output DIFFERENT_REAL_COMMAND",
        };
        let different_call = super::super::run_tools(&mut s,&[call("other-command","bash",json!({"command":short_command,"timeout":8}))],&mut |_|{}).await;
        assert_eq!(different_call[0]["details"]["exitCode"],0);
        assert!(different_call[0]["content"].to_string().contains("DIFFERENT_REAL_COMMAND"));

        // Same physical directory and literal command in another independently
        // authorized session is not silently deduplicated against this owner.
        let mut s2 = native_session("http://127.0.0.1:1".into(),dir.path());
        let other_session_calls = repeated("other-session");
        let mut sink = |_|{};
        let (different_session,()) = tokio::time::timeout(Duration::from_secs(10),async {
            tokio::join!(
                super::super::run_tools(&mut s2,&other_session_calls,&mut sink),
                async {
                    let until = tokio::time::Instant::now()+Duration::from_secs(5);
                    loop {
                        if std::fs::read_to_string(dir.path().join("started.txt")).unwrap().lines().count() == 2 { break; }
                        assert!(tokio::time::Instant::now()<until,"different session was incorrectly suppressed");
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    std::fs::write(dir.path().join("release"),"release both authorized jobs").unwrap();
                }
            )
        }).await.unwrap();
        assert_eq!(different_session[0]["details"]["exitCode"],7);
        let terminal = tokio::time::timeout(Duration::from_secs(4),crate::lyra::tools::await_pending_bash(&s.session_id,None,None,None)).await.unwrap().unwrap();
        assert!(terminal.contains("exit=7"));
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
        let after_terminal = super::super::run_tools(&mut s,&repeated("after-terminal"),&mut |_|{}).await;
        assert_eq!(after_terminal[0]["details"]["exitCode"],7);
        assert_eq!(std::fs::read_to_string(dir.path().join("started.txt")).unwrap().lines().count(),3);
    }

    #[tokio::test]
    async fn native_multiline_short_batch_preserves_two_provider_requests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "SHORT_READ_REAL").unwrap();
        let mut s = native_session("http://127.0.0.1:1".into(), dir.path());
        let command = match &s.shell.as_ref().unwrap().kind {
            crate::lyra::prompt::ShellKind::Bash => "printf 'SHORT_BASH_REAL'",
            crate::lyra::prompt::ShellKind::PowerShell => "Write-Output SHORT_BASH_REAL",
        };
        let calls = vec![
            call("a", "read", json!({"path":"a.txt"})),
            call("b", "bash", json!({"command":command,"timeout":8})),
        ];
        let mut first = Some(calls);
        let (url, bodies) = responding_server(3, move |_| {
            if let Some(calls) = first.take() {
                reply(&calls)
            } else {
                text_reply("两个短工具都已交回。")
            }
        }).await;
        s.model.model.base_url = url.clone();
        s.summarizer.model.base_url = url;
        let out = tokio::time::timeout(Duration::from_secs(15), run_turn(
            &mut s, Some(user_message("读取和执行一次短命令", &[])), &mut |_| {},
        )).await.unwrap();
        assert!(out.error.is_none() && !out.cancelled, "{out:?}");
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 2, "ordinary short work needs no extra model turn");
        let wire: Value = serde_json::from_str(&requests[1]).unwrap();
        let messages = wire["messages"].as_array().unwrap();
        assert!(messages.iter().any(|r| r["role"] == "tool" && r["tool_call_id"] == "a" && r["content"].to_string().contains("SHORT_READ_REAL")));
        assert!(messages.iter().any(|r| r["role"] == "tool" && r["tool_call_id"] == "b" && r["content"].to_string().contains("SHORT_BASH_REAL")));
        assert!(s.history.items().iter().any(|r| r["role"] == "toolResult" && r["toolCallId"] == "b" && r["details"]["exitCode"] == 0 && r["details"]["jobId"].is_null()));
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    }

    #[derive(Clone, Copy, Debug)]
    enum CancelAt {
        ObservedLaunch,
        Handoff,
        BeforeMarkerGate,
    }

    async fn cancel_handed_off_case(at: CancelAt) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "REAL_INDEPENDENT_READ").unwrap();
        let mut s = native_session("http://127.0.0.1:1".into(), dir.path());
        let command = gated_failure_command(&s);
        let command = if matches!(at, CancelAt::BeforeMarkerGate) {
            // Deterministically keep the shell from writing even its first
            // effect until the test grants it permission. No clock guess.
            let gate = match &s.shell.as_ref().unwrap().kind {
                crate::lyra::prompt::ShellKind::Bash =>
                    "while [ ! -f allow-start ]; do sleep 0.05; done; ",
                crate::lyra::prompt::ShellKind::PowerShell =>
                    "while (!(Test-Path allow-start)) { Start-Sleep -Milliseconds 50 }; ",
            };
            format!("{gate}{command}")
        } else {
            command.to_owned()
        };
        let calls = vec![
            call("a", "read", json!({"path":"a.txt"})),
            call("b", "bash", json!({"command":command,"timeout":8})),
        ];
        let mut first = Some(calls);
        let (url, bodies) = responding_server(3, move |_| {
            if let Some(calls) = first.take() { reply(&calls) }
            else { text_reply("已收到后台的待完成回执。") }
        }).await;
        s.model.model.base_url = url.clone();
        s.summarizer.model.base_url = url;
        let cancelled = s.cancelled.clone();
        let session_id = s.session_id.clone();
        let mut handed_off = None;
        let mut starts = 0;
        let outcome = tokio::time::timeout(Duration::from_secs(15), run_turn(
            &mut s, Some(user_message("执行两条线", &[])), &mut |e| {
                match e {
                    TurnEvent::ToolStart { id, .. } if id == "b" => starts += 1,
                    TurnEvent::ToolEnd { id, outcome } if id == "b" => {
                        let job = outcome["details"]["jobId"].as_u64().expect("real handoff");
                        assert_eq!(outcome["isError"], false);
                        assert!(outcome["details"]["exitCode"].is_null());
                        assert_eq!(crate::lyra::tools::pending_bash_all(&session_id), vec![job]);
                        assert!(handed_off.replace(job).is_none(), "duplicate handoff");
                        match at {
                            CancelAt::ObservedLaunch => wait_for_first_launch(dir.path()),
                            CancelAt::BeforeMarkerGate => {
                                assert!(!dir.path().join("started.txt").exists());
                            }
                            CancelAt::Handoff => {}, // No assumption about shell startup.
                        }
                        cancelled.store(true, Ordering::SeqCst);
                    }
                    _ => {}
                }
            },
        )).await.unwrap();
        let job = handed_off.expect("one real registered child");
        assert_eq!(starts, 1, "the native turn must not replay the Bash call");
        assert!(outcome.cancelled, "{outcome:?}");
        // Same existing cancellation/cleanup boundary used by the next native turn.
        tokio::time::timeout(Duration::from_secs(15),
            crate::lyra::tools::await_stopped_bash(&s.session_id)
        ).await.expect("native stop must settle");
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
        assert!(!crate::lyra::tools::unsettled_detached_bash(&s.session_id));
        assert!(crate::lyra::tools::take_finished_bash(&s.session_id).await.is_none());

        // Inspect the exact registered job once, through the real native tool,
        // after settlement. This is fixture-only inspection, never a model
        // poll or a manufactured exit code.
        let terminal = crate::lyra::tools::execute(
            dir.path(), "bash_poll", &json!({"job_id":job}),
            s.shell.as_ref(), None, "cancel-terminal-witness", None, &s.session_id, None,
        ).await;
        assert!(terminal.is_error);
        assert!(terminal.details.as_ref().map_or(true, |d| d["exitCode"].is_null() && d["jobId"].is_null()));
        let text = crate::lyra::history::text_content(&json!(terminal.content));
        assert!(text.contains("命令已被取消，已终止"), "actual cancelled receipt required: {text}");
        assert!(!text.contains("B_NATIVE_FAILURE"));

        let marker = launch_marker(dir.path());
        match at {
            CancelAt::ObservedLaunch => assert!(marker == "launch\n" || marker == "launch\r\n",
                "one physically witnessed launch, no replay: {marker:?}"),
            CancelAt::BeforeMarkerGate => assert!(!dir.path().join("started.txt").exists(),
                "no effect before the unopened start gate"),
            CancelAt::Handoff => {
                // Zero complete effects, one complete effect, or an append
                // interrupted mid-write are legitimate; a second is not.
                // Never infer success from the handoff or a partial marker.
                assert!("launch\n".starts_with(&marker) || "launch\r\n".starts_with(&marker),
                    "unexpected or duplicate native launch marker: {marker:?}");
            }
        }
        std::fs::write(dir.path().join("allow-start"), "too late").unwrap();
        std::fs::write(dir.path().join("release"), "too late").unwrap();
        assert_eq!(launch_marker(dir.path()), marker, "stopped job must not resume");
        assert!(s.history.items().iter().all(|r| !(r["role"] == "user" &&
            r["content"].to_string().contains("[后台命令交付]"))));
        // Cancellation before the model gets a new decision does not poll it.
        assert_eq!(bodies.lock().unwrap().len(), 1);
        eprintln!("NOVA_MULTILINE_CANCEL {at:?} job={job} starts={starts} marker={marker:?} cancelled=true posts=1");
    }

    #[tokio::test]
    async fn native_multiline_cancel_handed_off_job_never_replays_or_misreports_exit() {
        cancel_handed_off_case(CancelAt::ObservedLaunch).await;
    }

    #[tokio::test]
    async fn native_multiline_cancel_handed_off_job_without_assuming_launch() {
        cancel_handed_off_case(CancelAt::Handoff).await;
    }

    #[tokio::test]
    async fn native_multiline_cancel_handed_off_job_before_marker_gate() {
        cancel_handed_off_case(CancelAt::BeforeMarkerGate).await;
    }

    #[tokio::test]
    async fn native_multiline_declared_dependency_keeps_terminal_and_blocks_only_failed_branch(){
        let dir=tempfile::tempdir().unwrap();
        for (p,v) in [("a.txt","A source"),("a2.txt","A2 independent"),("b2.txt","B2 must not be read")]{std::fs::write(dir.path().join(p),v).unwrap();}
        let mut s=native_session("http://127.0.0.1:1".into(),dir.path());
        let calls=vec![call("a","read",json!({"path":"a.txt"})),
            call("b","bash",json!({"command":gated_failure_command(&s),"timeout":8})),
            call("a2","read",json!({"path":"a2.txt","_after":[1]})),
            call("b2","read",json!({"path":"b2.txt","_after":[2]}))];
        let release=dir.path().join("release");let mut ends=Vec::new();
        let results=tokio::time::timeout(Duration::from_secs(12),super::super::run_tools(&mut s,&calls,&mut |e|{
            if let TurnEvent::ToolEnd{id,outcome}=e{
                ends.push(id.clone());
                if id=="a2"&&outcome["isError"]==false{std::fs::write(&release,"release").unwrap();}
            }
        })).await.expect("native DAG and terminal");
        assert_eq!(results.iter().map(|r|r["toolCallId"].as_str().unwrap()).collect::<Vec<_>>(),["a","b","a2","b2"]);
        assert_eq!(results[0]["isError"],false);assert_eq!(results[2]["isError"],false);
        assert_eq!(results[1]["details"]["exitCode"],7);
        assert!(results[1]["details"]["jobId"].is_null());
        assert_eq!(results[3]["isError"],true);
        assert!(!results[3]["content"].to_string().contains("B2 must not be read"));
        assert!(ends.iter().position(|v|v=="a2").unwrap()<ends.iter().position(|v|v=="b").unwrap());
        assert!(crate::lyra::tools::pending_bash(&s.session_id).is_none());
    }

    #[tokio::test]
    async fn native_multiline_same_file_orders_without_inventing_success_dependency(){
        let dir=tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("same.txt"),"original").unwrap();
        let mut s=native_session("http://127.0.0.1:1".into(),dir.path());
        let calls=vec![call("first","edit",json!({"path":"same.txt","edits":[{"oldText":"never exists","newText":"bad"}]})),
            call("second","write",json!({"path":"same.txt","content":"actual independent replacement"})),
            call("read","read",json!({"path":"same.txt","_after":[2]}))];
        let mut order=Vec::new();
        let got=super::super::run_tools(&mut s,&calls,&mut |e|if let TurnEvent::ToolEnd{id,..}=e{order.push(id);}).await;
        assert_eq!(got[0]["isError"],true);
        assert_eq!(got[1]["isError"],false,"resource order is not success dependency");
        assert!(got[2]["content"].to_string().contains("actual independent replacement"));
        assert_eq!(std::fs::read_to_string(dir.path().join("same.txt")).unwrap(),"actual independent replacement");
        assert_eq!(order,["first","second","read"]);
    }

    #[tokio::test]
    async fn native_multiline_explicit_readonly_mcp_timeout_does_not_bar_native_read(){
        let dir=tempfile::tempdir().unwrap();let script=dir.path().join("mock.mjs");let trace=dir.path().join("trace.jsonl");
        std::fs::write(&script,include_str!("../mcp/mock.mjs")).unwrap();
        std::fs::write(dir.path().join("local.txt"),"LOCAL_READ_SURVIVES").unwrap();
        let mut s=native_session("http://127.0.0.1:1".into(),dir.path());
        let config=crate::lyra::mcp::config_from_root(&json!({"mcpServers":{"test":{
            "enabled":true,"command":"node","args":[script,"hang",trace],
            "startup_timeout_ms":3000,"request_timeout_ms":1500,"readOnlyTools":["lookup"]
        }}})).unwrap();
        s.mcp_config=config.clone();
        s.mcp=tokio::sync::Mutex::new(crate::lyra::mcp::McpSession::new(config,s.cwd.clone(),false).unwrap());
        s.tools.push(crate::lyra::mcp::tool());
        let prepared=s.mcp.get_mut().execute(json!({"op":"describe","server":"test","tool":"lookup"}),&s.cancelled,|out|out).await;
        assert!(!prepared.is_error,"fixture real tool disclosure");
        let calls=vec![call("remote","mcp",json!({"op":"call","server":"test","tool":"lookup","arguments":{}})),
            call("local","read",json!({"path":"local.txt"}))];let mut order=Vec::new();
        let got=tokio::time::timeout(Duration::from_secs(8),super::super::run_tools(&mut s,&calls,&mut |e|{
            if let TurnEvent::ToolEnd{id,..}=e{order.push(id);}
        })).await.expect("MCP real bounded timeout");
        assert_eq!(got[0]["isError"],true);
        assert_eq!(got[1]["isError"],false);
        assert!(got[1]["content"].to_string().contains("LOCAL_READ_SURVIVES"));
        assert_eq!(order,["local","remote"],"baseline MCP barrier delayed unrelated native read");
        let events=std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
        assert_eq!(events.lines().filter(|line|serde_json::from_str::<Value>(line).unwrap()["method"]=="tools/call").count(),1);
    }
}
