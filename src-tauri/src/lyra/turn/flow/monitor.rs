//! Live, bounded metadata for the focused Lyra thread. Never store prompts,
//! commands, model output, tool payloads or decision tokens in the monitor.
use super::*;
use crate::lyra::{history::now_ms, turn::TurnOutcome};
use serde::Serialize;
use std::{collections::VecDeque, sync::{Arc, Mutex, OnceLock, atomic::AtomicU64}};

type Handle = Arc<Mutex<Snapshot>>;
static RECENT: OnceLock<Mutex<VecDeque<(String, Handle)>>> = OnceLock::new();
static REVISION: AtomicU64 = AtomicU64::new(1);
tokio::task_local! { static CURRENT: Handle; }

#[derive(Default, Serialize, Clone)]
#[serde(rename_all="camelCase")]
struct Row {
    number: usize,
    kind: &'static str,
    start: u64,
    end: u64,
    model_ms: u64,
    input: u64,
    cached: u64,
    parallel: usize,
    calls: Vec<Leaf>,
}

#[derive(Serialize, Clone)]
struct Leaf {
    #[serde(skip)]
    id: String,
    name: String,
    status: &'static str,
    start: u64,
    elapsed: u64,
}

#[derive(Default, Serialize, Clone)]
#[serde(rename_all="camelCase")]
struct Snapshot {
    revision: u64,
    phase: &'static str,
    started: u64,
    finished: u64,
    models: usize,
    measured: usize,
    model_ms: u64,
    cached_input: u64,
    total_input: u64,
    reasoning: u64,
    cache_incomplete: bool,
    isolated: u64,
    batches: usize,
    multi: usize,
    scripts: usize,
    automatic: u64,
    continuations: u64,
    incomplete: u64,
    sections: u64,
    checkpoints: u64,
    failed: usize,
    skipped: usize,
    folded: u64,
    bytes: u64,
    definitions: u64,
    trace: &'static str,
    learn: &'static str,
    reuse: &'static str,
    decisions: u64,
    reused: u64,
    chained: usize,
    chains: usize,
    rows: VecDeque<Row>,
}

impl Snapshot {
    fn touch(&mut self) { self.revision = REVISION.fetch_add(1, Ordering::Relaxed); }

    fn row(&mut self, kind: &'static str, now: u64) {
        if let Some(row) = self.rows.front_mut() {
            if row.end == 0 { row.end = now; }
        }
        if self.rows.len() == 120 { self.rows.pop_back(); }
        self.rows.push_front(Row { number:self.models, kind, start:now, ..Default::default() });
    }

    fn event(&mut self, event: &TurnEvent) {
        let now = now_ms();
        match event {
            TurnEvent::MessageStart { .. } => {
                self.phase = "model";
                self.models += 1;
                self.row("model", now);
            }
            TurnEvent::MessageEnd { usage } => {
                if let Some(r) = self.rows.front_mut() {
                    r.model_ms = usage["generationMs"].as_u64().unwrap_or(now.saturating_sub(r.start));
                    r.cached = usage["cacheRead"].as_u64().unwrap_or(0);
                    r.input = r.cached.saturating_add(usage["cacheWrite"].as_u64().unwrap_or(0))
                        .saturating_add(usage["input"].as_u64().unwrap_or(0));
                    self.measured += 1;
                    self.model_ms = self.model_ms.saturating_add(r.model_ms);
                    self.reasoning = self.reasoning.saturating_add(usage["reasoning"].as_u64().unwrap_or(0));
                    self.cached_input = self.cached_input.saturating_add(r.cached);
                    self.total_input = self.total_input.saturating_add(r.input);
                    self.cache_incomplete |= usage["cacheUnknown"]==true || usage["usageIncomplete"]==true
                        || !usage["cacheRead"].is_u64() || !usage["input"].is_u64();
                }
            }
            TurnEvent::ToolStart { id, name, args } => {
                self.phase = "tools";
                // Host calls occur between two model messages. Keep them
                // distinct from the triggering round and from nested leaves.
                if self.rows.is_empty() || (id.starts_with("trace_") && name == "flow")
                    || (id.starts_with("learn_") && self.rows.front().is_some_and(|r| r.kind != "learn"))
                {
                    self.row(if id.starts_with("trace_") { "auto" } else { "learn" },now);
                }
                let row = self.rows.front_mut().unwrap();
                if row.calls.is_empty() && row.kind == "model" && row.model_ms == 0 {
                    row.model_ms = now.saturating_sub(row.start);
                }
                let label = match name.as_str() {
                    "flow" if args.get("code").is_some() || args.get("use").is_some() => {
                        self.scripts += 1;
                        "flow.run"
                    }
                    "flow" if args["action"] == "resume" => "flow.resume",
                    "flow" if args["action"] == "batch" => "flow.batch",
                    "nova_delegate" if args["action"] == "status" => "查询进度",
                    "nova_delegate" if args["worker"] == "planner" => "planner",
                    "nova_delegate" if args["worker"] == "verifier" => "verifier",
                    _ => name.as_str(),
                };
                if row.calls.len() < 40 {
                    row.calls.push(Leaf { id:id.clone(), name:label.chars().take(64).collect(),
                        status:"running", start:now, elapsed:0 });
                }
            }
            TurnEvent::ToolParallel { ids } => {
                if let Some(r) = self.rows.front_mut() { r.parallel = r.parallel.max(ids.len()); }
            }
            TurnEvent::ToolEnd { id, outcome } => {
                if let Some(parts) = outcome["details"]["flowSections"].as_array() {
                    self.sections += parts.len() as u64;
                }
                let status = if outcome["details"]["flowSkipped"] == true {
                    self.skipped += 1;
                    match outcome["details"]["flowReason"].as_str() {
                        Some("pending") => "blocked",
                        Some("interrupted") => "interrupted",
                        _ => "skipped",
                    }
                } else if outcome["isError"] == true {
                    self.failed += 1;
                    "failed"
                } else if outcome["details"]["jobId"].is_u64() && outcome["details"]["exitCode"].is_null() {
                    "background"
                } else if outcome["details"]["status"] == "needs_decision" {
                    self.phase = "decision";
                    "decision"
                } else { "ok" };
                if let Some(row) = self.rows.front_mut() {
                    if let Some(leaf) = row.calls.iter_mut().rev().find(|l| l.id == *id) {
                        leaf.elapsed = now.saturating_sub(leaf.start);
                        leaf.status = status;
                    }
                    row.end = now;
                }
            }
            TurnEvent::Retry { .. } => self.phase = "retry",
            TurnEvent::PermissionRequest { .. } => self.phase = "approval",
            TurnEvent::Waiting(Some(_)) | TurnEvent::AwaitingBackground { done:false, .. } => self.phase = "waiting",
            TurnEvent::Steer(_) => { self.trace = "steered"; self.learn = "steered"; }
            _ => return,
        }
        self.touch();
    }

    fn finish(&mut self, phase: &'static str) {
        self.phase = phase;
        self.finished = now_ms();
        if let Some(row) = self.rows.front_mut() {
            if row.end == 0 { row.end = self.finished; }
            for leaf in &mut row.calls {
                if leaf.status=="running" { leaf.status="stopped"; }
            }
        }
        self.touch();
    }
}

fn update(f: impl FnOnce(&mut Snapshot)) {
    let _ = CURRENT.try_with(|handle| {
        if let Ok(mut snapshot) = handle.lock() { f(&mut snapshot); }
    });
}

pub(super) fn reason(reason: &'static str) {
    update(|s| { s.trace = reason; s.touch(); });
}

pub(super) fn metric(kind: &str, data: Value) {
    update(|s| {
        let n = |k: &str| data[k].as_u64().unwrap_or(0);
        match kind {
            "flow_checkpoint" => s.checkpoints += 1,
            "flow_dispatch" => { s.batches += 1; if n("calls") > 1 { s.multi += 1; } }
            "flow_foreground" => {
                s.phase = if data["worker"] == "planner" { "planning" } else { "verifying" };
            }
            "flow_definitions" => s.definitions += n("definitions"),
            "flow_script" if data["source"]=="chain" => { s.scripts+=1; s.chains+=1; }
            "flow_isolated" => s.isolated += 1,
            "flow_chain" => s.chained += 1,
            "flow_decide" => { s.decisions += n("groups"); s.reused += n("reused"); }
            "flow_reuse" => s.reuse = if data["kind"]=="script" { "script" } else { "hint" },
            "flow_learn" if data["reason"]=="unrecovered" => s.learn = "unrecovered",
            "flow_learn" if data["kind"]=="evidence" => s.reuse = "prefetch",
            "flow_learn" if data["saved"]==true && data["followSearch"].is_boolean() => {
                s.learn = if data["followSearch"]==true { "follow" } else { "cooldown" };
            }
            "flow_learn" => s.learn = if data["saved"] != true { "unsaved" } else {
                match data["asset"].as_str() {
                    Some("trace") => "trace",
                    Some("evidence") => "evidence",
                    Some("program") => "program",
                    _ => "steps",
                }
            },
            "flow_trace" if data["stage"]=="execute" => {
                if n("automatic") > 0 {
                    s.continuations += 1;
                    if data["ok"] != true { s.incomplete += 1; }
                }
                s.automatic += n("automatic");
                if data["replay"]==true && data["ok"]==true { s.reuse = "trace"; }
                s.trace = if data["ok"] != true { "partial" } else if data["replay"]==true { "replay" }
                    else if data["source"]=="follow" { "follow" } else { "executed" };
            }
            "flow_trace" if data["stage"]=="skip" => s.trace = match data["reason"].as_str() {
                Some("scope_or_size") => "scope",
                Some("verification") => "verification",
                Some("broad") => "broad",
                _ => "unmatched",
            },
            "flow_trace" if data["cooldown"]==true => s.trace = "cooldown",
            _ => return,
        }
        s.touch();
    });
    crate::session_diagnostics::record_metric(kind,data);
}

// Projection savings belong to this request. Never add the same lines again.
pub(super) fn projection(lines: usize, bytes: usize) {
    update(|s| { s.folded=lines as u64; s.bytes=bytes as u64; s.touch(); });
}

struct Guard(Handle);
impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.lock() {
            if s.finished == 0 { s.finish("interrupted"); }
        }
    }
}

pub(in crate::lyra::turn) async fn run(s: &mut Session, input: Option<Value>, sink: Sink<'_>) -> TurnOutcome {
    let mut initial = Snapshot { started: now_ms(), phase:"start", trace:"none", learn:"none", reuse:"none", ..Default::default() };
    initial.touch();
    let handle = Arc::new(Mutex::new(initial));
    let _guard = Guard(handle.clone());
    if let Some(id) = &s.nova_thread_id {
        let mut recent = RECENT.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
        recent.retain(|(key,_)| key != id);
        recent.push_front((id.clone(),handle.clone()));
        recent.truncate(48);
    }
    CURRENT.scope(handle, async {
        let mut forward = |event: TurnEvent| {
            // Token streams and arbitrary output are never copied or locked.
            if !matches!(&event,TurnEvent::TextDelta(_) | TurnEvent::ThinkingDelta(_) | TurnEvent::ToolProgress { .. }) {
                update(|s|s.event(&event));
            }
            sink(event);
        };
        let out = super::super::run_turn_inner(s,input,&mut forward).await;
        update(|s|s.finish(if out.cancelled { "cancelled" } else if out.error.is_some() { "error" }
            else if out.pending_confirmation.is_some() { "approval" } else { "ended" }));
        out
    }).await
}

pub(super) fn inspect(id: &str, revision: u64) -> Option<Value> {
    let handle = RECENT.get()?.lock().ok()?.iter().find(|(key,_)|key==id)?.1.clone();
    let data = {
        let s = handle.lock().ok()?;
        if s.revision == revision { return Some(json!({"unchanged":true})); }
        s.clone()
    };
    Some(json!(data))
}

#[tauri::command]
pub(crate) fn inspect_flow(
    state: tauri::State<'_,crate::AppState>, thread_id: String, revision: u64,
) -> Option<Value> {
    if state.settings.lock().ok()?.effective_lyra_scheduler() != crate::settings::LyraScheduler::Flow { return None; }
    if state.store.lock().ok()?.get(&thread_id).is_none() { return None; }
    inspect(&thread_id,revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_usage_is_token_weighted_and_survives_row_eviction() {
        let mut s=Snapshot::default();
        for i in 0..121 {
            s.row("model",0);
            s.event(&TurnEvent::MessageEnd{usage:json!({
                "generationMs":5,"cacheRead":if i==0 {12000} else {0},
                "input":100,"reasoning":2
            })});
        }
        assert_eq!(s.measured,121);
        assert_eq!((s.model_ms,s.reasoning),(605,242));
        assert_eq!((s.cached_input,s.total_input),(12000,24100));
        assert!(!s.cache_incomplete);
        s.event(&TurnEvent::MessageEnd{usage:json!({"cacheUnknown":true})});
        assert!(s.cache_incomplete);
    }
}
