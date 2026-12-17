//! Flow is the only model-facing entry when enabled. There is no fallback
//! to legacy calls, including partial streams or mixed batches.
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
    append_table_guidance(s, name, &mut outcome);
    note_project_hit(s, name, args, &outcome);
    finish(id, name, outcome, on_event)
}

// JS owns dependencies via await. Only independent file reads can run
// together here. Screen and session operations go through the checked leaf
// one at a time, retaining the native locks, approvals and cancellation.
pub(super) async fn batch(
    s: &mut Session, calls: &[Call], on_event: Sink<'_>, pause: &mut Option<HighRiskAction>,
) -> Vec<Value> {
    if calls.len() > 1 && calls.iter().all(|(_, name, _)| name == "read") {
        for call in calls { start(call, on_event); }
        on_event(TurnEvent::ToolParallel { ids: calls.iter().map(|c| c.0.clone()).collect() });
        let shared: &Session = s;
        let reads = calls.iter().map(|(id, name, args)| call_tool(shared, id, name, args, None, &[]));
        let outputs = join_all(reads).await;
        return calls.iter().zip(outputs)
            .map(|(call, out)| complete(shared, call, out, on_event)).collect();
    }
    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        start(call, on_event);
        let outcome = if !s.steer.lock().unwrap().is_empty() {
            text_outcome("已收到新指令，本步未执行", true)
        } else {
            Box::pin(execute_checked(s, call, call.2.clone(), calls.len() == 1, pause, on_event)).await
        };
        let result = complete(s, call, outcome, on_event);
        let stop = pause.is_some() || desktop_taken_over(&result);
        results.push(result);
        if stop { break; }
    }
    results
}

enum Request {
    Script,
    Describe(Value),
    Native(Call),
}

impl State {
    fn parse(&self, s: &Session, calls: &[Call]) -> Result<Request, String> {
        let [(id, name, args)] = calls else {
            return Err("每轮只提交一个 flow 请求。多项工作放入 items，本批未执行".into());
        };
        if !enabled(&s.tools) || name != "flow" {
            return Err("新版调度器只接受 flow。单步使用 flow 的 action=call、tool 和 args。本次未执行".into());
        }
        let object = args.as_object().ok_or("Flow 参数必须是对象")?;
        if object.keys().any(|k| k.starts_with('_')) {
            return Err("Flow 不接受旧版调度参数".into());
        }
        let action = args["action"].as_str();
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
        Ok(Request::Native((id.clone(), name.to_owned(), params)))
    }

    pub(in crate::lyra::turn) async fn dispatch(
        &mut self, s: &mut Session, calls: &mut [Call], on_event: Sink<'_>,
    ) -> (Vec<Value>, Option<HighRiskAction>) {
        let mut pause = None;
        let parsed = self.parse(s, calls);
        // Preserve the model's outer call in history. Downstream accounting,
        // visual evidence, cwd updates and idle detection use the leaf name.
        if let Ok(Request::Native(call)) = parsed {
            calls[0] = call;
            let results = batch(s, calls, on_event, &mut pause).await;
            if let Some(lesson) = &mut self.lesson {
                lesson.native(s, &calls[0], &results[0]);
            }
            return (results, pause);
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
                Ok(Request::Native(_)) => unreachable!(),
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
