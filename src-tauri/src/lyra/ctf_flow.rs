//! 编译态事务流微内核（Compiled Transaction Flow, `ctf_flow`）：
//! 把多轮确定性的「读取/检索 → 正则/JSON 提取 → 循环批处理 → 条件分支 → 多文件原子编辑 + 编译校验」
//! 下沉到单轮进程内微内核闭环执行：
//! - **瞬态内存（Ephemeral Scratchpad）**：子步骤庞大的原始输出（DOM、长源码、构建日志）仅存于局部变量表 `vars`，
//!   绝不逐条写入 `Session.history`，避免上下文膨胀提前触发压缩、击穿 `prompt_cache_key` 前缀缓存；
//! - **不可伪造副作用账本（`sideEffectLedger`）**：每一次真实落盘或外部工具写操作（含 `transact_edit` 是否自动回滚）
//!   均由宿主自动记账并随单条精炼 `toolResult` 入史，杜绝模型幻觉或重复重放；
//! - **安全边界零妥协**：完整复用 `ConfirmPolicy` 高风险确认门禁、物理屏幕锁 / `SurfaceLock`、用户抢占接管检测与取消信号。

use crate::lyra::edit as native_edit;
use crate::lyra::tools::{detect_high_risk_action, HighRiskAction, Tool, ToolOutcome};
use crate::lyra::turn::{
    call_tool_for_ctf, desktop_taken_over, extract_tool_payload, inject_host_approved_confirmed,
    outcome_is_soft_error, text_outcome, tools_conflict_for_workspace, ConfirmPolicy, Session,
    TurnEvent, CANCELLED_TEXT, DESKTOP_PAUSED,
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub const TOOL_NAME: &str = "ctf_flow";

const DEFAULT_MAX_CALLS: usize = 32;
const HARD_MAX_CALLS: usize = 64;
const MAX_NESTING_DEPTH: usize = 6;
const MAX_LOOP_ITEMS: usize = 128;
const MAX_RETRY_ATTEMPTS: usize = 16;
const MAX_PARALLEL_FANOUT: usize = 8;

const FLOW_DESCRIPTION: &str = r#"规则已知的多步工具流；save 保存中间值，用 $var.field 传参，return 只取所需结果，副作用账本自动记录。参数未知需判断时先用原生工具。示例（已知 version=数字）：{"steps":[{"op":"call","tool":"read","args":{"path":"index.txt"},"save":"r"},{"op":"extract","from":"$r.text","mode":"regex_first","pattern":"version=([0-9]+)","group":1,"save":"v"},{"op":"return","value":"$v"}]}。"#;

pub fn tool_definition() -> Tool {
    Tool {
        name: TOOL_NAME,
        description: FLOW_DESCRIPTION.into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 64,
                    "description": "顺序 steps。call(tool,args,save?,allow_error?)；parallel(calls:[{tool,args,save?}],save?)；read_slices(items:[path|{path,ranges?,offset?,limit?}],max_bytes?,save?,allow_error?)；for_each(in,item,index?,steps)；if(cond,then,else?)；retry_until(steps,until,max_attempts?,delay_ms?)；extract(from,mode,pattern?,group?,unique?,save)；set(save,value)；transact_edit(files:[{path,edits}],verify?:{command,timeout?},rollback_on_fail?,save?,allow_error?)；assert(cond,message?)；return(value)。cond={var,eq|ne|contains|not_contains|matches|gt|gte|lt|lte|exists|empty} 或 {all|any|not}。",
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": {
                                "type": "string",
                                "enum": [
                                    "call",
                                    "parallel",
                                    "read_slices",
                                    "for_each",
                                    "if",
                                    "retry_until",
                                    "extract",
                                    "set",
                                    "transact_edit",
                                    "assert",
                                    "return"
                                ]
                            },
                            "tool": {"type":"string", "description":"call 的已授权原生工具名"},
                            "args": {"type":"object", "additionalProperties":true, "description":"工具原参数；可用 $var.field"},
                            "save": {"type":"string", "description":"变量名；读结果 r 的文本为 $r.text"},
                            "from": {"description":"extract 来源，如 $r.text；mode=json 可直接解析已保存的完整原生 read 文本"},
                            "mode": {"type":"string", "enum":["regex_all","regex_first","lines_containing","split_lines","json"]},
                            "pattern": {"description":"extract 的正则或匹配字符串"},
                            "allow_error": {"type":"boolean"},
                            "calls": {"type":"array", "maxItems":MAX_PARALLEL_FANOUT,
                                "items":{"type":"object","properties":{"tool":{"type":"string"},"args":{"type":"object","additionalProperties":true},"save":{"type":"string"}},"required":["tool"],"additionalProperties":true}},
                            "value": {"description":"set / return 的值或 $var.field"}
                        },
                        "required": ["op"],
                        "additionalProperties": true
                    }
                },
                "max_calls": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": HARD_MAX_CALLS,
                    "description": "本次事务流允许发起的底层工具调用总配额（默认 32，最大 64）"
                },
                "notes": {
                    "type": "string",
                    "description": "本次事务流的目标简述"
                }
            },
            "required": ["steps"]
        }),
    }
}

pub(crate) struct FlowRunResult {
    pub outcome: ToolOutcome,
    pub pending_confirmation: Option<HighRiskAction>,
}

enum Control {
    Continue,
    Return(Value),
    Trap {
        step_path: String,
        reason: String,
        detail: Value,
    },
    PausedConfirmation(HighRiskAction),
    DesktopTakeover,
    Cancelled,
}

struct FlowState {
    vars: HashMap<String, Value>,
    // Scratch-private provenance; do not add a second copy of source text
    // to the return value, tool receipt, canonical history or model prefix.
    complete_native_reads: HashSet<String>,
    ledger: Vec<Value>,
    calls_used: usize,
    max_calls: usize,
    last_value: Value,
}

impl FlowState {
    fn new(max_calls: usize) -> Self {
        Self {
            vars: HashMap::new(),
            complete_native_reads: HashSet::new(),
            ledger: Vec::new(),
            calls_used: 0,
            max_calls,
            last_value: Value::Null,
        }
    }

    fn save_var(&mut self, key: String, value: Value, complete_native_read: bool) {
        if complete_native_read {
            self.complete_native_reads.insert(key.clone());
        } else {
            // set, extract, loop bindings and any different tool overwrite
            // provenance even when their value happens to equal the old text.
            self.complete_native_reads.remove(&key);
        }
        self.vars.insert(key, value);
    }

    fn record_ledger(&mut self, entry: Value) {
        self.ledger.push(entry);
    }
}

fn is_mutating_tool(name: &str, args: &Value) -> bool {
    match name {
        "edit" | "write" | "bash" | "generate_image" | "edit_image" | "nova_control" => true,
        "mcp" => args.get("op").and_then(Value::as_str) == Some("call"),
        _ if crate::browser::tools::is_tool(name) || crate::jianlai_tools::is_tool(name) => {
            !crate::lyra::turn::is_lock_free_readonly(name, args)
        }
        _ => false,
    }
}

fn summarize_tool_target(name: &str, args: &Value) -> String {
    if let Some(p) = args.get("path").and_then(Value::as_str) {
        return p.to_string();
    }
    if let Some(cmd) = args.get("command").and_then(Value::as_str) {
        let trimmed = cmd.trim();
        let preview: String = trimmed.chars().take(72).collect();
        return if trimmed.chars().count() > 72 {
            format!("{preview}…")
        } else {
            preview
        };
    }
    if name == "mcp" {
        let srv = args.get("server").and_then(Value::as_str).unwrap_or("?");
        let tl = args.get("tool").and_then(Value::as_str).unwrap_or("?");
        let op = args.get("op").and_then(Value::as_str).unwrap_or("?");
        return format!("{srv}/{tl} ({op})");
    }
    if let Some(url) = args.get("url").and_then(Value::as_str) {
        return url.to_string();
    }
    if let Some(notes) = args.get("notes").and_then(Value::as_str) {
        return notes.chars().take(60).collect();
    }
    name.to_string()
}

fn lookup_var_path<'a>(vars: &'a HashMap<String, Value>, expr: &str) -> Option<&'a Value> {
    let trimmed = expr.trim();
    let inner = if let Some(rest) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        rest.trim()
    } else {
        trimmed.strip_prefix('$')?
    };
    if inner.is_empty() {
        return None;
    }
    let mut segs = inner.split(['.', '/']).filter(|s| !s.is_empty());
    let root_name = segs.next()?;
    if root_name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut cur = vars.get(root_name)?;
    for seg in segs {
        match cur {
            Value::Object(map) => cur = map.get(seg)?,
            Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn is_var_ref_token(s: &str) -> bool {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("${").and_then(|x| x.strip_suffix('}')) {
        let name = rest.trim().split(['.', '/']).next().unwrap_or("");
        return !name.is_empty()
            && !name.contains("${")
            && name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    }
    if let Some(rest) = t.strip_prefix('$') {
        if rest.is_empty() || rest.contains(char::is_whitespace) || rest.contains('$') {
            return false;
        }
        let name = rest.split(['.', '/']).next().unwrap_or("");
        return !name.is_empty()
            && name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    }
    false
}

pub(crate) fn interpolate_vars(val: &Value, vars: &HashMap<String, Value>) -> Result<Value, String> {
    match val {
        Value::String(s) => {
            if is_var_ref_token(s) {
                return lookup_var_path(vars, s)
                    .cloned()
                    .ok_or_else(|| format!("事务流变量或字段未定义：{s}"));
            }
            if s.contains("${") {
                let mut out = String::with_capacity(s.len());
                let mut rest = s.as_str();
                while let Some(start) = rest.find("${") {
                    out.push_str(&rest[..start]);
                    let after = &rest[start + 2..];
                    if let Some(end) = after.find('}') {
                        let token = &after[..end];
                        let first = token.trim().split(['.', '/']).next().unwrap_or("");
                        if !first.is_empty()
                            && first
                                .chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                        {
                            let expr = format!("${{{token}}}");
                            let resolved = lookup_var_path(vars, &expr)
                                .ok_or_else(|| format!("事务流内联变量未定义：{expr}"))?;
                            match resolved {
                                Value::String(rs) => out.push_str(rs),
                                Value::Null => {}
                                other => out.push_str(&other.to_string()),
                            }
                            rest = &after[end + 1..];
                            continue;
                        }
                    }
                    out.push_str("${");
                    rest = after;
                }
                out.push_str(rest);
                return Ok(Value::String(out));
            }
            Ok(Value::String(s.clone()))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(interpolate_vars(item, vars)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), interpolate_vars(v, vars)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

fn value_is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn value_as_f64(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

pub(crate) fn eval_cond(cond: &Value, vars: &HashMap<String, Value>) -> Result<bool, String> {
    if let Some(b) = cond.as_bool() {
        return Ok(b);
    }
    let Some(obj) = cond.as_object() else {
        return Err("cond 必须是条件对象或布尔值".into());
    };
    if let Some(all) = obj.get("all") {
        let arr = all.as_array().ok_or("cond.all 必须是数组")?;
        for item in arr {
            if !eval_cond(item, vars)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some(any) = obj.get("any") {
        let arr = any.as_array().ok_or("cond.any 必须是数组")?;
        for item in arr {
            if eval_cond(item, vars)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some(not_c) = obj.get("not") {
        return Ok(!eval_cond(not_c, vars)?);
    }

    let target_opt: Option<Value> = if let Some(var_expr) = obj.get("var") {
        match var_expr {
            Value::String(s) if is_var_ref_token(s) => lookup_var_path(vars, s).cloned(),
            Value::String(s) => lookup_var_path(vars, &format!("${s}")).cloned(),
            other => Some(interpolate_vars(other, vars)?),
        }
    } else if let Some(val_expr) = obj.get("value") {
        interpolate_vars(val_expr, vars).ok()
    } else {
        None
    };

    if let Some(want_exists) = obj.get("exists").and_then(Value::as_bool) {
        let exists = target_opt.as_ref().is_some_and(|v| !v.is_null());
        if exists != want_exists {
            return Ok(false);
        }
    }
    let target = target_opt.unwrap_or(Value::Null);

    if let Some(want_empty) = obj.get("empty").and_then(Value::as_bool) {
        if value_is_empty(&target) != want_empty {
            return Ok(false);
        }
    }
    if let Some(want_ok) = obj.get("ok").and_then(Value::as_bool) {
        let actual_ok = match &target {
            Value::Bool(b) => *b,
            Value::Object(m) => {
                m.get("ok").and_then(Value::as_bool).unwrap_or(true)
                    && m.get("isError").and_then(Value::as_bool) != Some(true)
            }
            _ => !target.is_null(),
        };
        if actual_ok != want_ok {
            return Ok(false);
        }
    }
    if let Some(eq_raw) = obj.get("eq") {
        let rhs = interpolate_vars(eq_raw, vars)?;
        if target != rhs {
            return Ok(false);
        }
    }
    if let Some(ne_raw) = obj.get("ne") {
        let rhs = interpolate_vars(ne_raw, vars)?;
        if target == rhs {
            return Ok(false);
        }
    }
    if let Some(needle_raw) = obj.get("contains") {
        let needle_val = interpolate_vars(needle_raw, vars)?;
        let matched = match (&target, &needle_val) {
            (Value::String(hay), Value::String(n)) => hay.contains(n.as_str()),
            (Value::Array(arr), n) => arr.contains(n),
            (Value::Object(map), Value::String(k)) => map.contains_key(k),
            _ => target.to_string().contains(&needle_val.to_string()),
        };
        if !matched {
            return Ok(false);
        }
    }
    if let Some(needle_raw) = obj.get("not_contains") {
        let needle_val = interpolate_vars(needle_raw, vars)?;
        let matched = match (&target, &needle_val) {
            (Value::String(hay), Value::String(n)) => hay.contains(n.as_str()),
            (Value::Array(arr), n) => arr.contains(n),
            (Value::Object(map), Value::String(k)) => map.contains_key(k),
            _ => target.to_string().contains(&needle_val.to_string()),
        };
        if matched {
            return Ok(false);
        }
    }
    if let Some(pat_raw) = obj.get("matches") {
        let pat_val = interpolate_vars(pat_raw, vars)?;
        let pat = pat_val.as_str().ok_or("cond.matches 必须是正则表达式字符串")?;
        let re = Regex::new(pat).map_err(|e| format!("无效正则 `{pat}`：{e}"))?;
        let hay = match &target {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        if !re.is_match(&hay) {
            return Ok(false);
        }
    }
    for (op, cmp) in [
        ("gt", (true, false, false)),
        ("gte", (true, true, false)),
        ("lt", (false, false, true)),
        ("lte", (false, true, true)),
    ] {
        if let Some(bound_raw) = obj.get(op) {
            let bound_val = interpolate_vars(bound_raw, vars)?;
            let lhs = match &target {
                Value::Array(a) => Some(a.len() as f64),
                other => value_as_f64(other),
            };
            let rhs = value_as_f64(&bound_val);
            let (Some(l), Some(r)) = (lhs, rhs) else {
                return Ok(false);
            };
            let pass = match cmp {
                (true, false, false) => l > r,
                (true, true, false) => l >= r,
                (false, false, true) => l < r,
                (false, true, true) => l <= r,
                _ => false,
            };
            if !pass {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn outcome_to_scratch_value(tool: &str, outcome: &ToolOutcome) -> (Value, Value) {
    let raw_text = outcome
        .content
        .iter()
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let soft_err = outcome_is_soft_error(outcome);
    let as_msg = json!({
        "role": "toolResult",
        "toolName": tool,
        "content": outcome.content,
        "details": outcome.details,
        "isError": outcome.is_error,
    });
    let mut payload = extract_tool_payload(&as_msg);
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("text".to_string())
            .or_insert_with(|| Value::String(raw_text));
        obj.insert("isError".into(), json!(outcome.is_error));
        obj.insert("softError".into(), json!(soft_err));
        let ok = !outcome.is_error
            && !soft_err
            && obj.get("ok").and_then(Value::as_bool).unwrap_or(true);
        obj.insert("ok".into(), json!(ok));
    }
    (payload, as_msg)
}

// Native read renders source as `1|...`, including every trailing empty
// line. Only a full actual success with the original numbered form can
// produce the scratch-private marker. This is data decoding, NOT a typed
// path capability; all subsequent CTF tools retain their existing checks.
fn complete_native_read(tool: &str, args: &Value, outcome: &ToolOutcome, ok: bool) -> bool {
    tool == "read" && ok && !outcome.is_error && outcome.details.is_none()
        && args.as_object().is_some_and(|fields| fields.keys().all(|k|
            matches!(k.as_str(), "path" | "offset" | "limit" | "_hostApprovedConfirmed")))
        && crate::lyra::read::default_text_window(args)
        && args["path"].as_str().is_some_and(|path| !path.is_empty())
        && outcome.content.len() == 1 && outcome.content[0]["type"] == "text"
        && outcome.content[0]["text"].is_string()
}

fn unnumber_complete_read(text: &str) -> Option<String> {
    // The native renderer uses UTF-8 lossy decode for generic text. A
    // replacement character, omitted ranges, truncation/footer, or non-
    // sequential numbering is not unambiguous complete JSON evidence.
    if text.contains('\u{fffd}') || text.len() > crate::lyra::prompt::TOOL_OUTPUT_CONTEXT_MAX_BYTES {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        let (number, body) = line.split_once('|')?;
        if number != (i + 1).to_string() { return None; }
        if i > 0 { out.push('\n'); }
        out.push_str(body);
    }
    Some(out)
}

fn saved_native_read_text<'a>(from: &'a Value, state: &FlowState) -> Option<&'a str> {
    let token = from.as_str()?;
    let expr = token.strip_prefix("${").and_then(|s| s.strip_suffix('}'))
        .or_else(|| token.strip_prefix('$'))?;
    let name = expr.strip_suffix(".text")?;
    state.complete_native_reads.contains(name).then_some(name)
}

fn run_extract(step: &Value, state: &FlowState) -> Result<Value, String> {
    let vars = &state.vars;
    let from_raw = step.get("from").ok_or("extract 缺少 from")?;
    let source_val = interpolate_vars(from_raw, vars)?;
    let source_text = match &source_val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mode = step
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("regex_all");
    let unique = step.get("unique").and_then(Value::as_bool).unwrap_or(false);
    let dedup = |items: Vec<Value>| -> Vec<Value> {
        if !unique {
            return items;
        }
        let mut out = Vec::new();
        for item in items {
            if !out.contains(&item) {
                out.push(item);
            }
        }
        out
    };
    match mode {
        "json" => match serde_json::from_str::<Value>(&source_text) {
            Ok(value) => Ok(value), // Existing ordinary JSON behavior unchanged.
            Err(original) => {
                if saved_native_read_text(from_raw, state).is_some() {
                    if let Some(text) = unnumber_complete_read(&source_text) {
                        return crate::lyra::read::parse_complete_ctf_json(&text)
                            .map_err(|e| format!("extract(mode=json) 完整 read JSON 解析失败：{e}"));
                    }
                }
                Err(format!("extract(mode=json) 解析失败：{original}"))
            }
        },
        "split_lines" => {
            let lines: Vec<Value> = source_text
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty())
                .map(|l| Value::String(l.to_string()))
                .collect();
            Ok(Value::Array(dedup(lines)))
        }
        "lines_containing" => {
            let pat_val = interpolate_vars(
                step.get("pattern").ok_or("extract(lines_containing) 缺少 pattern")?,
                vars,
            )?;
            let needle = pat_val.as_str().ok_or("pattern 必须是字符串")?;
            let lines: Vec<Value> = source_text
                .lines()
                .filter(|l| l.contains(needle))
                .map(|l| Value::String(l.to_string()))
                .collect();
            Ok(Value::Array(dedup(lines)))
        }
        "regex_first" | "regex_all" => {
            let pat_val = interpolate_vars(
                step.get("pattern")
                    .or_else(|| step.get("regex"))
                    .ok_or("extract 缺少 pattern/regex")?,
                vars,
            )?;
            let pat = pat_val.as_str().ok_or("pattern 必须是字符串")?;
            let re = Regex::new(pat).map_err(|e| format!("extract 正则无效 `{pat}`：{e}"))?;
            let group = step.get("group").and_then(Value::as_u64).unwrap_or(0) as usize;
            if mode == "regex_first" {
                let found = re
                    .captures(&source_text)
                    .and_then(|cap| cap.get(group))
                    .map(|m| Value::String(m.as_str().to_string()))
                    .unwrap_or(Value::Null);
                Ok(found)
            } else {
                let matches: Vec<Value> = re
                    .captures_iter(&source_text)
                    .filter_map(|cap| cap.get(group).map(|m| Value::String(m.as_str().to_string())))
                    .collect();
                Ok(Value::Array(dedup(matches)))
            }
        }
        other => Err(format!("未知的 extract.mode：{other}")),
    }
}

fn validate_subtool_allowed(s: &Session, tool_name: &str) -> Result<(), String> {
    if matches!(
        tool_name,
        TOOL_NAME
            | "switch_scene"
            | "change_working_directory"
            | "spawn_agent"
            | "interrupt_agent"
            | "wait_agent"
            | "compress"
            | "decompress"
    ) {
        return Err(format!(
            "工具 `{tool_name}` 涉及会话级上下文/场景/分身拓扑变更，不能嵌套在 ctf_flow 内调用"
        ));
    }
    if !s.tools.iter().any(|t| t.name == tool_name) {
        return Err(format!("当前会话未授权工具：{tool_name}"));
    }
    Ok(())
}

type FlowSink<'a> = &'a mut (dyn FnMut(TurnEvent) + Send);

async fn invoke_single_subtool(
    s: &mut Session,
    flow_call_id: &str,
    step_path: &str,
    tool_name: &str,
    mut effective_args: Value,
    state: &mut FlowState,
    on_event: FlowSink<'_>,
) -> Result<(Value, ToolOutcome, bool, bool), Control> {
    if s.cancelled.load(Ordering::SeqCst) {
        return Err(Control::Cancelled);
    }
    if let Err(err) = validate_subtool_allowed(s, tool_name) {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: err,
            detail: Value::Null,
        });
    }
    if state.calls_used >= state.max_calls {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: format!(
                "已达到本次 CTF 的工具调用上限（max_calls={}），请在核对进展后按需继续",
                state.max_calls
            ),
            detail: Value::Null,
        });
    }

    // Enforce layered high-risk confirmation policy identically to outer `turn.rs`.
    let high_risk = if !matches!(s.confirm_policy, ConfirmPolicy::Off) {
        detect_high_risk_action(tool_name, &effective_args)
    } else {
        None
    };
    if let Some(action) = high_risk {
        match &mut s.confirm_policy {
            ConfirmPolicy::Off => {
                inject_host_approved_confirmed(&mut effective_args);
            }
            ConfirmPolicy::Ui { allow_session } => {
                let approved = if allow_session.load(Ordering::SeqCst) {
                    Some("session".to_string())
                } else {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    on_event(TurnEvent::PermissionRequest {
                        id: flow_call_id.to_string(),
                        permission: action.summary.clone(),
                        metadata: json!({
                            "tool": action.tool,
                            "reason": action.reason,
                            "confirmToken": action.confirm_token,
                            "flowStep": step_path,
                            "arguments": &effective_args,
                        }),
                        reply: tx,
                    });
                    tokio::select! {
                        res = rx => res.ok(),
                        _ = crate::lyra::provider::wait_cancelled(&s.cancelled) => None,
                    }
                };
                match approved.as_deref() {
                    Some("session") => {
                        allow_session.store(true, Ordering::SeqCst);
                        inject_host_approved_confirmed(&mut effective_args);
                    }
                    Some("once") => {
                        inject_host_approved_confirmed(&mut effective_args);
                    }
                    None if s.cancelled.load(Ordering::SeqCst) => {
                        return Err(Control::Cancelled);
                    }
                    _ => {
                        return Err(Control::Trap {
                            step_path: step_path.to_string(),
                            reason: format!(
                                "用户拒绝了高风险操作（{}），本步骤未执行",
                                action.reason
                            ),
                            detail: json!({ "tool": tool_name, "rejected": true }),
                        });
                    }
                }
            }
            ConfirmPolicy::McpPause {
                allow_session,
                approved_token,
            } => {
                if *allow_session {
                    inject_host_approved_confirmed(&mut effective_args);
                } else if approved_token.as_deref() == Some(action.confirm_token.as_str()) {
                    *approved_token = None;
                    inject_host_approved_confirmed(&mut effective_args);
                } else {
                    return Err(Control::PausedConfirmation(action));
                }
            }
        }
    } else if matches!(s.confirm_policy, ConfirmPolicy::Off) {
        inject_host_approved_confirmed(&mut effective_args);
    }

    state.calls_used += 1;
    let seq = state.calls_used;
    let target_summary = summarize_tool_target(tool_name, &effective_args);
    on_event(TurnEvent::ToolProgress {
        id: flow_call_id.to_string(),
        output: format!("[CTF #{seq} {step_path}] {tool_name} ({target_summary})"),
    });

    let sub_call_id = format!("{flow_call_id}-f{seq}");
    let outcome = call_tool_for_ctf(s, &sub_call_id, tool_name, &effective_args).await;
    let (scratch, as_msg) = outcome_to_scratch_value(tool_name, &outcome);
    let takeover = desktop_taken_over(&as_msg);
    let ok = scratch["ok"].as_bool().unwrap_or(!outcome.is_error);

    if is_mutating_tool(tool_name, &effective_args) {
        state.record_ledger(json!({
            "seq": seq,
            "step": step_path,
            "tool": tool_name,
            "target": target_summary,
            "ok": ok,
            "isError": outcome.is_error,
        }));
    }
    if !crate::lyra::turn::advisor_gate::protected(s)&&matches!(tool_name, "read" | "edit" | "write") && !outcome.is_error {
        s.context.record_project_file_hit(&s.cwd, &effective_args);
    }
    if takeover {
        return Err(Control::DesktopTakeover);
    }
    let complete_read = complete_native_read(tool_name, &effective_args, &outcome, ok);
    Ok((scratch, outcome, ok, complete_read))
}

const DEFAULT_READ_SLICES_MAX_BYTES: usize = 32 * 1024;
const HARD_READ_SLICES_MAX_BYTES: usize = 64 * 1024;
const MAX_SLICES_PER_FILE: usize = 16;

fn run_read_slices(
    s: &mut Session,
    flow_call_id: &str,
    step_path: &str,
    step: &Value,
    state: &mut FlowState,
    on_event: FlowSink<'_>,
) -> Result<Value, Control> {
    if s.cancelled.load(Ordering::SeqCst) {
        return Err(Control::Cancelled);
    }
    if !s.tools.iter().any(|t| t.name == "read") {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "当前会话未授权 read 工具，不能执行 read_slices".into(),
            detail: Value::Null,
        });
    }
    let allow_error = step
        .get("allow_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_bytes = step
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1024, HARD_READ_SLICES_MAX_BYTES))
        .unwrap_or(DEFAULT_READ_SLICES_MAX_BYTES);
    let Some(items_raw) = step.get("items").or_else(|| step.get("files")) else {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "op=read_slices 缺少 items 数组".into(),
            detail: Value::Null,
        });
    };
    let items_val = interpolate_vars(items_raw, &state.vars).map_err(|reason| Control::Trap {
        step_path: step_path.to_string(),
        reason,
        detail: Value::Null,
    })?;
    let Some(items) = items_val.as_array().filter(|a| !a.is_empty()) else {
        if allow_error {
            return Ok(json!({ "ok": true, "filesRead": 0, "truncated": false, "text": "", "files": [] }));
        }
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "op=read_slices 的 items 必须是非空数组".into(),
            detail: Value::Null,
        });
    };
    if items.len() > 32 {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "op=read_slices 单次最多读取 32 个文件项".into(),
            detail: Value::Null,
        });
    }
    let scoped_root=crate::lyra::turn::advisor_gate::selected_root(s).map_err(|reason|Control::Trap{
        step_path:step_path.to_string(),reason,detail:Value::Null
    })?;
    let canon_root=if scoped_root.is_none(){
        Some(dunce::canonicalize(&s.cwd).map_err(|_|Control::Trap{
            step_path:step_path.to_string(),reason:"无法解析当前工作目录".into(),detail:Value::Null
        })?)
    }else{None};


    on_event(TurnEvent::ToolProgress {
        id: flow_call_id.to_string(),
        output: format!("[CTF {step_path}] read_slices ({} files)", items.len()),
    });

    let mut combined = String::new();
    let mut file_summaries = Vec::with_capacity(items.len());
    let mut files_read = 0usize;
    let mut truncated = false;

    for (idx, item) in items.iter().enumerate() {
        if state.calls_used >= state.max_calls {
            return Err(Control::Trap {
                step_path: format!("{step_path}.items[{idx}]"),
                reason: format!("已达到本次 CTF 的工具调用上限（max_calls={}）", state.max_calls),
                detail: Value::Null,
            });
        }
        let raw_path = item
            .as_str()
            .or_else(|| item.get("path").and_then(Value::as_str))
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let Some(rel_path) = raw_path else {
            if allow_error {
                continue;
            }
            return Err(Control::Trap {
                step_path: format!("{step_path}.items[{idx}]"),
                reason: "read_slices 项缺少有效 path".into(),
                detail: Value::Null,
            });
        };

        let (read_result,display_rel)=if let Some(root)=scoped_root.as_ref(){
            let path=match crate::lyra::turn::advisor_gate::scoped_relative(root,rel_path,false){
                Ok(path)=>path,
                Err(reason)=>{
                    if allow_error{file_summaries.push(json!({"path":rel_path,"ok":false,"error":reason}));continue;}
                    return Err(Control::Trap{step_path:format!("{step_path}.items[{idx}]"),reason,detail:Value::Null});
                }
            };
            state.calls_used+=1;
            (crate::lyra::read::advisor_read_bytes(root,&path,8*1024*1024),path)
        }else{
        let norm_rel = if cfg!(windows) {
            std::borrow::Cow::Borrowed(rel_path)
        } else {
            std::borrow::Cow::Owned(rel_path.replace('\\', "/"))
        };
        let resolved = match crate::lyra::read::resolve_read_path(&s.cwd, &norm_rel) {
            Ok(p) => p,
            Err(err) => {
                if allow_error {
                    file_summaries.push(json!({ "path": rel_path, "ok": false, "error": err }));
                    continue;
                }
                return Err(Control::Trap {
                    step_path: format!("{step_path}.items[{idx}]"),
                    reason: err,
                    detail: json!({ "path": rel_path }),
                });
            }
        };
        let Ok(canon_file) = dunce::canonicalize(&resolved) else {
            if allow_error {
                continue;
            }
            return Err(Control::Trap {
                step_path: format!("{step_path}.items[{idx}]"),
                reason: format!("无法解析文件路径：{rel_path}"),
                detail: Value::Null,
            });
        };
        if !canon_file.starts_with(canon_root.as_ref().expect("ordinary root")) {
            if allow_error {
                file_summaries.push(json!({ "path": rel_path, "ok": false, "error": "outside_cwd" }));
                continue;
            }
            return Err(Control::Trap {
                step_path: format!("{step_path}.items[{idx}]"),
                reason: format!("read_slices 仅允许读取当前工作目录内文件：{rel_path}"),
                detail: Value::Null,
            });
        }

        state.calls_used += 1;
        let display_rel=canon_file.strip_prefix(canon_root.as_ref().expect("ordinary root"))
            .unwrap_or(&canon_file).to_string_lossy().replace('\\',"/");
        (std::fs::read(&canon_file).map_err(|e|e.to_string()),display_rel)
        };
        let bytes=match read_result {
            Ok(b) if !b.contains(&0) => b,
            Ok(_) => {
                if allow_error {
                    file_summaries.push(json!({ "path": rel_path, "ok": false, "error": "binary_file" }));
                    continue;
                }
                return Err(Control::Trap {
                    step_path: format!("{step_path}.items[{idx}]"),
                    reason: format!("read_slices 不支持二进制文件：{rel_path}"),
                    detail: Value::Null,
                });
            }
            Err(e) => {
                if allow_error {
                    file_summaries.push(json!({ "path": rel_path, "ok": false, "error": e.to_string() }));
                    continue;
                }
                return Err(Control::Trap {
                    step_path: format!("{step_path}.items[{idx}]"),
                    reason: format!("读取 `{rel_path}` 失败：{e}"),
                    detail: Value::Null,
                });
            }
        };

        let text = String::from_utf8_lossy(&bytes);
        let all_lines: Vec<&str> = text.split('\n').collect();
        let total = all_lines.len().max(1);

        let mut intervals: Vec<(usize, usize)> = Vec::new();
        if let Some(ranges) = item.get("ranges").and_then(Value::as_array).filter(|a| !a.is_empty()) {
            for r in ranges.iter().take(MAX_SLICES_PER_FILE) {
                let pair = if let Some(arr) = r.as_array() {
                    if arr.len() >= 2 {
                        Some((
                            arr[0].as_u64().unwrap_or(1) as usize,
                            arr[1].as_u64().unwrap_or(1) as usize,
                        ))
                    } else {
                        None
                    }
                } else if r.is_object() {
                    let st = r
                        .get("start")
                        .or_else(|| r.get("offset"))
                        .and_then(Value::as_u64)
                        .unwrap_or(1) as usize;
                    let en = r
                        .get("end")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize)
                        .unwrap_or_else(|| {
                            let lim = r.get("limit").and_then(Value::as_u64).unwrap_or(120) as usize;
                            st.saturating_add(lim.saturating_sub(1))
                        });
                    Some((st, en))
                } else {
                    None
                };
                if let Some((a, b)) = pair {
                    let st = a.max(1).min(total);
                    let en = b.max(st).min(total);
                    intervals.push((st, en));
                }
            }
        } else {
            let st = item
                .get("offset")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(1)
                .max(1)
                .min(total);
            let lim = item
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(200)
                .max(1);
            let en = st.saturating_add(lim.saturating_sub(1)).min(total);
            intervals.push((st, en));
        }

        if intervals.is_empty() {
            intervals.push((1, total.min(200)));
        }
        intervals.sort_by_key(|&(a, _)| a);
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(intervals.len());
        for (a, b) in intervals {
            if let Some(last) = merged.last_mut() {
                if a <= last.1.saturating_add(1) {
                    last.1 = last.1.max(b);
                    continue;
                }
            }
            merged.push((a, b));
        }

        if scoped_root.is_none()&&!crate::lyra::turn::advisor_gate::protected(s){
            s.context.record_project_file_hit(&s.cwd, &json!({ "path": display_rel }));
        }
        files_read += 1;

        let mut file_slice_text = String::new();
        for &(st, en) in &merged {
            let header = format!("--- {display_rel}:{st}-{en} (total {total} lines) ---\n");
            if combined.len() + file_slice_text.len() + header.len() > max_bytes {
                truncated = true;
                break;
            }
            file_slice_text.push_str(&header);
            for (offset_idx, raw_line) in all_lines[(st - 1)..en].iter().enumerate() {
                let row = format!("{}|{}\n", st + offset_idx, raw_line.trim_end_matches('\r'));
                if combined.len() + file_slice_text.len() + row.len() > max_bytes {
                    truncated = true;
                    break;
                }
                file_slice_text.push_str(&row);
            }
            if truncated {
                break;
            }
        }
        if !combined.is_empty() && !file_slice_text.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&file_slice_text);
        file_summaries.push(json!({
            "path": display_rel,
            "ok": true,
            "totalLines": total,
            "ranges": merged.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>(),
        }));
        if truncated {
            break;
        }
    }

    Ok(json!({
        "ok": true,
        "filesRead": files_read,
        "truncated": truncated,
        "text": combined,
        "files": file_summaries,
    }))
}

/// A failed transaction can leave real changes behind. Inspect only the
/// already-authorized, attempted files using their original bounded backups.
/// Never take a whole-workspace snapshot or mistake an unknown rollback for
/// a confirmed original/changed file.
fn record_transaction_remainder(
    s: &Session,
    root: Option<&crate::lyra::read::AdvisorRoot>,
    backups: &[(String, PathBuf, Vec<u8>)],
    attempted: usize,
    restored: bool,
) {
    if restored { return; }
    let Some(root)=root else{
        let uncertain=backups.iter().take(attempted).map(|(path,_,_)|path.clone()).collect::<Vec<_>>();
        crate::lyra::turn::advisor_gate::unsettled_transaction(s,&[],&uncertain);return;
    };
    let mut changed=Vec::new();
    let mut uncertain=Vec::new();
    for (rel,_,original) in backups.iter().take(attempted){
        match crate::lyra::read::advisor_read_bytes(root,rel,original.len() as u64){
            Ok(now) if now==*original=>{},
            Ok(_)=>changed.push(rel.clone()),
            Err(error) if error=="实际文件超过有界读取范围"||crate::lyra::read::advisor_path_missing(root,rel)=>changed.push(rel.clone()),
            Err(_)=>uncertain.push(rel.clone()),
        }
    }
    crate::lyra::turn::advisor_gate::unsettled_transaction(s,&changed,&uncertain);
}

async fn run_transact_edit(
    s: &mut Session,
    flow_call_id: &str,
    step_path: &str,
    step: &Value,
    state: &mut FlowState,
    on_event: FlowSink<'_>,
) -> Result<Value, Control> {
    if s.cancelled.load(Ordering::SeqCst) {
        return Err(Control::Cancelled);
    }
    if s.read_only || s.shell.is_none() {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "当前为只读/计划模式，transact_edit 不可用".into(),
            detail: Value::Null,
        });
    }
    let files_raw = step.get("files").ok_or_else(|| Control::Trap {
        step_path: step_path.to_string(),
        reason: "transact_edit 缺少 files 数组".into(),
        detail: Value::Null,
    })?;
    let files_val = interpolate_vars(files_raw, &state.vars).map_err(|reason| Control::Trap {
        step_path: step_path.to_string(),
        reason,
        detail: Value::Null,
    })?;
    let Some(files) = files_val.as_array().filter(|a| !a.is_empty()) else {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: "transact_edit.files 必须是非空数组".into(),
            detail: Value::Null,
        });
    };
    let allow_error = step.get("allow_error").and_then(Value::as_bool).unwrap_or(false);
    let rollback_on_fail = step
        .get("rollback_on_fail")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    // The host-authorized transaction checks every actual interpolated target
    // before any backup file read. This is a no-follow path capability, not
    // ambient canonicalization followed by a late scope check.
    let actual_paths=files.iter().map(|item|item.get("path").and_then(Value::as_str).filter(|p|!p.trim().is_empty()).map(str::to_owned))
        .collect::<Option<Vec<_>>>().ok_or_else(||Control::Trap{step_path:step_path.to_string(),reason:"transact_edit 每项需要实际 path".into(),detail:Value::Null})?;
    let scoped_root=crate::lyra::turn::advisor_gate::record_transaction(s,&actual_paths,files).map_err(|reason|Control::Trap{
        step_path:step_path.to_string(),reason,detail:Value::Null
    })?;
    let mut scoped_bytes=8*1024*1024u64;
    // 1. Snapshot original file bytes for atomic rollback & reject duplicate file targets in one tx.
    let mut backups: Vec<(String, PathBuf, Vec<u8>)> = Vec::with_capacity(files.len());
    for (idx, item) in files.iter().enumerate() {
        let Some(rel_path) = item.get("path").and_then(Value::as_str).filter(|p| !p.trim().is_empty()) else {
            return Err(Control::Trap {
                step_path: format!("{step_path}.files[{idx}]"),
                reason: "transact_edit 每项必须包含非空 path".into(),
                detail: Value::Null,
            });
        };
        if item.get("edits").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            return Err(Control::Trap {
                step_path: format!("{step_path}.files[{idx}]"),
                reason: format!("transact_edit 文件 `{rel_path}` 缺少非空 edits 数组"),
                detail: Value::Null,
            });
        }
        let (stored_path,canon,original)=if let Some(root)=scoped_root.as_ref(){
            let path=crate::lyra::turn::advisor_gate::scoped_relative(root,rel_path,false).map_err(|reason|Control::Trap{
                step_path:format!("{step_path}.files[{idx}]"),reason,detail:Value::Null
            })?;
            let target=root.path().join(&path);
            let data=crate::lyra::read::advisor_read_bytes(root,&path,scoped_bytes).map_err(|reason|Control::Trap{
                step_path:format!("{step_path}.files[{idx}]"),reason,detail:Value::Null
            })?;
            scoped_bytes=scoped_bytes.checked_sub(data.len() as u64).ok_or_else(||Control::Trap{
                step_path:step_path.to_string(),reason:"事务的真实文件备份超出安全上限".into(),detail:Value::Null
            })?;
            (path,target,data)
        }else{
            // The unconfigured legacy transaction keeps its original behavior.
            let target=if PathBuf::from(rel_path).is_absolute(){PathBuf::from(rel_path)}else{s.cwd.join(rel_path)};
            let canon=dunce::canonicalize(&target).unwrap_or_else(|_|target.clone());
            if backups.iter().any(|(_,existing,_)|*existing==canon){
                return Err(Control::Trap{
                    step_path:format!("{step_path}.files[{idx}]"),
                    reason:format!("transact_edit 中同一文件 `{rel_path}` 出现多次，请合并到同一 edits 数组中"),
                    detail:Value::Null
                });
            }
            let data=std::fs::read(&canon).map_err(|e|Control::Trap{
                step_path:format!("{step_path}.files[{idx}]"),reason:format!("无法读取待编辑文件 `{rel_path}`：{e}"),detail:Value::Null
            })?;
            (rel_path.to_owned(),canon,data)
        };
        if backups.iter().any(|(_,existing,_)|*existing==canon){
            return Err(Control::Trap{step_path:format!("{step_path}.files[{idx}]"),
                reason:format!("transact_edit 中同一文件 `{rel_path}` 出现多次，请合并到同一 edits 数组中"),detail:Value::Null});
        }
        backups.push((stored_path,canon,original));
    }
    let restore_backups = |backups: &[(String, PathBuf, Vec<u8>)], touched: usize| -> bool {
        let mut restored=true;
        for (rel,path,bytes) in backups.iter().take(touched){
            if let Some(root)=scoped_root.as_ref(){
                if native_edit::write_verified(root,rel,bytes,false).is_err(){restored=false;}
            }else if std::fs::write(path,bytes).is_err(){restored=false;}
        }
        restored
    };

    if state.calls_used >= state.max_calls {
        return Err(Control::Trap {
            step_path: step_path.to_string(),
            reason: format!("已达到本次 CTF 的工具调用上限（max_calls={}）", state.max_calls),
            detail: Value::Null,
        });
    }
    state.calls_used += 1;
    let tx_seq = state.calls_used;
    let file_names: Vec<String> = backups.iter().map(|(p, _, _)| p.clone()).collect();
    on_event(TurnEvent::ToolProgress {
        id: flow_call_id.to_string(),
        output: format!(
            "[CTF #{tx_seq} {step_path}] transact_edit ({} files: {})",
            file_names.len(),
            file_names.join(", ")
        ),
    });

    // 2. Apply edits across all files; atomic rollback if any hunk fails.
    let mut touched = 0usize;
    let mut edit_messages = Vec::with_capacity(files.len());
    let mut changed_paths=Vec::new();
    for (idx, item) in files.iter().enumerate() {
        let rel_path = backups[idx].0.clone();
        let edits = item["edits"].clone();
        let cwd = s.cwd.clone();
        let scoped=scoped_root.clone();
        let attempted=crate::lyra::turn::advisor_gate::native_transaction_still_authorized(s)
            &&!scoped.as_ref().is_some_and(|root|!crate::lyra::turn::advisor_gate::transaction_still_current(s,root));
        let res=if !attempted{
            Err("当前真实授权已变化；未执行其余事务修改".into())
        }else{
            tokio::task::spawn_blocking(move||match scoped{
                Some(root)=>native_edit::edit_verified(&root,&rel_path,edits),
                None=>native_edit::edit(&cwd,&rel_path,edits)
            }).await.map_err(|e|format!("edit 线程异常：{e}")).and_then(|r|r)
        };
        match res {
            Ok(val) => {
                touched = idx + 1;
                if val["details"]["hostChanged"]==true{changed_paths.push(backups[idx].0.clone());}
                if scoped_root.is_none()&&!crate::lyra::turn::advisor_gate::protected(s){
                    s.context.record_project_file_hit(&s.cwd, &json!({ "path": backups[idx].0 }));
                }
                edit_messages.push(
                    val.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("ok")
                        .to_string(),
                );
            }
            Err(err) => {
                let prior_restored=restore_backups(&backups,touched);
                // The rejected file may itself have been partially written.
                // Do not claim atomic rollback unless actual bytes still equal
                // its scoped original; never follow a changed alias to repair.
                let failed_unchanged=scoped_root.as_ref().is_none_or(|root|{
                    crate::lyra::read::advisor_read_bytes(root,&backups[idx].0,8*1024*1024).ok().as_ref()==Some(&backups[idx].2)
                });
                let restored=prior_restored&&failed_unchanged;
                if attempted {
                    record_transaction_remainder(s,scoped_root.as_deref(),&backups,idx+1,restored);
                }else if !prior_restored{
                    // The rejected file was never touched; the preceding edit
                    // results are real, but their attempted rollback is unknown.
                    crate::lyra::turn::advisor_gate::unsettled_transaction(s,&[],&changed_paths);
                }
                state.record_ledger(json!({
                    "seq": tx_seq,
                    "step": step_path,
                    "tool": "transact_edit",
                    "files": file_names,
                    "ok": false,
                    "rolledBack": restored,
                    "failedFile": backups[idx].0,
                }));
                let payload = json!({
                    "ok": false,
                    "isError": true,
                    "rolledBack": restored,
                    "failedFile": backups[idx].0,
                    "error": err,
                });
                if allow_error {
                    return Ok(payload);
                }
                return Err(Control::Trap {
                    step_path: format!("{step_path}.files[{idx}]"),
                    reason: if restored {format!("transact_edit 在 `{}` 匹配失败，已原子回滚全部文件：{err}", backups[idx].0)}
                        else{format!("transact_edit 在 `{}` 修改失败，回滚尚未确认：{err}", backups[idx].0)},
                    detail: payload,
                });
            }
        }
    }

    // 3. Optional inline verification command (e.g. `cargo check` / `npm test`).
    if let Some(verify_raw) = step.get("verify").filter(|v| !v.is_null()) {
        let verify_val = interpolate_vars(verify_raw, &state.vars).map_err(|reason| {
            let restored=rollback_on_fail&&restore_backups(&backups,backups.len());
            if rollback_on_fail{
                record_transaction_remainder(s,scoped_root.as_deref(),&backups,touched,restored);
            }else{
                crate::lyra::turn::advisor_gate::completed_transaction(s,&changed_paths);
            }
            Control::Trap {
                step_path:format!("{step_path}.verify"),
                reason,
                detail:if scoped_root.is_some(){json!({"rolledBack":restored})}else{Value::Null},
            }
        })?;
        let cmd_opt = verify_val
            .as_str()
            .map(str::to_string)
            .or_else(|| {
                verify_val
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|c| !c.trim().is_empty());
        if let Some(command) = cmd_opt {
            let timeout = verify_val
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(120);
            let bash_args = json!({ "command": command, "timeout": timeout });
            let (mut verify_scratch, _, mut verify_ok, _) = invoke_single_subtool(
                s,
                flow_call_id,
                &format!("{step_path}.verify"),
                "bash",
                bash_args,
                state,
                on_event,
            )
            .await.map_err(|error|{
                // Subtool interrupted/trapped after already applying edits.
                // Do not start any new file reads on cancellation/revocation.
                crate::lyra::turn::advisor_gate::unsettled_transaction(s,&changed_paths,&changed_paths);
                error
            })?;
            // 若校验命令（如 cargo check / cargo test）超过 10 秒前台阈值转后台，仍在 timeout 窗口内同步轮询到真实结束。
            if let Some(job_id) = verify_scratch.get("jobId").and_then(Value::as_u64) {
                loop {
                    if s.cancelled.load(Ordering::SeqCst) {
                        crate::lyra::turn::advisor_gate::unsettled_transaction(s,&changed_paths,&changed_paths);
                        return Err(Control::Cancelled);
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let poll_out = crate::lyra::tools::execute(
                        &s.cwd,
                        "bash_poll",
                        &json!({ "job_id": job_id }),
                        s.shell.as_ref(),
                        s.archive_dir.as_deref(),
                        &format!("{flow_call_id}-txpoll-{job_id}"),
                        Some(&s.cancelled),
                        &s.session_id,
                        None,
                    )
                    .await;
                    let still_running = poll_out
                        .details
                        .as_ref()
                        .and_then(|d| d.get("running"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    if !still_running {
                        let (polled_scratch, _) = outcome_to_scratch_value("bash_poll", &poll_out);
                        verify_ok = polled_scratch["ok"].as_bool().unwrap_or(!poll_out.is_error);
                        verify_scratch = polled_scratch;
                        break;
                    }
                }
            }
            let backgrounded = verify_scratch.get("jobId").is_some();
            if !verify_ok || backgrounded {
                let rolled_back=rollback_on_fail&&!backgrounded&&restore_backups(&backups,backups.len());
                state.record_ledger(json!({
                    "seq": tx_seq,
                    "step": step_path,
                    "tool": "transact_edit",
                    "files": file_names,
                    "ok": false,
                    "rolledBack": rolled_back,
                    "verifyFailed": !backgrounded,
                    "verifyBackgrounded": backgrounded,
                }));
                let err_text = verify_scratch
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("验证未通过")
                    .to_string();
                let payload = json!({
                    "ok": false,
                    "isError": true,
                    "rolledBack": rolled_back,
                    "files": file_names,
                    "exitCode": verify_scratch.get("exitCode"),
                    "verifyOutput": err_text,
                });
                if backgrounded {
                    crate::lyra::turn::advisor_gate::unsettled_transaction(s,&changed_paths,&changed_paths);
                }else if rollback_on_fail {
                    record_transaction_remainder(s,scoped_root.as_deref(),&backups,touched,rolled_back);
                }else{
                    crate::lyra::turn::advisor_gate::completed_transaction(s,&changed_paths);
                }
                if allow_error {
                    return Ok(payload);
                }
                let why = if backgrounded {
                    "transact_edit.verify 命令超过前台等待窗口转入后台，无法在事务内同步断言完成".to_string()
                } else if rolled_back {
                    format!("transact_edit 验证未通过，已自动回滚修改文件：\n{err_text}")
                } else {
                    format!("transact_edit 验证未通过（保留修改以便继续修复）：\n{err_text}")
                };
                return Err(Control::Trap {
                    step_path: format!("{step_path}.verify"),
                    reason: why,
                    detail: payload,
                });
            }
            crate::lyra::turn::advisor_gate::completed_transaction(s,&changed_paths);
            state.record_ledger(json!({
                "seq": tx_seq,
                "step": step_path,
                "tool": "transact_edit",
                "files": file_names,
                "ok": true,
                "rolledBack": false,
                "verified": true,
            }));
            return Ok(json!({
                "ok": true,
                "isError": false,
                "rolledBack": false,
                "files": file_names,
                "verified": true,
                "exitCode": verify_scratch.get("exitCode").cloned().unwrap_or(json!(0)),
                "verifyOutput": verify_scratch.get("text").cloned().unwrap_or(Value::Null),
            }));
        }
    }

    crate::lyra::turn::advisor_gate::completed_transaction(s,&changed_paths);
    state.record_ledger(json!({
        "seq": tx_seq,
        "step": step_path,
        "tool": "transact_edit",
        "files": file_names,
        "ok": true,
        "rolledBack": false,
    }));
    Ok(json!({
        "ok": true,
        "isError": false,
        "rolledBack": false,
        "files": file_names,
        "edits": edit_messages,
    }))
}

fn execute_block<'a>(
    s: &'a mut Session,
    flow_call_id: &'a str,
    steps: &'a [Value],
    prefix: String,
    depth: usize,
    state: &'a mut FlowState,
    on_event: FlowSink<'a>,
) -> Pin<Box<dyn Future<Output = Control> + Send + 'a>> {
    Box::pin(async move {
        if depth > MAX_NESTING_DEPTH {
            return Control::Trap {
                step_path: prefix,
                reason: format!("CTF 嵌套深度超过上限（{MAX_NESTING_DEPTH}）"),
                detail: Value::Null,
            };
        }
        for (idx, step) in steps.iter().enumerate() {
            if s.cancelled.load(Ordering::SeqCst) {
                return Control::Cancelled;
            }
            let step_path = if prefix.is_empty() {
                format!("steps[{}]", idx + 1)
            } else {
                format!("{prefix}.steps[{}]", idx + 1)
            };
            let Some(op) = step.get("op").and_then(Value::as_str) else {
                return Control::Trap {
                    step_path,
                    reason: "步骤缺少字符串字段 op".into(),
                    detail: Value::Null,
                };
            };
            let save_key = step
                .get("save")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|k| !k.is_empty());

            match op {
                "set" => {
                    let Some(key) = save_key else {
                        return Control::Trap {
                            step_path,
                            reason: "op=set 必须提供非空 save 变量名".into(),
                            detail: Value::Null,
                        };
                    };
                    let val_raw = step.get("value").unwrap_or(&Value::Null);
                    match interpolate_vars(val_raw, &state.vars) {
                        Ok(v) => {
                            state.last_value = v.clone();
                            state.save_var(key.to_string(), v, false);
                        }
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    }
                }
                "extract" => {
                    let Some(key) = save_key else {
                        return Control::Trap {
                            step_path,
                            reason: "op=extract 必须提供非空 save 变量名".into(),
                            detail: Value::Null,
                        };
                    };
                    match run_extract(step, state) {
                        Ok(v) => {
                            state.last_value = v.clone();
                            state.save_var(key.to_string(), v, false);
                        }
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    }
                }
                "call" => {
                    let Some(tool_name) = step.get("tool").and_then(Value::as_str) else {
                        return Control::Trap {
                            step_path,
                            reason: "op=call 缺少 tool 名称".into(),
                            detail: Value::Null,
                        };
                    };
                    let raw_args = step.get("args").cloned().unwrap_or_else(|| json!({}));
                    let effective_args = match interpolate_vars(&raw_args, &state.vars) {
                        Ok(a) => a,
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    };
                    let allow_error = step
                        .get("allow_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    match invoke_single_subtool(
                        s,
                        flow_call_id,
                        &step_path,
                        tool_name,
                        effective_args,
                        state,
                        on_event,
                    )
                    .await
                    {
                        Ok((scratch, _, ok, complete_read)) => {
                            if let Some(key) = save_key {
                                state.save_var(key.to_string(), scratch.clone(), complete_read);
                            }
                            state.last_value = scratch.clone();
                            if !ok && !allow_error {
                                let err_msg = scratch
                                    .get("error")
                                    .and_then(Value::as_str)
                                    .or_else(|| scratch.get("text").and_then(Value::as_str))
                                    .unwrap_or("子工具返回错误");
                                return Control::Trap {
                                    step_path,
                                    reason: format!("工具 `{tool_name}` 执行失败：{err_msg}"),
                                    detail: scratch,
                                };
                            }
                        }
                        Err(ctrl) => return ctrl,
                    }
                }
                "parallel" => {
                    let Some(items) = step.get("calls").and_then(Value::as_array).filter(|a| !a.is_empty()) else {
                        return Control::Trap {
                            step_path,
                            reason: "op=parallel 缺少非空 calls 数组".into(),
                            detail: Value::Null,
                        };
                    };
                    if items.len() > MAX_PARALLEL_FANOUT {
                        return Control::Trap {
                            step_path,
                            reason: format!("op=parallel 单批最多支持 {MAX_PARALLEL_FANOUT} 项并发调用"),
                            detail: Value::Null,
                        };
                    }
                    let allow_error = step
                        .get("allow_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mut prepared: Vec<(String, String, Value, Option<String>)> =
                        Vec::with_capacity(items.len());
                    for (j, item) in items.iter().enumerate() {
                        let cpath = format!("{step_path}.calls[{}]", j + 1);
                        let Some(tname) = item.get("tool").and_then(Value::as_str) else {
                            return Control::Trap {
                                step_path: cpath,
                                reason: "parallel 项缺少 tool".into(),
                                detail: Value::Null,
                            };
                        };
                        if let Err(reason) = validate_subtool_allowed(s, tname) {
                            return Control::Trap {
                                step_path: cpath,
                                reason,
                                detail: Value::Null,
                            };
                        }
                        let raw_a = item.get("args").cloned().unwrap_or_else(|| json!({}));
                        let mut eff_a = match interpolate_vars(&raw_a, &state.vars) {
                            Ok(v) => v,
                            Err(reason) => {
                                return Control::Trap {
                                    step_path: cpath,
                                    reason,
                                    detail: Value::Null,
                                };
                            }
                        };
                        if matches!(s.confirm_policy, ConfirmPolicy::Off) {
                            inject_host_approved_confirmed(&mut eff_a);
                        }
                        let item_save = item
                            .get("save")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|k| !k.is_empty())
                            .map(str::to_string);
                        prepared.push((cpath, tname.to_string(), eff_a, item_save));
                    }
                    if state.calls_used + prepared.len() > state.max_calls {
                        return Control::Trap {
                            step_path,
                            reason: format!(
                                "op=parallel 需要 {} 次调用，超出剩余 max_calls 配额（已用 {}/{}）",
                                prepared.len(),
                                state.calls_used,
                                state.max_calls
                            ),
                            detail: Value::Null,
                        };
                    }

                    // Fall back to sequential gate if any item hits high-risk ConfirmPolicy or pairwise conflict.
                    let owner = s
                        .archive_dir
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let browser_headless = crate::browser::is_headless_for(&owner);
                    let any_high_risk = !matches!(s.confirm_policy, ConfirmPolicy::Off)
                        && prepared
                            .iter()
                            .any(|(_, t, a, _)| detect_high_risk_action(t, a).is_some());
                    // Do not open or stat model-supplied file paths before
                    // the protected leaf admission. Same conservative file
                    // ordering as the main native scheduler.
                    let protected_workspace=!matches!(crate::lyra::turn::advisor_gate::selected_root(s),Ok(None));
                    let any_conflict = (0..prepared.len()).any(|a| {
                        ((a + 1)..prepared.len()).any(|b| {
                            let left = (String::new(), prepared[a].1.clone(), prepared[a].2.clone());
                            let right =
                                (String::new(), prepared[b].1.clone(), prepared[b].2.clone());
                            tools_conflict_for_workspace(&s.cwd, &left, &right, browser_headless,protected_workspace)
                        })
                    });

                    let mut batch_outputs: Vec<Value> = vec![Value::Null; prepared.len()];
                    if any_high_risk || any_conflict {
                        for (j, (cpath, tname, eff_a, item_save)) in prepared.into_iter().enumerate()
                        {
                            match invoke_single_subtool(
                                s,
                                flow_call_id,
                                &cpath,
                                &tname,
                                eff_a,
                                state,
                                on_event,
                            )
                            .await
                            {
                                Ok((scratch, _, ok, complete_read)) => {
                                    if let Some(k) = item_save {
                                        state.save_var(k, scratch.clone(), complete_read);
                                    }
                                    batch_outputs[j] = scratch.clone();
                                    if !ok && !allow_error {
                                        return Control::Trap {
                                            step_path: cpath,
                                            reason: format!("parallel 子调用 `{tname}` 失败"),
                                            detail: scratch,
                                        };
                                    }
                                }
                                Err(ctrl) => return ctrl,
                            }
                        }
                    } else {
                        let base_seq = state.calls_used;
                        state.calls_used += prepared.len();
                        on_event(TurnEvent::ToolProgress {
                            id: flow_call_id.to_string(),
                            output: format!(
                                "[CTF #{}-#{} {step_path}] parallel ({} calls)",
                                base_seq + 1,
                                state.calls_used,
                                prepared.len()
                            ),
                        });
                        let shared: &Session = &*s;
                        let mut futs = FuturesUnordered::new();
                        for (j, (_, ref tname, ref eff_a, _)) in prepared.iter().enumerate() {
                            let sub_id = format!("{flow_call_id}-fp{}", base_seq + j + 1);
                            let tname_c = tname.clone();
                            let eff_c = eff_a.clone();
                            futs.push(async move {
                                let out = call_tool_for_ctf(shared, &sub_id, &tname_c, &eff_c).await;
                                (j, out)
                            });
                        }
                        let mut raw_outcomes: Vec<Option<ToolOutcome>> =
                            (0..prepared.len()).map(|_| None).collect();
                        while let Some((j, out)) = futs.next().await {
                            raw_outcomes[j] = Some(out);
                        }
                        let mut takeover = false;
                        let mut first_fail: Option<(String, String, Value)> = None;
                        for (j, (cpath, tname, eff_a, item_save)) in prepared.into_iter().enumerate()
                        {
                            let out = raw_outcomes[j]
                                .take()
                                .unwrap_or_else(|| text_outcome(CANCELLED_TEXT, true));
                            let (scratch, as_msg) = outcome_to_scratch_value(&tname, &out);
                            if desktop_taken_over(&as_msg) {
                                takeover = true;
                            }
                            let ok = scratch["ok"].as_bool().unwrap_or(!out.is_error);
                            if is_mutating_tool(&tname, &eff_a) {
                                state.record_ledger(json!({
                                    "seq": base_seq + j + 1,
                                    "step": cpath,
                                    "tool": tname,
                                    "target": summarize_tool_target(&tname, &eff_a),
                                    "ok": ok,
                                    "isError": out.is_error,
                                }));
                            }
                            if !crate::lyra::turn::advisor_gate::protected(s)&&matches!(tname.as_str(), "read" | "edit" | "write") && !out.is_error
                            {
                                s.context.record_project_file_hit(&s.cwd, &eff_a);
                            }
                            if let Some(k) = item_save {
                                let complete_read = complete_native_read(&tname, &eff_a, &out, ok);
                                state.save_var(k, scratch.clone(), complete_read);
                            }
                            if !ok && !allow_error && first_fail.is_none() {
                                first_fail = Some((cpath, tname, scratch.clone()));
                            }
                            batch_outputs[j] = scratch;
                        }
                        if takeover {
                            return Control::DesktopTakeover;
                        }
                        if let Some((cpath, tname, detail)) = first_fail {
                            return Control::Trap {
                                step_path: cpath,
                                reason: format!("parallel 子调用 `{tname}` 执行失败"),
                                detail,
                            };
                        }
                    }
                    let arr_val = Value::Array(batch_outputs);
                    if let Some(key) = save_key {
                        state.save_var(key.to_string(), arr_val.clone(), false);
                    }
                    state.last_value = arr_val;
                }
                "read_slices" => {
                    match run_read_slices(s, flow_call_id, &step_path, step, state, on_event) {
                        Ok(rs_val) => {
                            if let Some(key) = save_key {
                                state.save_var(key.to_string(), rs_val.clone(), false);
                            }
                            state.last_value = rs_val;
                        }
                        Err(ctrl) => return ctrl,
                    }
                }
                "transact_edit" => {
                    match run_transact_edit(s, flow_call_id, &step_path, step, state, on_event).await
                    {
                        Ok(tx_val) => {
                            if let Some(key) = save_key {
                                state.save_var(key.to_string(), tx_val.clone(), false);
                            }
                            state.last_value = tx_val;
                        }
                        Err(ctrl) => return ctrl,
                    }
                }
                "if" => {
                    let Some(cond) = step.get("cond") else {
                        return Control::Trap {
                            step_path,
                            reason: "op=if 缺少 cond 条件".into(),
                            detail: Value::Null,
                        };
                    };
                    let matched = match eval_cond(cond, &state.vars) {
                        Ok(b) => b,
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    };
                    let branch_key = if matched { "then" } else { "else" };
                    if let Some(branch_steps) = step.get(branch_key).and_then(Value::as_array) {
                        let sub = execute_block(
                            s,
                            flow_call_id,
                            branch_steps,
                            format!("{step_path}.{branch_key}"),
                            depth + 1,
                            state,
                            on_event,
                        )
                        .await;
                        if !matches!(sub, Control::Continue) {
                            return sub;
                        }
                    }
                }
                "for_each" => {
                    let Some(in_raw) = step.get("in") else {
                        return Control::Trap {
                            step_path,
                            reason: "op=for_each 缺少 in 数据源".into(),
                            detail: Value::Null,
                        };
                    };
                    let Some(item_var) = step
                        .get("item")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                    else {
                        return Control::Trap {
                            step_path,
                            reason: "op=for_each 缺少非空 item 变量名".into(),
                            detail: Value::Null,
                        };
                    };
                    let idx_var = step
                        .get("index")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|k| !k.is_empty());
                    let Some(body) = step.get("steps").and_then(Value::as_array) else {
                        return Control::Trap {
                            step_path,
                            reason: "op=for_each 缺少 steps 数组".into(),
                            detail: Value::Null,
                        };
                    };
                    let collection = match interpolate_vars(in_raw, &state.vars) {
                        Ok(v) => v,
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    };
                    let items: Vec<Value> = match collection {
                        Value::Array(arr) => arr,
                        Value::String(text) => text
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .map(|l| Value::String(l.to_string()))
                            .collect(),
                        Value::Null => Vec::new(),
                        other => vec![other],
                    };
                    let cap = step
                        .get("max_items")
                        .and_then(Value::as_u64)
                        .map(|n| (n as usize).min(MAX_LOOP_ITEMS))
                        .unwrap_or(MAX_LOOP_ITEMS);
                    if items.len() > cap {
                        return Control::Trap {
                            step_path,
                            reason: format!(
                                "for_each 输入长度（{}）超过安全上限（{}），请先用 extract 过滤",
                                items.len(),
                                cap
                            ),
                            detail: Value::Null,
                        };
                    }
                    for (iter_idx, val) in items.into_iter().enumerate() {
                        state.save_var(item_var.to_string(), val, false);
                        if let Some(iv) = idx_var {
                            state.save_var(iv.to_string(), json!(iter_idx), false);
                        }
                        let sub = execute_block(
                            s,
                            flow_call_id,
                            body,
                            format!("{step_path}[{iter_idx}]"),
                            depth + 1,
                            state,
                            on_event,
                        )
                        .await;
                        if !matches!(sub, Control::Continue) {
                            return sub;
                        }
                    }
                }
                "retry_until" => {
                    let Some(body) = step.get("steps").and_then(Value::as_array) else {
                        return Control::Trap {
                            step_path,
                            reason: "op=retry_until 缺少 steps 数组".into(),
                            detail: Value::Null,
                        };
                    };
                    let Some(until_cond) = step.get("until") else {
                        return Control::Trap {
                            step_path,
                            reason: "op=retry_until 缺少 until 条件".into(),
                            detail: Value::Null,
                        };
                    };
                    let max_attempts = step
                        .get("max_attempts")
                        .and_then(Value::as_u64)
                        .map(|n| (n as usize).clamp(1, MAX_RETRY_ATTEMPTS))
                        .unwrap_or(5);
                    let delay_ms = step
                        .get("delay_ms")
                        .and_then(Value::as_u64)
                        .map(|ms| ms.min(5_000))
                        .unwrap_or(250);
                    let allow_error = step
                        .get("allow_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let mut satisfied = false;
                    for attempt in 1..=max_attempts {
                        state.save_var("_attempt".into(), json!(attempt), false);
                        let sub = execute_block(
                            s,
                            flow_call_id,
                            body,
                            format!("{step_path}(attempt={attempt})"),
                            depth + 1,
                            state,
                            on_event,
                        )
                        .await;
                        if !matches!(sub, Control::Continue) {
                            return sub;
                        }
                        match eval_cond(until_cond, &state.vars) {
                            Ok(true) => {
                                satisfied = true;
                                break;
                            }
                            Ok(false) => {
                                if attempt < max_attempts && delay_ms > 0 {
                                    tokio::select! {
                                        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {},
                                        _ = crate::lyra::provider::wait_cancelled(&s.cancelled) => return Control::Cancelled,
                                    }
                                }
                            }
                            Err(reason) => {
                                return Control::Trap {
                                    step_path,
                                    reason,
                                    detail: Value::Null,
                                };
                            }
                        }
                    }
                    if !satisfied && !allow_error {
                        return Control::Trap {
                            step_path,
                            reason: format!("retry_until 在 {max_attempts} 次尝试后仍未满足 until 条件"),
                            detail: state.last_value.clone(),
                        };
                    }
                }
                "assert" => {
                    let Some(cond) = step.get("cond") else {
                        return Control::Trap {
                            step_path,
                            reason: "op=assert 缺少 cond 条件".into(),
                            detail: Value::Null,
                        };
                    };
                    let ok = match eval_cond(cond, &state.vars) {
                        Ok(b) => b,
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    };
                    if !ok {
                        let msg = step
                            .get("message")
                            .map(|m| interpolate_vars(m, &state.vars).unwrap_or_else(|_| m.clone()))
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_else(|| "CTF 断言条件未满足".into());
                        return Control::Trap {
                            step_path,
                            reason: msg,
                            detail: state.last_value.clone(),
                        };
                    }
                }
                "return" => {
                    let raw_val = step.get("value").unwrap_or(&state.last_value);
                    match interpolate_vars(raw_val, &state.vars) {
                        Ok(val) => return Control::Return(val),
                        Err(reason) => {
                            return Control::Trap {
                                step_path,
                                reason,
                                detail: Value::Null,
                            };
                        }
                    }
                }
                other => {
                    return Control::Trap {
                        step_path,
                        reason: format!("不支持的 CTF 步骤类型 op=`{other}`"),
                        detail: Value::Null,
                    };
                }
            }
        }
        Control::Continue
    })
}

pub(crate) async fn execute(
    s: &mut Session,
    flow_call_id: &str,
    args: &Value,
    on_event: FlowSink<'_>,
) -> FlowRunResult {
    let Some(steps) = args.get("steps").and_then(Value::as_array).filter(|a| !a.is_empty()) else {
        return FlowRunResult {
            outcome: text_outcome("ctf_flow 参数必须包含非空 steps 数组", true),
            pending_confirmation: None,
        };
    };
    let max_calls = args
        .get("max_calls")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, HARD_MAX_CALLS))
        .unwrap_or(DEFAULT_MAX_CALLS);

    let mut state = FlowState::new(max_calls);
    let ctrl = crate::lyra::tools::CTF_REFLEXIVE_SLICE
        .scope(
            (),
            execute_block(
                s,
                flow_call_id,
                steps,
                String::new(),
                0,
                &mut state,
                on_event,
            ),
        )
        .await;

    match ctrl {
        Control::Continue | Control::Return(_) => {
            let ret = match ctrl {
                Control::Return(v) => v,
                _ => state.last_value,
            };
            let summary = json!({
                "ok": true,
                "status": "completed",
                "callsUsed": state.calls_used,
                "sideEffectLedger": state.ledger,
                "result": ret,
            });
            let governed = crate::lyra::tools::govern(
                ToolOutcome {
                    content: vec![json!({ "type": "text", "text": summary.to_string() })],
                    details: Some(json!({
                        "ok": true,
                        "callsUsed": state.calls_used,
                        "sideEffectCount": summary["sideEffectLedger"].as_array().map_or(0, Vec::len),
                    })),
                    is_error: false,
                },
                TOOL_NAME,
                flow_call_id,
                s.archive_dir.as_deref(),
            );
            FlowRunResult {
                outcome: governed,
                pending_confirmation: None,
                }
        }
        Control::Trap {
            step_path,
            reason,
            detail,
        } => {
            let summary = json!({
                "ok": false,
                "status": "trapped",
                "failedAt": step_path,
                "error": reason,
                "callsUsed": state.calls_used,
                "sideEffectLedger": state.ledger,
                "lastDetail": detail,
            });
            let governed = crate::lyra::tools::govern(
                ToolOutcome {
                    content: vec![json!({ "type": "text", "text": summary.to_string() })],
                    details: Some(json!({
                        "ok": false,
                        "failedAt": summary["failedAt"],
                        "callsUsed": state.calls_used,
                    })),
                    is_error: true,
                },
                TOOL_NAME,
                flow_call_id,
                s.archive_dir.as_deref(),
            );
            FlowRunResult {
                outcome: governed,
                pending_confirmation: None,
                }
        }
        Control::PausedConfirmation(action) => {
            let summary = json!({
                "ok": false,
                "status": "pending_confirmation",
                "confirmToken": action.confirm_token,
                "summary": action.summary,
                "callsUsed": state.calls_used,
                "sideEffectLedger": state.ledger,
                "notice": "高风险操作等待确认；sideEffectLedger 中已记录的步骤已真实执行，恢复后请勿重复重放已完成项。"
            });
            FlowRunResult {
                outcome: ToolOutcome {
                    content: vec![json!({ "type": "text", "text": summary.to_string() })],
                    details: Some(json!({
                        "ok": false,
                        "status": "pending_confirmation",
                        "confirmToken": action.confirm_token,
                        "callsUsed": state.calls_used,
                    })),
                    is_error: true,
                },
                pending_confirmation: Some(action),
                }
        }
        Control::DesktopTakeover => {
            let summary = json!({
                "ok": false,
                "status": "user_intervened",
                "message": DESKTOP_PAUSED,
                "callsUsed": state.calls_used,
                "sideEffectLedger": state.ledger,
            });
            FlowRunResult {
                outcome: ToolOutcome {
                    content: vec![json!({ "type": "text", "text": summary.to_string() })],
                    details: Some(json!({
                        "ok": false,
                        "status": "user_intervened",
                        "callsUsed": state.calls_used,
                    })),
                    is_error: false,
                },
                pending_confirmation: None,
            }
        }
        Control::Cancelled => FlowRunResult {
            outcome: text_outcome(CANCELLED_TEXT, true),
            pending_confirmation: None,
        },
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::turn::tests::test_session;

    fn writable_flow_session(dir: &std::path::Path) -> Session {
        let mut s = test_session("http://127.0.0.1:1".into(), dir.to_path_buf());
        s.ctf_enabled = true;
        s.read_only = false;
        s.shell = Some(crate::lyra::prompt::detect_shell());
        s.tools
            .extend(crate::lyra::tools::tool_set(false, false, false));
        s.tools.push(tool_definition());
        s
    }

    #[tokio::test]
    async fn native_ctf_json_pointer_documented_flow_example_is_executable_and_schema_is_shallow() {
        let tool = tool_definition();
        let schema = &tool.parameters["properties"]["steps"]["items"];
        assert_eq!(schema["required"], json!(["op"]));
        assert_eq!(schema["additionalProperties"], true);
        assert_eq!(schema["properties"]["tool"]["type"], "string");
        assert_eq!(schema["properties"]["args"]["type"], "object");
        assert!(schema.get("oneOf").is_none());
        let (_, example) = FLOW_DESCRIPTION.split_once("示例（已知 version=数字）：").unwrap();
        let args: Value = serde_json::from_str(example.strip_suffix('。').unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.txt"), "version=4217\n").unwrap();
        let mut session = writable_flow_session(dir.path());
        let result = execute(&mut session, "doc-example", &args, &mut |_| {}).await;
        assert!(!result.outcome.is_error, "{:?}", result.outcome.content);
        let content = result.outcome.content[0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(content).unwrap();
        assert_eq!(payload["result"], "4217", "{payload:?}");
    }

    #[tokio::test]
    async fn native_ctf_json_pointer_flow_decodes_only_complete_saved_native_text() {
        let dir = tempfile::tempdir().unwrap();
        let raw = "{\n  \"path\": \"result.txt\"\n}\n";
        std::fs::write(dir.path().join("index.json"), raw).unwrap();
        std::fs::write(dir.path().join("result.txt"), "ACTUAL_CTF_FLOW_RESULT").unwrap();
        std::fs::write(dir.path().join("other.txt"), "independent").unwrap();
        image::RgbImage::new(1,1).save(dir.path().join("pixel.png")).unwrap();
        std::fs::write(dir.path().join("duplicate.json"), "{\"path\":\"a\",\"path\":\"b\"}").unwrap();
        std::fs::write(dir.path().join("lossy.json"), b"{\"value\":\"\xff\"}").unwrap();
        std::fs::write(dir.path().join("truncated.json"), format!("[\n{}0]", "0,\n".repeat(2100))).unwrap();
        let mut s = writable_flow_session(dir.path());
        let parse = |args: Value| json!({"steps":[
            {"op":"call","tool":"read","args":args,"save":"r","allow_error":true},
            {"op":"extract","from":"$r.text","mode":"json","save":"doc"},
            {"op":"return","value":"$doc"}
        ]});
        let payload = |out: FlowRunResult| -> Value {
            serde_json::from_str(out.outcome.content[0]["text"].as_str().unwrap()).unwrap()
        };
        let full = payload(execute(&mut s,"complete",&parse(json!({"path":"index.json"})),&mut |_|{}).await);
        assert_eq!(full["result"]["path"],"result.txt");
        assert_eq!(full["callsUsed"],1);
        // Some providers explicitly include the renderer defaults. Only
        // the same complete, consecutively numbered receipt may be decoded.
        for args in [
            json!({"path":"index.json","limit":2000}),
            json!({"path":"index.json","offset":1,"limit":2000}),
            json!({"path":"index.json","offset":1}),
        ] {
            let got = payload(execute(&mut s,"defaults",&parse(args),&mut |_|{}).await);
            assert_eq!(got["result"]["path"], "result.txt");
            assert_eq!(got["callsUsed"], 1);
        }
        let dependent=json!({"steps":[
            {"op":"parallel","calls":[{"tool":"read","args":{"path":"index.json"},"save":"r"},{"tool":"read","args":{"path":"other.txt"},"save":"unrelated"}]},
            {"op":"extract","from":"${r.text}","mode":"json","save":"doc"},
            {"op":"call","tool":"read","args":{"path":"$doc.path"},"save":"target"},
            {"op":"return","value":"$target.text"}
        ]});
        let got=payload(execute(&mut s,"parallel",&dependent,&mut |_|{}).await);
        assert_eq!(got["result"],"1|ACTUAL_CTF_FLOW_RESULT");
        assert_eq!(got["callsUsed"],3);
        assert_eq!(got["sideEffectLedger"],json!([]));
        for args in [
            json!({"path":"index.json","offset":2,"limit":2000}),
            json!({"path":"truncated.json","limit":2000}),
            json!({"path":"duplicate.json","limit":2000}),
            json!({"path":"index.json","limit":10}),json!({"path":"index.json","ranges":[[1,4]]}),
            json!({"path":"duplicate.json"}),json!({"path":"lossy.json"}),json!({"path":"truncated.json"}),json!({"path":"missing.json"}),json!({"path":"pixel.png"})] {
            let flow=parse(args.clone());
            let invalid=payload(execute(&mut s,"invalid",&flow,&mut |_|{}).await);
            assert_eq!(invalid["status"],"trapped","{args}: {invalid}");
            assert_eq!(invalid["callsUsed"],1);
        }
        let overwritten=json!({"steps":[
            {"op":"call","tool":"read","args":{"path":"index.json"},"save":"r"},
            {"op":"set","save":"r","value":{"text":"1|{\"path\":\"invented.txt\"}"}},
            {"op":"extract","from":"$r.text","mode":"json","save":"doc"}
        ]});
        let got=payload(execute(&mut s,"overwrite",&overwritten,&mut |_|{}).await);
        assert_eq!(got["status"],"trapped","{got}");
        let original=json!({"steps":[{"op":"call","tool":"read","args":{"path":"index.json"},"save":"r"},{"op":"return","value":"$r"}]});
        let result=payload(execute(&mut s,"unchanged-return",&original,&mut |_|{}).await);
        assert_eq!(result["result"]["text"],"1|{\n2|  \"path\": \"result.txt\"\n3|}\n4|");
        assert!(result["result"].get("fileText").is_none());
        assert!(result["result"].get("readJson").is_none());
    }

    #[tokio::test]
    async fn ctf_flow_ephemeral_scratchpad_transact_edit_and_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let huge_body = format!(
            "// HUGE_EPHEMERAL_MARKER_DO_NOT_BLOAT_HISTORY\n{}",
            "const PAD: usize = 42;\n".repeat(900)
        );
        std::fs::write(dir.path().join("huge_fixture.rs"), &huge_body).unwrap();
        std::fs::write(
            dir.path().join("index.txt"),
            "targets:\n- mod_a.rs\n- mod_b.rs\n- mod_a.rs\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mod_a.rs"),
            "pub fn run_a() -> &'static str {\n    old_api()\n}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mod_b.rs"),
            "pub fn run_b() -> &'static str {\n    old_api()\n}\n",
        )
        .unwrap();

        let mut s = writable_flow_session(dir.path());
        let fail_verify = if cfg!(windows) {
            "Write-Error 'error[E0425]: --> mod_a.rs:2:5'; exit 1"
        } else {
            "printf 'error[E0425]: cannot find broken_sym\\n  --> mod_a.rs:2:5\\n' >&2; exit 1"
        };
        let pass_verify = if cfg!(windows) {
            "if ((Select-String -Quiet 'verified_v2' mod_a.rs) -and (Select-String -Quiet 'verified_v2' mod_b.rs)) { exit 0 } else { exit 1 }"
        } else {
            "grep -q verified_v2 mod_a.rs && grep -q verified_v2 mod_b.rs"
        };

        let flow_args = json!({
            "notes": "多文件提取、循环迁移与原子事务回滚/提交闭环",
            "steps": [
                {
                    "op": "call",
                    "tool": "read",
                    "args": { "path": "huge_fixture.rs" },
                    "save": "huge"
                },
                {
                    "op": "call",
                    "tool": "read",
                    "args": { "path": "index.txt" },
                    "save": "idx"
                },
                {
                    "op": "extract",
                    "from": "$idx.text",
                    "mode": "regex_all",
                    "pattern": "(mod_[ab]\\.rs)",
                    "group": 1,
                    "unique": true,
                    "save": "targets"
                },
                {
                    "op": "for_each",
                    "in": "$targets",
                    "item": "target_file",
                    "steps": [
                        {
                            "op": "call",
                            "tool": "read",
                            "args": { "path": "$target_file" },
                            "save": "cur"
                        },
                        {
                            "op": "if",
                            "cond": { "var": "$cur.text", "contains": "old_api()" },
                            "then": [
                                {
                                    "op": "call",
                                    "tool": "edit",
                                    "args": {
                                        "path": "$target_file",
                                        "edits": [
                                            { "oldText": "old_api()", "newText": "mid_api()" }
                                        ]
                                    }
                                }
                            ]
                        }
                    ]
                },
                {
                    "op": "transact_edit",
                    "files": [
                        {
                            "path": "mod_a.rs",
                            "edits": [{ "oldText": "mid_api()", "newText": "broken_sym()" }]
                        },
                        {
                            "path": "mod_b.rs",
                            "edits": [{ "oldText": "mid_api()", "newText": "broken_sym()" }]
                        }
                    ],
                    "verify": { "command": fail_verify, "timeout": 15 },
                    "rollback_on_fail": true,
                    "allow_error": true,
                    "save": "failed_tx"
                },
                {
                    "op": "assert",
                    "cond": { "var": "$failed_tx.rolledBack", "eq": true },
                    "message": "失败的 transact_edit 必须自动原子回滚"
                },
                {
                    "op": "transact_edit",
                    "files": [
                        {
                            "path": "mod_a.rs",
                            "edits": [{ "oldText": "mid_api()", "newText": "verified_v2()" }]
                        },
                        {
                            "path": "mod_b.rs",
                            "edits": [{ "oldText": "mid_api()", "newText": "verified_v2()" }]
                        }
                    ],
                    "verify": { "command": pass_verify, "timeout": 15 },
                    "save": "committed_tx"
                },
                {
                    "op": "return",
                    "value": {
                        "targets": "$targets",
                        "rolledBackFirst": "$failed_tx.rolledBack",
                        "failedSliceAttached": "$failed_tx.verifyOutput",
                        "committed": "$committed_tx.verified"
                    }
                }
            ]
        });

        let results = crate::lyra::turn::run_tools_for_tests(
            &mut s,
            &[("f1".into(), TOOL_NAME.into(), flow_args)],
        )
        .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["isError"], false, "{results:?}");

        let raw_text = results[0]["content"][0]["text"].as_str().unwrap();
        assert!(
            !raw_text.contains("HUGE_EPHEMERAL_MARKER_DO_NOT_BLOAT_HISTORY"),
            "瞬态变量表中的大文件原文绝不能塞进对话历史: {raw_text}"
        );

        let payload: Value = serde_json::from_str(raw_text).unwrap();
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["status"], "completed");
        assert_eq!(payload["result"]["targets"], json!(["mod_a.rs", "mod_b.rs"]));
        assert_eq!(payload["result"]["rolledBackFirst"], true);
        assert_eq!(payload["result"]["committed"], true);
        let slice_text = payload["result"]["failedSliceAttached"].as_str().unwrap();
        assert!(
            slice_text.contains("自反射源码切片") && slice_text.contains("broken_sym()"),
            "失败 verify 应自动附带报错行源码切片: {slice_text}"
        );

        let ledger = payload["sideEffectLedger"].as_array().unwrap();
        assert!(
            ledger.iter().any(|e| e["tool"] == "transact_edit" && e["rolledBack"] == true),
            "副作用账本必须如实记录已回滚事务: {ledger:?}"
        );
        assert!(
            ledger.iter().any(|e| e["tool"] == "transact_edit" && e["verified"] == true && e["rolledBack"] == false),
            "副作用账本必须记录已验证通过的事务: {ledger:?}"
        );

        assert!(std::fs::read_to_string(dir.path().join("mod_a.rs"))
            .unwrap()
            .contains("verified_v2()"));
        assert!(std::fs::read_to_string(dir.path().join("mod_b.rs"))
            .unwrap()
            .contains("verified_v2()"));
    }

    #[tokio::test]
    async fn ctf_flow_parallel_retry_until_and_high_risk_pause_preserves_ledger() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("p1.txt"), "alpha").unwrap();
        std::fs::write(dir.path().join("p2.txt"), "beta").unwrap();

        let mut s = writable_flow_session(dir.path());
        // 1) Test `parallel` + `retry_until` convergence
        let step_cmd = if cfg!(windows) {
            "Add-Content -Path counter.txt -Value 'x'; (Get-Content counter.txt).Count"
        } else {
            "printf 'x\\n' >> counter.txt; wc -l < counter.txt | tr -d ' '"
        };
        let res_ok = execute(
            &mut s,
            "f_par",
            &json!({
                "steps": [
                    {
                        "op": "parallel",
                        "calls": [
                            { "tool": "read", "args": { "path": "p1.txt" }, "save": "r1" },
                            { "tool": "read", "args": { "path": "p2.txt" }, "save": "r2" }
                        ],
                        "save": "both"
                    },
                    {
                        "op": "retry_until",
                        "max_attempts": 5,
                        "delay_ms": 5,
                        "steps": [
                            {
                                "op": "call",
                                "tool": "bash",
                                "args": { "command": step_cmd, "timeout": 5 },
                                "save": "cnt"
                            }
                        ],
                        "until": { "var": "$cnt.text", "contains": "3" }
                    },
                    {
                        "op": "return",
                        "value": { "a": "$r1.text", "b": "$r2.text", "count": "$cnt.text" }
                    }
                ]
            }),
            &mut |_| {},
        )
        .await;
        assert!(!res_ok.outcome.is_error, "{:?}", res_ok.outcome.content);
        let parsed_ok: Value =
            serde_json::from_str(res_ok.outcome.content[0]["text"].as_str().unwrap()).unwrap();
        assert!(parsed_ok["result"]["a"].as_str().unwrap().contains("alpha"));
        assert!(parsed_ok["result"]["b"].as_str().unwrap().contains("beta"));
        assert_eq!(parsed_ok["result"]["count"].as_str().unwrap().trim(), "3");

        // 2) Test `ConfirmPolicy::McpPause` mid-flow pause preserving completed ledger steps
        s.tools = crate::lyra::tools::tool_set(false, true, false);
        s.tools.push(tool_definition());
        s.confirm_policy = ConfirmPolicy::McpPause {
            allow_session: false,
            approved_token: None,
        };
        let paused = execute(
            &mut s,
            "f_pause",
            &json!({
                "steps": [
                    {
                        "op": "call",
                        "tool": "write",
                        "args": { "path": "before_gate.txt", "content": "persisted" }
                    },
                    {
                        "op": "call",
                        "tool": "browser_act",
                        "args": {
                            "confirm": true,
                            "notes": "确认提交订单并扣款",
                            "steps": [{ "op": "click", "id": 7 }]
                        }
                    },
                    {
                        "op": "call",
                        "tool": "write",
                        "args": { "path": "after_gate.txt", "content": "must_not_run" }
                    }
                ]
            }),
            &mut |_| {},
        )
        .await;
        assert!(paused.pending_confirmation.is_some());
        assert!(dir.path().join("before_gate.txt").is_file());
        assert!(!dir.path().join("after_gate.txt").exists());
        let paused_json: Value =
            serde_json::from_str(paused.outcome.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(paused_json["status"], "pending_confirmation");
        assert_eq!(
            paused_json["sideEffectLedger"].as_array().unwrap().len(),
            1,
            "门禁暂停前已完成的写操作必须保留在账本中: {paused_json}"
        );
        assert_eq!(
            paused_json["sideEffectLedger"][0]["target"],
            "before_gate.txt"
        );
    }
    #[tokio::test]
    async fn ctf_flow_read_slices_bundles_disjoint_ranges_and_works_in_read_only_mode() {
        let dir = tempfile::tempdir().unwrap();
        let big_go: String = (1..=300)
            .map(|i| format!("func line_{i}() int {{ return {i} }}\n"))
            .collect();
        std::fs::write(dir.path().join("service.go"), &big_go).unwrap();
        std::fs::write(dir.path().join("manifest.txt"), "service.go\n").unwrap();

        let mut s = test_session("http://127.0.0.1:1".into(), dir.path().to_path_buf());
        s.ctf_enabled = true;
        s.read_only = true;
        s.tools
            .extend(crate::lyra::tools::tool_set(true, false, false));
        s.tools.push(tool_definition());

        let res = execute(
            &mut s,
            "f_recon",
            &json!({
                "notes": "只读审查模式下一次打包多段不连续源码区间",
                "steps": [
                    {
                        "op": "read_slices",
                        "items": [
                            {
                                "path": "service.go",
                                "ranges": [[5, 8], [7, 10], [240, 243]]
                            }
                        ],
                        "save": "slices"
                    },
                    {
                        "op": "return",
                        "value": {
                            "filesRead": "$slices.filesRead",
                            "ranges": "$slices.files.0.ranges",
                            "code": "$slices.text"
                        }
                    }
                ]
            }),
            &mut |_| {},
        )
        .await;
        assert!(!res.outcome.is_error, "{:?}", res.outcome.content);
        let parsed: Value =
            serde_json::from_str(res.outcome.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["result"]["filesRead"], 1);
        // Overlapping [5,8] and [7,10] merged into [5,10], plus disjoint [240,243]!
        assert_eq!(parsed["result"]["ranges"], json!([[5, 10], [240, 243]]));
        let code = parsed["result"]["code"].as_str().unwrap();
        assert!(code.contains("--- service.go:5-10 (total 301 lines) ---"));
        assert!(code.contains("5|func line_5()"));
        assert!(code.contains("10|func line_10()"));
        assert!(!code.contains("50|func line_50()"));
        assert!(code.contains("242|func line_242()"));

        // Verify read_only strictly blocks `transact_edit` inside `ctf_flow`.
        let blocked = execute(
            &mut s,
            "f_ro_block",
            &json!({
                "steps": [{
                    "op": "transact_edit",
                    "files": [{
                        "path": "service.go",
                        "edits": [{ "oldText": "return 5", "newText": "return 999" }]
                    }]
                }]
            }),
            &mut |_| {},
        )
        .await;
        assert!(blocked.outcome.is_error);
        assert!(blocked.outcome.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("只读/计划模式"));
    }
}
