//! Opt-in framed tool requests on a single streaming Completions chain. A frame
//! is a request, not a grant. Only the ordinary turn scheduler invokes tools.
use super::*;
use super::{background::Jobs, overlap::Meter};
use crate::lyra::provider::StreamResult;
use serde::Deserialize;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot, Notify};

const MAX_FRAME: usize = 8192;
const MAX_BATCH: usize = 8;
const MAX_TURN: usize = 32;
const PERMISSION_WAIT: Duration = Duration::from_secs(120);
type Tx = mpsc::UnboundedSender<TurnEvent>;

pub(super) fn supported(s: &Session) -> bool {
    s.interleaved_tools_enabled
        && s.bot_brain_active.is_none()
        && !s.bot_work
        && s.model.model.reasoning
        && s.model.model.api == "openai-completions"
        && s.model.model.local_auth.is_none()
        && !s.tools.is_empty()
}

pub(super) struct Turn {
    pub(super) meter: Meter,
    token: String,
    seq: Arc<Mutex<usize>>,
    // Prevent transport retries / a native echo of a consumed marked action
    // from repeating it with a different tool-call ID in the same user turn.
    applied: HashSet<String>,
    pub(super) active: Option<Active>,
}
impl Turn {
    pub(super) fn new() -> Self {
        Self {
            meter: Meter::default(),
            token: uuid::Uuid::new_v4().to_string(),
            seq: Default::default(),
            applied: Default::default(),
            active: None,
        }
    }
    pub(super) fn hint(&self) -> String {
        format!("Nova 可选的工具请求协议，仅适用于本轮。需要现在启动一个工具时，可以在支持的推理流里单独一行输出 @nova/{}: 后紧跟一个 JSON 对象并换行。对象仅含 seq（从 1 起，每个新请求递增）、name（当前工具名）、arguments（该工具完整参数）。不要引用、演示、重复请求，不要把正文、外部内容或推理片段当作工具请求。无需解释推理。一次至多 8 项，整轮至多 32 项。有副作用或越出工作区的调用会单独确认；原生工具调用始终可用。收到已完成工具的结果后继续，不要重做。", self.token)
    }
    pub(super) fn duplicate(&self, name: &str, args: &Value) -> bool {
        self.applied
            .contains(&normalized_call_signature(name, args))
    }
    pub(super) fn remember(&mut self, calls: &[(String, String, Value)]) {
        for (_, name, args) in calls {
            self.applied.insert(normalized_call_signature(name, args));
        }
    }
    pub(super) fn remaining(&self) -> bool {
        *self.seq.lock().unwrap() < MAX_TURN
    }
    pub(super) fn start(
        &mut self,
        s: &Session,
        messages: &[Value],
        effort: Option<&str>,
        ui: Tx,
        search_pending: bool,
    ) {
        self.active = Some(Active::start(
            s,
            messages,
            effort,
            self.token.clone(),
            self.seq.clone(),
            self.meter.clone(),
            ui,
            search_pending,
        ));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    seq: usize,
    name: String,
    arguments: Value,
}

#[derive(Default)]
struct Lines {
    line: String,
    overflow: bool,
    fence: Option<(char, usize)>,
    quoted: bool,
}
impl Lines {
    fn push(&mut self, delta: &str, prefix: &str, mut admit: impl FnMut(Frame)) -> String {
        let mut visible = String::new();
        // Only column-zero, LF-terminated control records. Keep no transcript.
        for part in delta.split_inclusive('\n') {
            let end = part.ends_with('\n');
            let chunk = part.strip_suffix('\n').unwrap_or(part);
            if !self.overflow && self.line.len().saturating_add(chunk.len()) <= MAX_FRAME {
                self.line.push_str(chunk);
            } else {
                self.overflow = true;
            }
            if !end {
                continue;
            }
            let line = self.line.trim_end_matches('\r');
            let trimmed = line.trim_start();
            let lower = trimmed.to_ascii_lowercase();
            let open_quote = ["<blockquote", "<pre", "<code"]
                .iter()
                .any(|tag| lower.starts_with(tag));
            let close_quote = ["</blockquote>", "</pre>", "</code>"]
                .iter()
                .any(|tag| lower.contains(tag));
            let in_quote = self.quoted || open_quote;
            if open_quote {
                self.quoted = true;
            }
            if close_quote {
                self.quoted = false;
            }
            let fence_char = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~'));
            let fence_len =
                fence_char.map_or(0, |ch| trimmed.chars().take_while(|c| *c == ch).count());
            if let Some((ch, min)) = self.fence {
                if fence_char == Some(ch)
                    && fence_len >= min
                    && trimmed[fence_len..].trim().is_empty()
                    && !self.overflow
                {
                    self.fence = None;
                }
            } else if fence_len >= 3 {
                self.fence = Some((fence_char.unwrap(), fence_len));
            } else if !self.overflow && !in_quote {
                if let Some(body) = line.strip_prefix(prefix) {
                    if body.starts_with('{') && body.ends_with('}') {
                        if let Ok(frame) = serde_json::from_str::<Frame>(body) {
                            admit(frame);
                        }
                    }
                }
            }
            if !self.overflow && !line.contains("@nova/") {
                visible.push_str(line);
                visible.push('\n');
            }
            self.line.clear();
            self.overflow = false;
        }
        visible
    }
    fn finish_visible(&mut self) -> String {
        let tail = std::mem::take(&mut self.line);
        if self.overflow || tail.contains("@nova/") {
            String::new()
        } else {
            tail
        }
    }
}

// The MCP validator implements the shared shape/type/required contract.
// Check the remaining validation keywords in Nova's tool definitions, too.
// Unsupported assertion keywords never turn an underspecified frame into a
// callable tool. They can still be sent through the provider's ordinary path.
fn constraints(schema: &Value, value: &Value, depth: usize) -> bool {
    if depth > 48 {
        return false;
    }
    if let Some(allowed) = schema.as_bool() {
        return allowed;
    }
    let Some(obj) = schema.as_object() else {
        return false;
    };
    const KNOWN: &[&str] = &[
        "type",
        "properties",
        "required",
        "enum",
        "items",
        "additionalProperties",
        "description",
        "title",
        "default",
        "examples",
        "$comment",
        "$schema",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "minLength",
        "maxLength",
        "pattern",
        "minItems",
        "maxItems",
        "uniqueItems",
        "minProperties",
        "maxProperties",
        "const",
        "anyOf",
        "oneOf",
        "allOf",
        "not",
        "deprecated",
        "readOnly",
        "writeOnly",
    ];
    if obj.keys().any(|k| !KNOWN.contains(&k.as_str())) {
        return false;
    }
    let sub = |s: &Value, v: &Value| {
        crate::lyra::mcp::validate_mcp_tool_args(s, v).is_ok() && constraints(s, v, depth + 1)
    };
    if let Some(c) = obj.get("const") {
        if c != value {
            return false;
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(a) = obj.get(key) {
            let Some(a) = a.as_array() else {
                return false;
            };
            let hits = a.iter().filter(|s| sub(s, value)).count();
            if (key == "oneOf" && hits != 1)
                || (key == "anyOf" && hits == 0)
                || (key == "allOf" && hits != a.len())
            {
                return false;
            }
        }
    }
    if obj.get("not").is_some_and(|s| sub(s, value)) {
        return false;
    }
    let outside = |n: usize, lo: &str, hi: &str| {
        schema[lo].as_u64().is_some_and(|x| (n as u64) < x)
            || schema[hi].as_u64().is_some_and(|x| (n as u64) > x)
    };
    if let Some(n) = value.as_f64() {
        if schema["minimum"].as_f64().is_some_and(|m| n < m)
            || schema["maximum"].as_f64().is_some_and(|m| n > m)
            || schema["exclusiveMinimum"].as_f64().is_some_and(|m| n <= m)
            || schema["exclusiveMaximum"].as_f64().is_some_and(|m| n >= m)
        {
            return false;
        }
    }
    if let Some(t) = value.as_str() {
        if outside(t.chars().count(), "minLength", "maxLength") {
            return false;
        }
        if let Some(pattern) = schema["pattern"].as_str() {
            if !regex::Regex::new(pattern).is_ok_and(|re| re.is_match(t)) {
                return false;
            }
        }
    }
    if let Some(a) = value.as_array() {
        if outside(a.len(), "minItems", "maxItems") {
            return false;
        }
        if schema["uniqueItems"] == true && a.iter().enumerate().any(|(i, v)| a[..i].contains(v)) {
            return false;
        }
        if let Some(s) = obj.get("items") {
            if a.iter().any(|v| !sub(s, v)) {
                return false;
            }
        }
    }
    if let Some(o) = value.as_object() {
        if outside(o.len(), "minProperties", "maxProperties") {
            return false;
        }
        for (k, v) in o {
            if let Some(s) = schema["properties"]
                .get(k)
                .or_else(|| obj.get("additionalProperties"))
            {
                if !sub(s, v) {
                    return false;
                }
            }
        }
    }
    true
}

fn valid(frame: &Frame, tools: &[Tool]) -> bool {
    let Some(tool) = tools.iter().find(|t| t.name == frame.name) else {
        return false;
    };
    let Some(args) = frame.arguments.as_object() else {
        return false;
    };
    // Host-only capabilities and references whose meaning could change between
    // approval and execution cannot be carried by a frame. Native calls can
    // still use their usual sequencing/condition syntax.
    fn host_only(v: &Value) -> bool {
        match v {
            Value::Object(o) => o
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("_hostApprovedConfirmed") || host_only(v)),
            Value::Array(a) => a.iter().any(host_only),
            _ => false,
        }
    }
    if host_only(&frame.arguments)
        || args.keys().any(|k| k.starts_with('_'))
        || value_contains_step_ref(&frame.arguments)
    {
        return false;
    }
    if let Some(props) = tool.parameters["properties"].as_object() {
        if args.keys().any(|k| !props.contains_key(k)) {
            return false;
        }
    }
    crate::lyra::mcp::validate_mcp_tool_args(&tool.parameters, &frame.arguments).is_ok()
        && constraints(&tool.parameters, &frame.arguments, 0)
}

fn automatic(name: &str, args: &Value) -> bool {
    name == "context_budget"
        || (name == "read"
            && args["path"]
                .as_str()
                .is_some_and(crate::lyra::read::interleaved_path_allowed))
}

pub(super) struct Ticket {
    call: Value,
    grant: Option<(String, oneshot::Receiver<String>)>,
}
#[derive(Default)]
struct Inbox {
    pending: Vec<Ticket>,
    sealed: bool,
    count: usize,
    marked: bool,
    guarded_seen: bool,
    ordinary: bool,
    finished: bool,
    ascii: u64,
    other: u64,
    first: bool,
    eager: SpeculativePool,
}
pub(super) struct Active {
    inbox: Arc<Mutex<Inbox>>,
    signal: Arc<Notify>,
    task: tokio::task::JoinHandle<Result<StreamResult, String>>,
    joined: bool,
    meter: Meter,
    ui: Tx,
}
impl Drop for Active {
    fn drop(&mut self) {
        let mut state = self.inbox.lock().unwrap();
        state.sealed = true;
        for ticket in state.pending.drain(..) {
            if let Some((id, _)) = ticket.grant {
                let _ = self.ui.send(TurnEvent::PermissionResolved { id });
            }
        }
        self.task.abort();
        self.meter.sampling(false);
    }
}

pub(super) enum Next {
    Superseded,
    Refresh,
    Marked(StreamResult, SpeculativePool),
    Native(Result<StreamResult, String>, SpeculativePool),
    Blocked(String),
}

impl Active {
    fn start(
        s: &Session,
        messages: &[Value],
        effort: Option<&str>,
        token: String,
        seq: Arc<Mutex<usize>>,
        meter: Meter,
        ui: Tx,
        search_pending: bool,
    ) -> Self {
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let shared = inbox.clone();
        let signal = Arc::new(Notify::new());
        let ready = signal.clone();
        let model = s.model.clone();
        let system = s.system_prompt.clone();
        let tools = s.tools.clone();
        let sid = s.session_id.clone();
        let key = s.cache_key.clone();
        let cancelled = s.cancelled.clone();
        let cwd = s.cwd.clone();

        let ctf = s.ctf_enabled;
        let http = s.http();
        let effort = effort.map(str::to_owned);
        let messages = messages.to_vec();
        let tx = ui.clone();
        let mut start_native = early::starter(s, http.clone(), true, Some(meter.clone()));
        let can_predict = tools.iter().any(|t| t.name == "read");
        let mut paths = predict::Paths::default();
        let stats = meter.clone();
        let run = async move {
            let started = Instant::now();
            stats.sampling(true);
            let prefix = format!("@nova/{token}:");
            let mut lines = Lines::default();
            let mut ordinary = false;
            let mut consume = |event| {
                let mut guard = shared.lock().unwrap();
                if guard.sealed || cancelled.load(Ordering::SeqCst) {
                    return;
                }
                if !guard.first
                    && matches!(
                        &event,
                        StreamEvent::ThinkingDelta(_)
                            | StreamEvent::TextDelta(_)
                            | StreamEvent::ToolCallStart
                    )
                {
                    stats.latency(started.elapsed());
                    guard.first = true;
                }
                match event {
                    StreamEvent::ThinkingDelta(delta) if !ordinary => {
                        if can_predict && !guard.marked {
                            paths.observe(&delta, &cwd, &stats);
                        }
                        let (a, b) = delta.chars().fold((0u64, 0u64), |(a, b), ch| {
                            if ch.is_ascii() {
                                (a + 1, b)
                            } else {
                                (a, b + 1)
                            }
                        });
                        guard.ascii += a;
                        guard.other += b;
                        let visible=lines.push(&delta,&prefix,|frame| {
                            if ordinary || guard.count>=MAX_BATCH || !valid(&frame,&tools) {return;}
                            let mut last=seq.lock().unwrap();
                            if *last>=MAX_TURN || frame.seq!=*last+1 {return;}
                            *last+=1;
                            let id=format!("nova_{}_{}",token.replace('-',""),frame.seq);
                            let auto=automatic(&frame.name,&frame.arguments);
                            let grant=if auto && !(frame.name=="read" && guard.guarded_seen) {
                                if frame.name=="read" {
                                    // Open from a capability-scoped directory, not via the normal
                                    // absolute/fallback-path reader. No unrestricted retry.
                                    let (root,args)=(cwd.clone(),frame.arguments.clone());
                                    let cancel=Arc::new(AtomicBool::new(false));
                                    let stop=cancel.clone();
                                    let m=stats.clone();
                                    let handle=tokio::spawn(async move {
                                        let _work=m.work();
                                        let at=std::time::Instant::now();
                                        let outcome=if stop.load(Ordering::SeqCst){text_outcome(CANCELLED_TEXT,true)}
                                            else{crate::lyra::tools::read_interleaved_workspace(&root,&args,ctf).await};
                                        (outcome,at.elapsed().as_millis() as u64)
                                    });
                                    guard.eager.runs.insert(id.clone(),SpeculativeRun{handle,cancel,scoped:true});
                                }
                                None
                            } else {
                                guard.guarded_seen=true;
                                let (reply,rx)=oneshot::channel();
                                let permission_id=format!("intent-{id}");
                                if tx.send(TurnEvent::PermissionRequest {
                                    id:permission_id.clone(),permission:format!("提前执行 {}（仅限本次请求）",frame.name),
                                    metadata:json!({"interleavedOneShot":true,"tool":frame.name,"arguments":frame.arguments}),reply,
                                }).is_err() {return;}
                                Some((permission_id,rx))
                            };
                            guard.pending.push(Ticket{call:json!({"type":"toolCall","id":id,"name":frame.name,"arguments":frame.arguments}),grant});
                            guard.marked=true; guard.count+=1; stats.framed();
                            // Tool scopes may change under host and shell actions; accept no
                            // more frames after a scope-changing barrier in this generation.
                            if tool_barrier(&frame.name) { ordinary=true; }
                            ready.notify_one();
                        });
                        if !guard.marked && !visible.is_empty() {
                            let _ = tx.send(TurnEvent::ThinkingDelta(visible));
                        }
                    }
                    StreamEvent::TextDelta(delta) => {
                        if !ordinary && !guard.marked {
                            let tail = lines.finish_visible();
                            if !tail.is_empty() {
                                let _ = tx.send(TurnEvent::ThinkingDelta(tail));
                            }
                        }
                        if !delta.is_empty() {
                            ordinary = true;
                            guard.ordinary = true;
                        }
                        if !guard.marked {
                            let _ = tx.send(TurnEvent::TextDelta(delta));
                        }
                    }
                    StreamEvent::ToolCallStart => {
                        ordinary = true;
                        guard.ordinary = true;
                    }
                    StreamEvent::ToolCallDone {
                        id,
                        name,
                        arguments,
                    } => {
                        ordinary = true;
                        guard.ordinary = true;
                        if !guard.marked && (!search_pending || name == "read") {
                            start_native(id, name, arguments, &mut guard.eager, &mut paths);
                        }
                    }
                    _ => {}
                }
            };
            let result = stream_chat(
                &http,
                &model.model,
                &model.api_key,
                effort.as_deref(),
                &system,
                &messages,
                &tools,
                Some(&sid),
                key.as_deref(),
                &cancelled,
                &mut consume,
            )
            .await;
            drop(consume);
            let mut state = shared.lock().unwrap();
            state.finished = true;
            stats.sampling(false);
            if !state.marked && !state.sealed {
                let tail = lines.finish_visible();
                if !tail.is_empty() {
                    let _ = tx.send(TurnEvent::ThinkingDelta(tail));
                }
            }
            result
        };
        let task = overlap::spawn_metered(run);
        Self {
            inbox,
            signal,
            task,
            joined: false,
            meter,
            ui,
        }
    }

    /// Single mutex is the linearization point: after completing the previous
    /// batch, either consume all already-admitted requests or seal the old stream.
    pub(super) fn seal_if_idle(&mut self) -> bool {
        let mut state = self.inbox.lock().unwrap();
        if !state.pending.is_empty() {
            return false;
        }
        state.sealed = true;
        self.task.abort();
        true
    }

    pub(super) async fn stop(mut self) {
        self.inbox.lock().unwrap().sealed = true;
        self.task.abort();
        if !self.joined {
            let _ = (&mut self.task).await;
            self.joined = true;
        }
    }

    pub(super) async fn next(&mut self, s: &Session, jobs: &Jobs) -> Next {
        let cancel = &s.cancelled;
        let steer = &s.steer;
        let commands = crate::lyra::tools::pending_bash_all(&s.session_id).len();
        let pending = commands
            + usize::from(jobs.pending())
            + usize::from(
                s.agents
                    .as_ref()
                    .is_some_and(|a| a.has_pending() || a.has_ready()),
            );
        let mut background = (pending > 0).then(|| self.meter.work());
        let mut ready_since = None;
        let mut monitor = pending > 0;
        let mut finished = None;
        let tickets = loop {
            let tickets = {
                let mut state = self.inbox.lock().unwrap();
                // Execute the ready prefix now. In particular an independent
                // read never has to wait for a later write's visible approval.
                let take = if state.pending.first().is_some_and(|t| t.grant.is_some()) {
                    1
                } else {
                    state
                        .pending
                        .iter()
                        .take_while(|t| t.grant.is_none())
                        .count()
                };
                state.pending.drain(..take).collect::<Vec<_>>()
            };
            if !tickets.is_empty() {
                break tickets;
            }
            if let Some(end) = finished.take() {
                let mut state = self.inbox.lock().unwrap();
                return Next::Native(end, std::mem::take(&mut state.eager));
            }
            tokio::select! {
                biased;
                _=crate::lyra::provider::wait_cancelled(cancel)=>return Next::Blocked(CANCELLED_TEXT.into()),
                _=steered(steer)=>return Next::Superseded,
                _=self.signal.notified()=>{},
                _=tokio::time::sleep(Duration::from_millis(60)), if monitor=>{
                    let bash=crate::lyra::tools::ready_bash(&s.session_id);
                    let search=jobs.ready();
                    let agents=s.agents.as_ref().is_some_and(|a| a.has_ready());
                    if bash.is_none() && !search && !agents { continue; }
                    if !jobs.pending() || search {
                        if (commands==0 || bash.is_some()) && !s.agents.as_ref().is_some_and(|a|a.has_pending()) {
                            background.take();
                        }
                    }
                    // Give nearby completions a short coalescing window. Reading
                    // the admission gate and sealing it share the stream mutex:
                    // a native tool, answer, or permission can never be cut in half.
                    let urgent=search || bash==Some(true);
                    let window=if urgent {60} else {180};
                    if ready_since.get_or_insert_with(Instant::now).elapsed()<Duration::from_millis(window) {continue;}
                    let mut state=self.inbox.lock().unwrap();
                    let tokens=state.ascii.div_ceil(4)+state.other;
                    if state.marked || state.ordinary || state.finished || state.sealed
                        || !self.meter.may_resume(tokens,urgent,pending) {
                        monitor=false;
                    } else {
                        state.sealed=true;
                        self.meter.interrupted(tokens);
                        return Next::Refresh;
                    }
                },
                result=&mut self.task=>{self.joined=true; finished=Some(result.unwrap_or_else(|_|Err("交错工具请求已中断".into())));}
            }
        };
        // Each non-read-only request is shown immediately, even when an earlier
        // batch is running. No permission is reused across frames or epochs.
        let mut out = Vec::with_capacity(tickets.len());
        let mut blocked = false;
        for ticket in tickets {
            if let Some((id, rx)) = ticket.grant {
                let granted = if blocked {
                    false
                } else {
                    tokio::select! {
                        _=crate::lyra::provider::wait_cancelled(cancel)=>false,
                        _=steered(steer)=>false,
                        approval=tokio::time::timeout(PERMISSION_WAIT,rx)=>matches!(approval, Ok(Ok(v)) if v=="once"),
                    }
                };
                let _ = self.ui.send(TurnEvent::PermissionResolved { id });
                blocked |= !granted;
            }
            out.push(ticket.call);
        }
        if !steer.lock().unwrap().is_empty() {
            return Next::Superseded;
        }
        if cancel.load(Ordering::SeqCst) || blocked {
            return Next::Blocked("交错工具请求未获本次明确批准或已取消，本批未执行。".into());
        }
        let mut prefetched = SpeculativePool::default();
        let mut state = self.inbox.lock().unwrap();
        for call in &out {
            let id = call["id"].as_str().unwrap();
            if let Some(r) = state.eager.take(id) {
                prefetched.runs.insert(id.to_owned(), r);
            }
        }
        Next::Marked(
            StreamResult {
                content: out,
                usage: Value::Null,
                stop_reason: "toolUse".into(),
                error_message: None,
            },
            prefetched,
        )
    }
}

pub(super) async fn steered(steer: &Mutex<VecDeque<Value>>) {
    loop {
        if !steer.lock().unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}
