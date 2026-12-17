//! Flow dispatches native requests, packed calls and scripts. The model can
//! use the original tool schemas without entering the legacy scheduler.
use super::*;
use super::super::{append_table_guidance, call_tool, execute_checked, note_project_hit};
use futures_util::future::join_all;

fn start(call: &Call, on_event: Sink<'_>) {
    on_event(TurnEvent::ToolStart {
        id: call.0.clone(), name: call.1.clone(), args: call.2.clone(),
    });
}

fn complete(
    s: &Session, call: &Call, mut outcome: ToolOutcome, on_event: Sink<'_>,
) -> Value {
    let (id, name, args) = call;
    if name == "browser_eval" && outcome.is_error
        && outcome.content.iter().any(|p| p["text"].as_str().is_some_and(|v| v.contains("Illegal return statement")))
    {
        outcome.content.push(json!({"type":"text","text":"[Flow] 顶层不能使用 return。请直接提交表达式，或用立即执行的函数包裹多条语句。"}));
    }
    append_table_guidance(s, name, &mut outcome);
    note_project_hit(s, name, args, &outcome);
    finish(id, name, outcome, on_event)
}

// A model turn may include many independent requests. Only checked
// observations can overlap. Unrecognized shell programs remain barriers.
fn concurrent(s: &Session, call: &Call) -> bool {
    let search = call.1 == "bash" && !s.read_only && s.shell.as_ref().is_some_and(|shell|
        search::independent(&call.2,shell.kind == crate::lyra::prompt::ShellKind::PowerShell));
    (search || matches!(call.1.as_str(), "read" | "polaris" | "context_budget" | "list_windows")
        || (super::super::is_speculative_readonly(&call.1,&call.2)
            && call.2.get("focusWindow").is_none_or(|v| v == false)))
        && tools::detect_high_risk_action(&call.1, &call.2).is_none()
}

// Serial queries still go through execute_checked. They do not need a
// successful peer to run, but never release a later mutation past a failure.
fn serial_query(s: &Session, call: &Call) -> bool {
    call.1 == "bash" && !s.read_only && s.max_tool_rounds.is_none()
        && s.shell.as_ref().is_some_and(|shell| search::observation(
            &call.2, shell.kind == crate::lyra::prompt::ShellKind::PowerShell, &s.cwd))
        && tools::detect_high_risk_action(&call.1, &call.2).is_none()
}

// Extend only a default, blocking advisor call with nothing queued behind it.
// The native delegate owns completion, progress and cancellation. Never issue
// another run, manufacture a status response or modify the model's history.
const FOREGROUND_WAIT_SEC: u64 = 240;

fn wait_for_advisor(call: &Call, last: bool, bounded: bool) -> bool {
    let (_, name, args) = call;
    last && !bounded && name == crate::automation_mcp::DELEGATE_TOOL_NAME
        && args["action"] == "run"
        && matches!(args["worker"].as_str(), Some("planner" | "verifier"))
        && args.get("wait_sec").is_none()
        && args.get("background").is_none_or(|v| v == false)
        && args.get("notify_on_complete").is_none_or(|v| v == false)
}

// An unresolved command is not a failure. If another non-observation
// follows, use the script engine's existing await-exit path for this leaf.
// Standalone, independent and explicitly detached calls retain their policy.
fn chain_exit(s: &Session, call: &Call, tail: &[Call]) -> bool {
    call.1 == "bash" && call.2.get("detach").is_none_or(|d| d == false)
        && tail.iter().any(|next| !concurrent(s,next))
}

// Yield to the existing host waiter only for an otherwise finished command
// batch. Do not hold up independent jobs or infer success from a job id.
fn tail_job(calls: &[Call], results: &[Value]) -> Option<u64> {
    if calls.len() < 2 || calls.len() != results.len() { return None; }
    // The final *command* can be followed by independent reads. A barrier,
    // a failed sibling or any other outstanding job rules out this join.
    let last = calls.iter().rposition(|c| c.1 == "bash")?;
    for (i, ((_, name, args), result)) in calls.iter().zip(results).enumerate() {
        match name.as_str() {
            "read" if args["path"].is_string() && tool_succeeded(name, result) => (),
            "bash" if args.get("detach").is_none_or(|d| d == false)
                && (i == last || tool_succeeded(name, result)) => (),
            _ => return None,
        }
    }
    let job = &results[last];
    if job["isError"] != false || !job["details"]["exitCode"].is_null() { return None; }
    job["details"]["jobId"].as_u64()
}

pub(in crate::lyra::turn) fn await_chain_tail(s: &Session, calls: &[Call], results: &[Value]) -> bool {
    let Some(id) = tail_job(calls,results) else { return false };
    if s.max_tool_rounds.is_some() || s.cancelled.load(Ordering::SeqCst)
        || !s.steer.lock().unwrap().is_empty()
        || s.agents.as_ref().is_some_and(|a| a.has_pending() || a.has_ready())
        || tools::pending_bash_all(&s.session_id) != [id]
    { return false; }
    monitor::metric("flow_wait_tail",json!({"calls":calls.len()}));
    true
}

// Bind a command script to an ordered, preflighted batch. Only slot numbers
// and exit classifications enter QuickJS. Never pass command text to eval.
const CHAIN: &str = r#"
for (let i=0; i<item; ++i) {
  const r=await call('slot',{index:i,wait:i+1<item});
  if (!r.ok || r.exit!==0) return {stop:i};
}
return {complete:true};"#;

fn use_chain(s:&Session, calls:&[Call]) -> bool {
    calls.len()>1 && !s.read_only && s.max_tool_rounds.is_none()
        && calls.iter().all(|c| c.1=="bash" && !concurrent(s,c) && !serial_query(s,c)
            && c.2.get("detach").is_none_or(|d|d==false))
}

async fn run_chain(s:&mut Session, calls:&[Call], on_event:Sink<'_>,
    pause:&mut Option<HighRiskAction>) -> Vec<Value>
{
    let mut vm = None;
    let mut frame = json!({"code":CHAIN,"items":[calls.len()]});
    let mut results = Vec::with_capacity(calls.len());
    let mut stopped = false;
    loop {
        if s.cancelled.load(Ordering::SeqCst) || !s.steer.lock().unwrap().is_empty() || pause.is_some() {
            stopped=true; break;
        }
        let Ok(out) = engine::Engine::step(&mut vm,frame,s.cancelled.clone()).await else {
            stopped=true; break;
        };
        let i = results.len();
        if out.get("results").is_some() { break; }
        let request = &out["requests"][0];
        let wait = i+1<calls.len();
        if i>=calls.len() || (i>0 && !tool_succeeded("bash",&results[i-1]))
            || out["requests"].as_array().map(Vec::len)!=Some(1)
            || request["name"]!="slot" || request["args"]!=json!({"index":i,"wait":wait})
            || !request["id"].is_u64() || !s.steer.lock().unwrap().is_empty()
            || s.cancelled.load(Ordering::SeqCst) {
            stopped=true; break;
        }
        if i==0 { monitor::metric("flow_script",json!({"source":"chain","steps":calls.len()})); }
        let call=&calls[i];
        start(call,on_event);
        let execute=Box::pin(execute_checked(s,call,call.2.clone(),false,pause,on_event));
        let outcome=if wait { tools::FLOW_WAIT_FOR_EXIT.scope((),execute).await } else { execute.await };
        let result=complete(s,call,outcome,on_event);
        let ok=tool_succeeded(&call.1,&result);
        frame=json!({"results":[{"id":request["id"],"value":{"ok":ok,"exit":result["details"]["exitCode"]}}]});
        if ok && wait { monitor::metric("flow_chain",json!({"exitCode":0})); }
        results.push(result);
    }
    // Never retry a partially executed batch, even on VM failure.
    for call in &calls[results.len()..] {
        let (reason,message)=barrier(&results,stopped);
        start(call,on_event);
        let mut skipped=text_outcome(message,true);
        skipped.details=Some(json!({"flowSkipped":true,"flowReason":reason}));
        results.push(complete(s,call,skipped,on_event));
    }
    results
}

fn barrier(previous: &[Value], stopped: bool) -> (&'static str, &'static str) {
    if stopped { return ("interrupted","任务中断，本项未执行"); }
    if previous.iter().any(|v| v["details"]["jobId"].is_u64() && v["details"]["exitCode"].is_null()) {
        return ("pending","前序命令已转后台，尚无退出状态，本项未执行");
    }
    ("failed","前序步骤失败，本项未执行")
}

pub(super) async fn batch(
    s: &mut Session, calls: &[Call], on_event: Sink<'_>, pause: &mut Option<HighRiskAction>,
) -> Vec<Value> {
    let mut results = Vec::with_capacity(calls.len());
    let mut stopped = false;
    let mut failed = false;
    while results.len() < calls.len() {
        let pending = &calls[results.len()..];
        let call = &pending[0];
        stopped |= s.cancelled.load(Ordering::SeqCst) || !s.steer.lock().unwrap().is_empty();
        let isolated = failed && !stopped && !concurrent(s,call) && serial_query(s,call)
            && !results.iter().any(|v: &Value| v["details"]["jobId"].is_u64() && v["details"]["exitCode"].is_null());
        if stopped || (failed && !concurrent(s,call) && !isolated) {
            start(call, on_event);
            let (reason,message) = barrier(&results,stopped);
            let mut skipped = text_outcome(message, true);
            skipped.details = Some(json!({"flowSkipped":true,"flowReason":reason}));
            results.push(complete(s, call, skipped, on_event));
            continue;
        }
        let n = pending.iter().take(super::super::MAX_CONCURRENT_TOOLS)
            .take_while(|c| concurrent(s,c)).count();
        if n >= 2 {
            let group = &pending[..n];
            for item in group { start(item, on_event); }
            on_event(TurnEvent::ToolParallel { ids: group.iter().map(|c| c.0.clone()).collect() });
            let shared: &Session = s;
            let wait = group.iter().any(|item|chain_exit(shared,item,&pending[n..]));
            let execute = join_all(group.iter().map(|(id, name, args)|
                call_tool(shared, id, name, args, None, &[])));
            let outputs = if wait {
                tools::FLOW_WAIT_FOR_EXIT.scope((),execute).await
            } else { execute.await };
            for (item, mut out) in group.iter().zip(outputs) {
                if item.1 == "polaris" { learn::source::enrich(shared,&item.2,&mut out).await; }
                let result = complete(shared, item, out, on_event);
                failed |= !tool_succeeded(&item.1, &result);
                results.push(result);
            }
        } else {
            start(call, on_event);
            let mut effective = call.2.clone();
            if wait_for_advisor(call, pending.len() == 1, s.max_tool_rounds.is_some()) {
                effective["wait_sec"] = json!(FOREGROUND_WAIT_SEC);
                monitor::metric("flow_foreground", json!({
                    "worker":effective["worker"], "waitSec":FOREGROUND_WAIT_SEC
                }));
            }
            let wait = chain_exit(s,call,&pending[1..]);
            let execute = Box::pin(execute_checked(s, call, effective, calls.len() == 1, pause, on_event));
            let mut out = if wait {
                tools::FLOW_WAIT_FOR_EXIT.scope((),execute).await
            } else {
                execute.await
            };
            if call.1 == "polaris" { learn::source::enrich(s,&call.2,&mut out).await; }
            let result = complete(s, call, out, on_event);
            if isolated && result["details"]["exitCode"].is_number() {
                monitor::metric("flow_isolated",json!({"tool":"bash"}));
            }
            if wait && tool_succeeded(&call.1,&result) {
                monitor::metric("flow_chain", json!({"exitCode":0}));
            }
            stopped |= pause.is_some() || desktop_taken_over(&result);
            failed |= !tool_succeeded(&call.1, &result);
            results.push(result);
        }
    }
    results
}

const MAX_BATCH: usize = 32;

enum Request {
    Script,
    Describe(Value),
    Native(Vec<Call>),
    Packed(Vec<Call>),
}

impl State {
    // Preflight the entire batch before touching a file, requesting approval,
    // or starting a process. A malformed sibling cannot cause a partial write.
    fn parse(&self, s: &Session, calls: &[Call]) -> Result<Request, String> {
        if calls.is_empty() || calls.len() > MAX_BATCH { return Err("一轮支持 1 到 32 项".into()); }
        if calls.len() == 1 { return self.one(s, &calls[0]); }
        if s.max_tool_rounds.is_some() { return Err("受限任务每轮只允许一个请求".into()); }
        let mut ids = BTreeSet::new();
        let mut batch = Vec::with_capacity(calls.len());
        for call in calls {
            if !ids.insert(&call.0) { return Err("本轮工具 ID 重复，未执行".into()); }
            let Request::Native(mut leaf) = self.one(s, call)? else {
                return Err("独立工具可合批，脚本和恢复须单独提交".into());
            };
            if matches!(leaf[0].1.as_str(), "change_working_directory" | "compress" | "decompress"
                | "wait_agent" | "interrupt_agent" | crate::lyra::scene::TOOL) {
                return Err("此能力须单独提交，本批未执行".into());
            }
            batch.append(&mut leaf);
        }
        Ok(Request::Native(batch))
    }

    fn one(&self, s: &Session, (id, name, args): &Call) -> Result<Request, String> {
        if !enabled(&s.tools) { return Err("Flow 调度未开启".into()); }
        if name != "flow" {
            if !s.tools.iter().any(|t| t.name == name.as_str()) {
                return Err(format!("当前会话未授权工具 {name}"));
            }
            if self.active.is_some() { return Err("已有 Flow 等待判断，请先 resume 或 cancel".into()); }
            if !args.as_object().is_some_and(|obj| obj.keys().all(|key| !key.starts_with('_'))) {
                return Err("原生调用只接受工具参数，不接受调度或审批字段".into());
            }
            return Ok(Request::Native(vec![(id.clone(),name.clone(),args.clone())]));
        }
        let object = args.as_object().ok_or("Flow 参数必须是对象")?;
        if object.keys().any(|k| k.starts_with('_')) {
            return Err("Flow 不接受旧版调度参数".into());
        }
        let action = args["action"].as_str();
        if action == Some("batch") {
            let items = args["calls"].as_array().ok_or("batch 需要 calls 数组")?;
            if s.max_tool_rounds.is_some() || self.active.is_some()
                || object.len() != 2 || !(1..=MAX_BATCH).contains(&items.len())
            { return Err("当前状态或参数不支持 batch".into()); }
            let mut batch = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if !item.as_object().is_some_and(|o| o.len() == 2) || !item["args"].is_object()
                    || !matches!(item["tool"].as_str(), Some("read" | "bash"))
                { return Err("calls 每项只接收 tool=read/bash 和 args 对象".into()); }
                let mut params = item.clone();
                params["action"] = json!("call");
                let leaf = (format!("{id}-batch-{i}"), "flow".into(), params);
                let Request::Native(mut parsed) = self.one(s, &leaf)? else { unreachable!() };
                batch.append(&mut parsed);
            }
            return Ok(Request::Packed(batch));
        }
        if object.contains_key("calls") { return Err("calls 仅供 batch 使用".into()); }
        if !matches!(action, Some("call" | "describe")) {
            if args.get("tool").is_some() || args.get("args").is_some() {
                return Err("单步调用需要 action=call，不能混用脚本参数".into());
            }
            return Ok(Request::Script);
        }
        if object.keys().any(|k| !matches!(k.as_str(), "action" | "tool" | "args")) {
            return Err("call / describe 不可与脚本、恢复或授权参数混用".into());
        }
        let name = args["tool"].as_str().ok_or("请通过 tool 指定能力名")?;
        let tool = s.tools.iter().find(|t| t.name == name && name != "flow")
            .ok_or_else(|| format!("当前会话未授权工具 {name}"))?;
        if action == Some("describe") {
            return Ok(Request::Describe(json!({
                "tool":name, "description":tool.description, "parameters":tool.parameters
            })));
        }
        if self.active.is_some() {
            return Err("已有 Flow 等待判断，请先 resume 或 cancel".into());
        }
        let params = args.get("args").cloned().unwrap_or_else(|| json!({}));
        if !params.is_object() || params.as_object().unwrap().keys().any(|k| k.starts_with('_')) {
            return Err("args 必须是原生参数对象，不接受调度或审批字段".into());
        }
        Ok(Request::Native(vec![(id.clone(), name.to_owned(), params)]))
    }

    pub(in crate::lyra::turn) async fn dispatch(
        &mut self, s: &mut Session, calls: &mut [Call], on_event: Sink<'_>,
    ) -> (Vec<Value>, Option<HighRiskAction>) {
        let mut pause = None;
        let parsed = self.parse(s, calls);
        // Preserve the model's outer call in history. Downstream accounting,
        // visual evidence, cwd updates and idle detection use the leaf name.
        if let Ok(Request::Native(leaves) | Request::Packed(leaves)) = &parsed {
            let packed = matches!(&parsed, Ok(Request::Packed(_)));
            if packed { start(&calls[0], on_event); } else { calls.clone_from_slice(leaves); }
            let mut results = if s.max_tool_rounds.is_some() {
                batch(s,leaves,on_event,&mut pause).await
            } else if use_chain(s,leaves) {
                powershell::CAPTURE.scope(Some(false),run_chain(s,leaves,on_event,&mut pause)).await
            } else {
                let grace = leaves.len()==1 && leaves[0].1=="bash"
                    && !s.agents.as_ref().is_some_and(|a|a.has_ready() || a.has_pending())
                    && tools::pending_bash(&s.session_id).is_none();
                powershell::CAPTURE.scope(Some(grace),batch(s,leaves,on_event,&mut pause)).await
            };
            if s.max_tool_rounds.is_none() {
                monitor::metric("flow_dispatch",
                    json!({"calls":leaves.len(),"packed":packed,"prefetch":leaves.iter().all(|c|c.0.starts_with("learn_"))}));
            }
            self.observe_batch(s, leaves, &results);
            if pause.is_none() {
                self.progress.record(s, leaves, &mut results);
            }
            if !packed {
                // Follow a configured planner contract early. Do not create a
                // delegation, alter permissions or inject the hint on replay.
                self.planner_seen |= leaves.iter().any(|(_,name,args)|
                    name == "nova_delegate" && args["worker"] == "planner");
                if !self.planner_seen && pause.is_none() && s.max_tool_rounds.is_none()
                    && s.dynamic_prompt.contains("worker=\"planner\"")
                    && s.tools.iter().any(|t| t.name == "nova_delegate")
                    && leaves.iter().all(|c|!c.0.starts_with("learn_"))
                    && leaves.iter().zip(&results).any(|(c,r)|tool_succeeded(&c.1,r))
                {
                    self.planner_seen = true;
                    if let Some(parts) = results.last_mut().and_then(|r| r["content"].as_array_mut()) {
                        parts.push(json!({"type":"text","text":"[Flow] 本会话已配置规划器。下一轮可把目标、已有证据和未决问题一起交给 planner，独立检索同轮提交。不要等完整探索后才规划。"}));
                    }
                }
                // Remind a serial model once. Never guess parameters or run a
                // prospective action that the model hasn't actually requested.
                if leaves.len() == 1 && !leaves[0].0.starts_with("learn_") && s.max_tool_rounds.is_none() {
                    self.single_calls += 1;
                    if self.single_calls == 2 && pause.is_none() {
                        if let Some(parts) = results[0]["content"].as_array_mut() {
                            parts.push(json!({"type":"text","text":"[Flow] 证据充分即可回答。仍有多个独立步骤时，请在下轮一次发出所有参数已知的工具调用；需根据结果分支的步骤可用 run。"}));
                        }
                    }
                } else if leaves.len() > 1 && self.single_calls < 2 { self.single_calls = 0; }
                return (results, pause);
            }
            let rows: Vec<_> = leaves.iter().zip(&results).enumerate().map(|(index, (leaf, result))| {
                json!({"index":index, "tool":leaf.1, "ok":tool_succeeded(&leaf.1, result),
                    "text":text_content(&result["content"]), "details":result["details"]})
            }).collect();
            let failed = rows.iter().filter(|v| v["ok"] != true).count();
            let mut outcome = text_outcome(json!({"results":rows}).to_string(), failed > 0);
            outcome.details = Some(json!({"calls":leaves.len(),"failedCalls":failed}));
            let id = &calls[0].0;
            let out = tools::govern(outcome, "flow", id, s.archive_dir.as_deref());
            return (vec![finish(id, "flow", out, on_event)], pause);
        }
        let mut results = Vec::with_capacity(calls.len());
        for call in calls.iter() {
            start(call, on_event);
            let (id, name, args) = call;
            let outcome = match &parsed {
                Err(error) => text_outcome(error.clone(), true),
                Ok(Request::Describe(info)) => text_outcome(info.to_string(), false),
                Ok(Request::Script) => self.execute(s, id, args, on_event, &mut pause).await
                    .unwrap_or_else(|e| text_outcome(format!("{e}。请核对已执行步骤，不要重放成功操作。"), true)),
                Ok(Request::Native(_) | Request::Packed(_)) => unreachable!(),
            };
            if self.active.is_none() {
                if let Some(lesson) = &mut self.lesson {
                    if outcome.is_error { lesson.failed(); }
                    lesson.settled(s).await;
                }
            }
            let outcome = tools::govern(outcome, name, id, s.archive_dir.as_deref());
            results.push(finish(id, name, outcome, on_event));
        }
        (results, pause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_only_a_pending_tail_after_real_foreground_success() {
        let a: Call = ("a".into(),"bash".into(),json!({"command":"test"}));
        let b: Call = ("b".into(),"bash".into(),json!({"command":"finish"}));
        let done = json!({"isError":false,"details":{"exitCode":0}});
        let job = json!({"isError":false,"details":{"jobId":7}});
        let mut calls = vec![a,b];
        let results = vec![done.clone(),job.clone()];
        assert_eq!(tail_job(&calls,&results),Some(7));
        assert_eq!(tail_job(&calls[1..],&results[1..]),None);
        assert_eq!(tail_job(&calls,&[job.clone(),job.clone()]),None);
        assert_eq!(tail_job(&calls,&[done.clone(),done]),None);
        assert_eq!(tail_job(&calls,&[json!({"isError":true}),job]),None);
        calls[1].2["detach"] = json!(true);
        assert_eq!(tail_job(&calls,&results),None);
        calls[1].2["detach"] = json!(false);
        calls[0].1 = "read".into();
        assert_eq!(tail_job(&calls,&results),None);
        let read: Call = ("r".into(),"read".into(),json!({"path":"notes.txt"}));
        let ok = json!({"isError":false});
        let mut mixed = [calls[1].clone(), read.clone()];
        let pair = [results[1].clone(), ok.clone()];
        assert_eq!(tail_job(&mixed,&pair),Some(7));
        assert_eq!(tail_job(&mixed,&[pair[0].clone(),json!({"isError":true})]),None);
        mixed[0].2["detach"] = json!(true);
        assert_eq!(tail_job(&mixed,&pair),None);
        assert_eq!(tail_job(&[read, calls[1].clone()],&[ok,pair[0].clone()]),Some(7));
    }

    #[test]
    fn only_implicit_foreground_advisors_at_end_of_batch_wait_longer() {
        for worker in ["planner","verifier"] {
            let call: Call = ("id".into(), crate::automation_mcp::DELEGATE_TOOL_NAME.into(),
                json!({"action":"run","worker":worker,"prompt":"review"}));
            assert!(wait_for_advisor(&call,true,false));
            assert!(!wait_for_advisor(&call,false,false));
            assert!(!wait_for_advisor(&call,true,true));
            for (key,value) in [
                ("wait_sec",json!(0)), ("wait_sec",json!(15)), ("wait_sec",json!(600)),
                ("background",json!(true)), ("notify_on_complete",json!(true)),
                ("worker",json!("other")), ("action",json!("status")),
            ] {
                let mut other = call.clone();
                other.2[key] = value;
                assert!(!wait_for_advisor(&other,true,false),"{key}");
            }
            let mut other = call.clone();
            other.1 = "custom_tool".into();
            assert!(!wait_for_advisor(&other,true,false));
        }
    }
}
