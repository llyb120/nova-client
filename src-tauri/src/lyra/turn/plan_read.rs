//! A single optional observation during an already required host consultation.
//! No detached task, second planner, guessed completion or saved write queue.
use super::*;
use tokio::sync::{mpsc, oneshot};

type Call = (String, String, Value);
const FLAG: &str = "NOVA_EXPERIMENT_PLAN_READ";
#[cfg(test)]
tokio::task_local! {pub(super) static ENABLED: bool;}

fn enabled() -> bool {
    #[cfg(test)]
    if let Ok(flag) = ENABLED.try_with(|x| *x) {
        return flag;
    }
    std::env::var_os(FLAG).as_deref() == Some(std::ffi::OsStr::new("1"))
}

pub(super) struct Window {
    prior: Vec<Call>,
    messages: Vec<Value>,
}

// Do not let this optional window introduce ambient reads, alias lookups
// on protected roots, or reads of virtual user attachments.
fn local_file(s: &Session, call: &Call) -> Option<(u64, u64)> {
    let path = Path::new(call.2["path"].as_str()?);
    if path.is_absolute()
        || !path.components().all(|part| {
            matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
        || path.starts_with("~")
    {
        return None;
    }
    let root = s.cwd.canonicalize().ok()?;
    let target = root.join(path).canonicalize().ok()?;
    if !target.starts_with(root) || !target.is_file() {
        return None;
    }
    file_tool_identity(&s.cwd, call)
}

fn independent(s: &Session, read: &Call, prior: &[Call]) -> bool {
    if read.1 != "read"
        || !is_speculative_readonly_for("read", &read.2, true)
        || is_call_barrier(read, &s.confirm_policy, false)
        || read.2.get("_hostApprovedConfirmed").is_some()
        || advisor_gate::protected(s)
    {
        return false;
    }
    let Some(file) = local_file(s, read) else {
        return false;
    };
    prior
        .iter()
        .all(|other| other.0 != read.0 && local_file(s, other).is_some_and(|p| p != file))
}

impl Window {
    pub(super) fn candidate(s: &Session, calls: &[Call], results: &[Value]) -> Option<Self> {
        if !enabled()
            || !terminal_session_idle(s)
            || s.max_tool_rounds.is_some()
            || s.bot_brain_active.is_some()
            || s.bot_work
            || advisor_gate::protected(s)
            || !advisor_gate::attachment_read_paths(s).is_empty()
            || !matches!(
                s.model.model.api.as_str(),
                "openai-completions" | "openai-responses"
            )
            || calls.len() != results.len()
            || calls.len() < 2
            || calls.len() > MAX_CONCURRENT_TOOLS
            || !s.steer.lock().unwrap().is_empty()
        {
            return None;
        }
        let mut writes = Vec::new();
        let mut reads = Vec::new();
        for (call, r) in calls.iter().zip(results) {
            if r["toolCallId"] != call.0
                || r["toolName"] != call.1
                || r["details"]["skipped"] == true
                || !s.tools.iter().any(|t| t.name == call.1)
                || value_contains_step_ref(&call.2)
                || ["_after", "_when", "_bind", "_final_if"]
                    .iter()
                    .any(|k| !call.2[*k].is_null())
            {
                return None;
            }
            match call.1.as_str() {
                "edit" | "write"
                    if r["isError"] == true
                        && r["details"]["hostAdvisorBlock"] == "deferred_advisor_once" =>
                {
                    writes.push(call.clone())
                }
                "read"
                    if r["isError"] == false
                        && r["content"].as_array().is_some_and(|p| !p.is_empty()) =>
                {
                    reads.push(call)
                }
                _ => return None,
            }
        }
        if writes.is_empty()
            || reads.is_empty()
            || !reads.iter().all(|r| independent(s, r, &writes))
        {
            return None;
        }
        Some(Self {
            prior: calls.to_vec(),
            messages: vec![],
        })
    }
    pub(super) fn prompt(mut self, s: &Session) -> Option<Self> {
        self.messages = s.context.prompt_view(s.history.items());
        if s.context.should_compact_view(&self.messages) {
            return None;
        }
        let last = self.messages.last_mut()?;
        if last["role"] != "toolResult" {
            return None;
        }
        last["content"].as_array_mut()?.push(json!({"type":"text","text":
            "[Nova 调度] 已有规划咨询仍在运行，之前被延后的修改未执行。仅在刚才的读取揭示另一份独立必需的文件时，调用一次 read 读取它。不要重复读、修改、再规划或总结；没有独立后续就回复 WAIT。"}));
        Some(self)
    }
}

pub(super) struct Observation {
    assistant: Value,
    receipt: Value,
}

impl Observation {
    pub(super) fn record(self, s: &mut Session) {
        // Keep both pairs contiguous. A provider call can never split the
        // host's matched stage pair or attest a host receipt.
        s.history.record(self.assistant);
        s.history.record(self.receipt);
    }
}

pub(super) async fn observe(
    s: &Session,
    window: Option<Window>,
    mut stop: oneshot::Receiver<()>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Option<Observation> {
    let w = window?;
    let read = s.tools.iter().find(|t| t.name == "read")?;
    let http = s.http();
    let (effort, _) = turn_effort(s.governor.as_ref(), &s.model, true);
    let request = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if s.cancelled.load(Ordering::SeqCst) || !s.steer.lock().unwrap().is_empty() {
            return None;
        }
        let start = std::time::Instant::now();
        let result = stream_chat(
            &http,
            &s.model.model,
            &s.model.api_key,
            effort.as_deref(),
            &s.system_prompt,
            &w.messages,
            std::slice::from_ref(read),
            None,
            None,
            &s.cancelled,
            &mut |_| {},
        )
        .await
        .ok()?;
        if result.usage.is_object() {
            let _ = events.send(TurnEvent::MessageStart {
                model: format!("{}/{}", s.model.model.provider, s.model.model.id),
                effort_only: false,
            });
            let mut usage = result.usage.clone();
            usage["generationMs"] = json!(start.elapsed().as_millis() as u64);
            let _ = events.send(TurnEvent::MessageEnd { usage });
        }
        Some(result)
    };
    // Do not extend a fast plan or retry a failed optional request. Once
    // admitted, however, the real read always receives its terminal event.
    let result = tokio::select! {biased; _=&mut stop=>return None,r=request=>r?};
    if result.stop_reason != "toolUse"
        || result.error_message.is_some()
        || s.cancelled.load(Ordering::SeqCst)
        || !s.steer.lock().unwrap().is_empty()
    {
        return None;
    }
    let mut tools = result.content.iter().filter(|p| p["type"] == "toolCall");
    let part = tools.next()?;
    if tools.next().is_some() {
        return None;
    }
    let id = part["id"].as_str()?.to_owned();
    if id.is_empty()
        || id.starts_with("host-advisor-")
        || s.history.items().iter().any(|r| r["toolCallId"] == id)
    {
        return None;
    }
    let name = part["name"].as_str()?.to_owned();
    let args = part["arguments"].clone();
    let call = (id.clone(), name.clone(), args.clone());
    let allowed = independent(s, &call, &w.prior);
    let assistant = json!({"role":"assistant","content":result.content,"api":s.model.model.api,
        "provider":s.model.model.provider,"model":s.model.model.id,"usage":result.usage,
        "stopReason":result.stop_reason,"timestamp":now_ms()});
    let _ = events.send(TurnEvent::ToolStart {
        id: id.clone(),
        name: name.clone(),
        args: args.clone(),
    });
    let mut outcome = if allowed {
        call_tool(s, &id, &name, &args, None, &[]).await
    } else {
        text_outcome(
            "本轮只允许一次独立的新读取；此调用未执行，按真实规划回执继续。",
            true,
        )
    };
    if allowed {
        append_table_guidance(s, &name, &mut outcome);
        note_project_hit(s, &name, &args, &outcome);
    }
    let receipt = finish(&id, &name, outcome, &mut |e| {
        let _ = events.send(e);
    });
    Some(Observation { assistant, receipt })
}
