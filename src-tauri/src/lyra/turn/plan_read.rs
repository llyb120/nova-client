//! Resolve one declared, capability-backed follow during an already required consultation.
//! No detached task, second planner, guessed completion or saved write queue.
use super::*;
use crate::lyra::read::CtfJsonReadProof;
use tokio::sync::mpsc;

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

pub(super) fn selector(args: &Value) -> bool {
    args.get("follow")
        .and_then(Value::as_str)
        .is_some_and(|f| (1..=256).contains(&f.chars().count()))
        && args
            .as_object()
            .is_some_and(|m| m.len() == 2 && m.contains_key("path"))
        && enabled()
}

fn eligible(s: &Session) -> bool {
    enabled()
        && terminal_session_idle(s)
        && s.max_tool_rounds.is_none()
        && s.bot_brain_active.is_none()
        && !s.bot_work
        && !advisor_gate::protected(s)
        && advisor_gate::attachment_read_paths(s).is_empty()
        && matches!(
            s.model.model.api.as_str(),
            "openai-completions" | "openai-responses"
        )
        && s.steer.lock().unwrap().is_empty()
}

// Never mutate the session catalog, other scenes or the default wire prefix.
pub(super) fn wire_tools(s: &Session) -> Option<Vec<Tool>> {
    if !eligible(s) || !advisor_gate::can_offer_plan_read(s) {
        return None;
    }
    let mut tools = s.tools.clone();
    let read = tools.iter_mut().find(|t| t.name == "read")?;
    read.parameters["properties"]["follow"] = json!({
        "type":"string","minLength":1,"maxLength":256,
        "description":"同批编码改动之外的独立跟读：与 path 一起传来源字段，如 meta.file、items[0].name；来源本身是文件名才填 .。无跟读则省略。"
    });
    Some(tools)
}

// Return the single, unambiguous source. Do this before capturing
// anything, then recheck after execution with the real batch receipts.
fn source_index(s: &Session, calls: &[Call]) -> Option<usize> {
    if !eligible(s) || !(2..=MAX_CONCURRENT_TOOLS).contains(&calls.len()) {
        return None;
    }
    let mut writes = Vec::new();
    let mut source = None;
    let mut ids = HashSet::new();
    for (i, call) in calls.iter().enumerate() {
        if call.0.is_empty()
            || !ids.insert(&call.0)
            || !s.tools.iter().any(|t| t.name == call.1)
            || value_contains_step_ref(&call.2)
            || is_call_barrier(call, &s.confirm_policy, false)
            || [
                "_after",
                "_when",
                "_bind",
                "_final_if",
                "_hostApprovedConfirmed",
                "follow_chain",
                "follow_all",
            ]
            .iter()
            .any(|k| call.2.get(*k).is_some())
        {
            return None;
        }
        match call.1.as_str() {
            "edit" | "write" if call.2.get("follow").is_none() => writes.push(local_file(s, call)?),
            "read" if call.2.get("follow").is_none() => {}
            "read" if selector(&call.2) && source.is_none() => source = Some(i),
            _ => return None,
        }
    }
    if writes.is_empty()
        || !calls.iter().filter(|c| c.1 == "read").all(|c| {
            is_speculative_readonly_for("read", &c.2, true)
                && local_file(s, c).is_some_and(|id| !writes.contains(&id))
        })
    {
        return None;
    }
    source
}

pub(super) fn capture(s: &Session, calls: &[Call], index: usize) -> Option<String> {
    let args = &calls.get(index)?.2;
    if !selector(args)
        || source_index(s, calls)? != index
        || !advisor_gate::can_offer_plan_read(s)
        || calls
            .iter()
            .any(|c| c.1 != "read" && !advisor_gate::deferred_for_planning(s, &c.0))
    {
        return None;
    }
    Some(args["follow"].as_str()?.to_owned())
}

// A normal source read remains a success. Never let that success be
// mistaken for evidence that the host followed the pointer as well.
pub(super) fn note_unbound(calls: &[Call], results: &mut [Value]) {
    for (call, receipt) in calls.iter().zip(results) {
        if call.1 == "read"
            && selector(&call.2)
            && receipt["toolCallId"] == call.0
            && receipt["isError"] == false
            && receipt["details"]["skipped"] != true
        {
            if let Some(parts) = receipt["content"].as_array_mut() {
                parts
                    .push(json!({"type":"text","text":"[Nova follow 未执行，以上仅为来源回执。]"}));
            }
        }
    }
}

pub(super) struct Window {
    source: usize,
    source_id: String,
    proof: CtfJsonReadProof,
}

// Do not let this optional window introduce ambient reads, alias lookups
// on protected roots, or reads of virtual user attachments.
fn local_file(s: &Session, call: &Call) -> Option<(u64, u64)> {
    let literal = call.2["path"].as_str()?;
    if literal.starts_with(['@', '~', '$'])
        || !crate::lyra::read::bounded_workspace_path_allowed(literal)
    {
        return None;
    }
    let path = Path::new(literal);
    let root = s.cwd.canonicalize().ok()?;
    let target = root.join(path).canonicalize().ok()?;
    if !target.starts_with(root) || !target.is_file() {
        return None;
    }
    file_tool_identity(&s.cwd, call)
}

impl Window {
    pub(super) fn new(source: usize, proof: CtfJsonReadProof) -> Self {
        Self {
            source,
            proof,
            source_id: String::new(),
        }
    }

    // No binding from rendered text, prompt data, tool details or history.
    // Accept only the exact source read and the scheduler's private proof.
    pub(super) fn validate(
        mut self,
        s: &Session,
        calls: &[Call],
        results: &[Value],
    ) -> Option<Self> {
        if !eligible(s) || !Self::candidate(s, calls, results) {
            return None;
        }
        let call = calls.get(self.source)?;
        let content = results.get(self.source)?["content"].as_array()?;
        if call.1 != "read"
            || !selector(&call.2)
            || !self
                .proof
                .confirms(&s.cwd, call.2["path"].as_str()?, content)
        {
            return None;
        }
        let target = (
            "".to_owned(),
            "read".to_owned(),
            json!({"path":self.proof.target()}),
        );
        if !is_speculative_readonly_for("read", &target.2, true)
            || is_call_barrier(&target, &s.confirm_policy, false)
        {
            return None;
        }
        let identity = self.proof.bind_plan_identity()?;
        if calls
            .iter()
            .any(|c| local_file(s, c).is_none_or(|id| id == identity))
        {
            return None;
        }
        self.source_id = call.0.clone();
        Some(self)
    }

    pub(super) fn candidate(s: &Session, calls: &[Call], results: &[Value]) -> bool {
        calls.len() == results.len()
            && source_index(s, calls).is_some()
            && calls.iter().zip(results).all(|(call, r)| {
                r["toolCallId"] == call.0
                    && r["toolName"] == call.1
                    && r["details"]["skipped"] != true
                    && match call.1.as_str() {
                        "edit" | "write" => {
                            r["isError"] == true
                                && r["details"]["hostAdvisorBlock"] == "deferred_advisor_once"
                        }
                        "read" => {
                            r["isError"] == false
                                && r["content"].as_array().is_some_and(|p| !p.is_empty())
                        }
                        _ => false,
                    }
            })
    }
}

pub(super) struct Observation {
    assistant: Value,
    receipt: Value,
}
impl Observation {
    pub(super) fn record(self, s: &mut Session) {
        s.history.record(self.assistant);
        s.history.record(self.receipt);
    }
}

pub(super) async fn observe(
    s: &Session,
    window: Option<Window>,
    events: &mpsc::UnboundedSender<TurnEvent>,
) -> Option<Observation> {
    let w = window?;
    if !eligible(s) || !s.tools.iter().any(|t| t.name == "read") {
        return None;
    }
    let id = format!("host-follow-{}", uuid::Uuid::new_v4());
    let args = json!({"path":w.proof.target()});
    let assistant = json!({"role":"assistant","hostPlanRead":true,"sourceCallId":w.source_id,"content":[
        {"type":"toolCall","id":&id,"name":"read","arguments":&args}
    ],"stopReason":"toolUse","timestamp":now_ms()});
    let _ = events.send(TurnEvent::ToolStart {
        id: id.clone(),
        name: "read".into(),
        args: args.clone(),
    });
    let mut outcome = crate::lyra::read::with_ctf_json_target(
        w.proof,
        call_tool(s, &id, "read", &args, None, &[]),
    )
    .await;
    if s.cancelled.load(Ordering::SeqCst) || !s.steer.lock().unwrap().is_empty() {
        outcome = text_outcome("跟读已取消或被新指令取代。", true);
    }
    append_table_guidance(s, "read", &mut outcome);
    note_project_hit(s, "read", &args, &outcome);
    let mut receipt = finish(&id, "read", outcome, &mut |e| {
        let _ = events.send(e);
    });
    receipt["hostPlanRead"] = json!(true);
    Some(Observation { assistant, receipt })
}
