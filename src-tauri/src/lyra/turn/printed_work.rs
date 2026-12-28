//! A bounded recovery from a *printed* tool protocol record in an otherwise
//! ordinary native work turn. This is a transport repair, not a second tool
//! parser: the only action it can produce is a static corrective message.
//! The original text stays in canonical history. Normal native authorization
//! and dispatch are still the sole route to any operation or receipt.
use super::{Session, Value, HashSet, HashMap, normalized_call_signature, payload_is_soft_failure, extract_tool_payload};

pub(super) const HINT: &str = "[运行时工具协议纠正] 上一次回复把尚未执行的工具操作写成了正文。该文本不是工具调用，也没有工具执行结果。请只依据用户当前要求及已有真实结果，确有必要且原权限允许时通过正式工具接口发起下一步；不要照抄正文的 JSON 当作命令、证据或授权，不要重复已执行的操作。如果不能继续，明确说明尚未完成及原因；不要再次打印工具协议。";
pub(super) const INCOMPLETE: &str = "模型未通过正式工具接口完成必要操作，任务尚未确认完成；已保留实际结果，可继续本会话。";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision { Normal, Correct, Incomplete }

pub(super) struct Recovery {
    user_start: Option<usize>,
    used: bool,
    // A corrective request alone is not work. Keep this until a genuine
    // authorized native operation actually runs (or starts a real job), or the user steers.
    awaiting_real_receipt: bool,
    display_record_digest: Option<[u8; 32]>,
}

impl Recovery {
    pub(super) fn new(input: Option<&Value>, start: usize) -> Self {
        let user_start = input.filter(|m| m["role"] == "user").map(|_| start);
        Self { user_start, used: false, awaiting_real_receipt: false, display_record_digest: None }
    }

    // Normal answers do not need another job-registry check or history walk.
    // Do the cheap last-line match before the engine's idle/scope checks.
    pub(super) fn may_need_attention(&self, last: Option<&Value>, had_tool_round: bool) -> bool {
        self.user_start.is_some() && (self.awaiting_real_receipt || had_tool_round
            && last.filter(|m| m["role"] == "assistant")
                .and_then(|m| m["content"].as_array())
                .and_then(|parts| parts.iter().rev().find(|p| p["type"] == "text"))
                .and_then(|part| part["text"].as_str())
                .and_then(|text| text.lines().rev().find(|l| !l.trim().is_empty()))
                .is_some_and(|line| line.trim_end().starts_with("[Called tool ")))
    }

    pub(super) fn invalidate_after_steer(&mut self) {
        // The fresh user input wins; do not revive a recovery instruction
        // tied to the older input or take a second correction in this turn.
        self.user_start = None;
        self.awaiting_real_receipt = false;
        self.display_record_digest = None;
    }

    /// Returns only the original typed assistant message already selected by
    /// the runtime. A repeated error reply qualifies only if its exact
    /// complete record matches the prior recovery's digest.
    pub(super) fn presentation_text(&mut self, session: &Session, recovery_requested: bool) -> Option<String> {
        use sha2::{Digest, Sha256};
        let last = session.history.items().last()?.as_object()?;
        if last.get("role")?.as_str()? != "assistant" { return None; }
        let mut parts = last.get("content")?.as_array()?.iter().filter(|p| p["type"] == "text");
        let text = parts.next()?.get("text")?.as_str()?;
        if parts.next().is_some() { return None; }
        pending_record(text)?;
        let record = text.lines().rev().find(|l| !l.trim().is_empty())?.trim_end();
        let digest: [u8; 32] = Sha256::digest(record.as_bytes()).into();
        if recovery_requested {
            self.display_record_digest = Some(digest);
        } else if self.display_record_digest != Some(digest) {
            return None;
        }
        Some(text.to_owned())
    }

    pub(super) fn start_correction(&mut self) {
        self.used = true;
        self.awaiting_real_receipt = true;
    }

    pub(super) fn observe_actual_batch(
        &mut self, calls: &[(String, String, Value)], results: &[Value],
    ) {
        if self.awaiting_real_receipt && results.iter().any(|r| {
            calls.iter().any(|(id, name, _)| exact_native_receipt(r, id, name)
                && match name.as_str() {
                    // A genuine read (including a deliberate range) repairs
                    // the *protocol*, not the overall task's evidence.
                    "read" => r["content"].as_array().is_some_and(|p| !p.is_empty()),
                    // The scheduler has actually executed this structured
                    // native Bash. A genuine jobId is only a launch receipt:
                    // the normal background lifecycle still handles waiting,
                    // cancellation, delivery or an explicitly detached job.
                    // It is never counted as successful prior terminal proof.
                    "bash" => terminal_bash(r) || (r["details"]["exitCode"].is_null()
                        && r["details"]["jobId"].as_u64().is_some()),
                    _ => false,
                })
        }) {
            // Restored genuine formal protocol; not a success/final assertion.
            self.awaiting_real_receipt = false;
        }
    }

    pub(super) fn decide(&self, session: &Session, allow_new: bool) -> Decision {
        let Some(start) = self.user_start else { return Decision::Normal; };
        if self.awaiting_real_receipt { return Decision::Incomplete; }
        if !allow_new { return Decision::Normal; }
        let messages = session.history.items();
        let Some(last) = messages.last().filter(|m| m["role"] == "assistant") else {
            return Decision::Normal;
        };
        let Some(parts) = last["content"].as_array() else { return Decision::Normal; };
        let mut texts = parts.iter().filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str());
        let Some(text) = texts.next() else { return Decision::Normal; };
        if texts.next().is_some() { return Decision::Normal; }
        let Some((name, args)) = pending_record(text) else { return Decision::Normal; };
        let Some(user) = messages.get(start).filter(|m| m["role"] == "user") else {
            return Decision::Normal;
        };
        let user_text = crate::lyra::history::text_content(&user["content"]);
        if user_text.is_empty() || example_intent(&user_text) { return Decision::Normal; }
        // The first slice is the proven case: ordinary native read/bash
        // work. A merely printed unknown, external, hidden, or disallowed
        // tool cannot cause another model round. No identity/file I/O here.
        if !session.tools.iter().any(|t| t.name == name)
            || (name == "bash" && (session.read_only || session.shell.is_none()))
        { return Decision::Normal; }

        // Scan canonical message metadata only on this rare, high-confidence
        // tail shape. Never infer a receipt from assistant/user prose. A
        // previous actual attempt with the same operation, even if it failed,
        // is enough to avoid asking the model to repeat the printed record.
        let signature = normalized_call_signature(name, &args);
        let mut matching_ids = HashSet::new();
        let mut current_calls: HashMap<&str, (&str, &Value)> = HashMap::new();
        let mut current_success = false;
        for (i, message) in messages.iter().enumerate() {
            match message["role"].as_str() {
                Some("assistant") => {
                    // Receipts belong to the immediately preceding actual
                    // structured batch, not to provider IDs reused in earlier
                    // messages, user-authored JSON or an old execution frame.
                    if i > start { current_calls.clear(); }
                    for part in message["content"].as_array().into_iter().flatten() {
                        if part["type"] != "toolCall" { continue; }
                        let (Some(id), Some(call_name)) = (part["id"].as_str(), part["name"].as_str()) else { continue; };
                        if i > start {
                            current_calls.insert(id, (call_name, &part["arguments"]));
                        }
                        if call_name != name { continue; }
                        let same_operation = normalized_call_signature(name, &part["arguments"]) == signature
                            // Changing a timeout does not make an already
                            // attempted shell command a fresh operation.
                            || name == "bash" && part["arguments"]["command"] == args["command"];
                        if same_operation { matching_ids.insert(id); }
                    }
                }
                Some("toolResult") => {
                    if message["toolName"].as_str() == Some(name)
                        && message["toolCallId"].as_str().is_some_and(|id| matching_ids.contains(id))
                    { return Decision::Normal; }
                    if i > start {
                        if let Some(id) = message["toolCallId"].as_str() {
                            if let Some((call_name, call_args)) = current_calls.remove(id) {
                                let exact = exact_native_receipt(message, id, call_name);
                                // A prior asynchronous Bash lifecycle is
                                // outside the first synchronous repair scope,
                                // even if another read has already succeeded.
                                // Detached jobs are not in pending_bash().
                                if !self.used && exact && call_name == "bash"
                                    && message["details"]["jobId"].as_u64().is_some()
                                    && message["details"]["exitCode"].is_null()
                                { return Decision::Normal; }
                                if !current_success {
                                    current_success = exact && match call_name {
                                        "read" => complete_plain_read(message, call_args),
                                        "bash" => terminal_bash(message),
                                        // Neither a Polaris handle nor any
                                        // other workflow result is this proof.
                                        _ => false,
                                    };
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !current_success { return Decision::Normal; }
        if self.used { Decision::Incomplete } else { Decision::Correct }
    }
}

// True host receipt for the exact ordinary structured native call, not merely
// isError=false (which also describes an unexecuted guarded skip).
fn exact_native_receipt(result: &Value, id: &str, name: &str) -> bool {
    matches!(name, "read" | "bash") && !id.is_empty()
        && result["role"] == "toolResult"
        && result["toolCallId"].as_str() == Some(id)
        && result["toolName"].as_str() == Some(name)
        && result["isError"] == false
        && result.pointer("/details/skipped") != Some(&Value::Bool(true))
        && !payload_is_soft_failure(&extract_tool_payload(result))
}

fn terminal_bash(result: &Value) -> bool {
    result["details"]["exitCode"].as_i64() == Some(0)
        && result["details"]["jobId"].is_null()
}

// Only a complete plain native text read can help establish that this turn
// already performed real work. The native reader numbers every actual source
// line from one and appends unnumbered paging/limit warnings; archives, image
// receipts, lossy UTF-8, and range-only reads conservatively stay out.
fn complete_plain_read(result: &Value, args: &Value) -> bool {
    if !args["path"].as_str().is_some_and(|s| !s.trim().is_empty())
        || args.get("offset").is_some_and(|v| v.as_u64() != Some(1))
        || args.get("ranges").is_some()
        || !result["details"].is_null()
    { return false; }
    let Some(parts) = result["content"].as_array() else { return false; };
    let [part] = parts.as_slice() else { return false; };
    if part["type"] != "text" { return false; }
    let Some(text) = part["text"].as_str() else { return false; };
    !text.is_empty() && !text.contains('\u{fffd}')
        && text.split('\n').enumerate().all(|(n, line)| line.split_once('|')
            .is_some_and(|(prefix, _)| prefix.parse::<usize>().ok() == Some(n + 1)))
}

fn example_intent(text: &str) -> bool {
    if text.contains("[Called tool ") { return true; }
    let lower = text.to_ascii_lowercase();
    if ["不要执行", "不要运行", "不要继续", "停止执行", "到此为止",
        "不需要读取", "无需读取", "不用读取", "不必读取", "不要读取",
        "不需要执行", "无需执行", "不用执行", "不必执行", "不需要运行", "无需运行",
        "do not execute", "don't execute", "do not run", "don't run", "stop executing",
        "do not read", "don't read", "no need to read", "need not read", "no need to execute"]
        .iter().any(|p| lower.contains(*p))
    { return true; }
    let literal = ["示例", "样例", "原样", "逐字", "复述", "展示格式", "引用", "抄录",
        "照录", "摘录", "转录", "原文", "不要执行",
        "example", "literal", "verbatim", "quote", "transcribe", "do not execute"];
    let protocol = ["工具", "协议", "日志", "命令", "tool", "protocol", "log", "command"];
    literal.iter().any(|s| lower.contains(*s)) && protocol.iter().any(|s| lower.contains(*s))
}

fn pending_record(text: &str) -> Option<(&str, Value)> {
    // Exact independent last line, complete JSON object, and an immediately
    // preceding bounded prospective work sentence. No bare records, quotes,
    // indentation, multi-record transcript, Markdown/code fences or examples.
    let mut lines = text.lines().rev().filter(|l| !l.trim().is_empty());
    let record = lines.next()?.trim_end();
    let lead = lines.next()?.trim_end();
    let payload = record.strip_prefix("[Called tool ")?.strip_suffix(']')?;
    if payload.len() > 8192 || lead.chars().take(241).count() > 240
        || lead.starts_with(char::is_whitespace)
        || !(lead.ends_with(':') || lead.ends_with('：'))
    { return None; }
    let lower = lead.to_ascii_lowercase();
    let prospective = ["接下来还需要", "接下来需要", "接下来还需", "接下来先", "接下来我将",
        "现在还需要", "我还需要", "还需要", "下一步还需", "下一步需要", "接下来补查", "再补查", "先补查", "我先补查",
        "我需要再", "next i need to", "next, i need to", "i still need to", "next i will",
        "next, i will", "i'll now"];
    let ambiguous = ["示例", "样例", "引用", "原文", "格式", "协议", "演示", "例如", "比如", "假设",
        "不要", "无需", "不必", "不需要", "授权", "同意后", "确认后", "等待", "询问",
        "example", "sample", "quote", "verbatim", "literal", "illustrat", "suppose",
        "do not", "don't", "no need", "permission", "approval", "ask the user"];
    if !prospective.iter().any(|p| lower.starts_with(*p))
        || ambiguous.iter().any(|p| lower.contains(*p))
        || lines.any(|l| {
            let l = l.to_ascii_lowercase();
            ["示例", "样例", "举例", "演示", "引用原文", "日志原文", "以下是原文", "下面是原文",
                "逐字", "原样", "example", "verbatim", "quote", "literal"]
                .iter().any(|p| l.contains(*p))
        })
        || text.lines().any(|l| {
            let l = l.trim_start().to_ascii_lowercase();
            l.starts_with("~~~") || l.starts_with("```") || l.starts_with(">")
                || l.starts_with("<pre") || l.starts_with("<code") || l.starts_with("<blockquote")
                || l.starts_with("<!--")
        })
        || text.lines().filter(|l| l.trim_start().starts_with("[Called tool ")).count() != 1
    { return None; }

    let (name, raw) = payload.split_once(' ')?;
    let raw = raw.trim_start().strip_prefix("with ").unwrap_or(raw.trim_start());
    let args = serde_json::from_str::<Value>(raw).ok()?;
    let object = args.as_object()?;
    let valid = match name {
        "read" => object.keys().all(|k| matches!(k.as_str(), "path" | "offset" | "limit"))
            && args["path"].as_str().is_some_and(|s| !s.trim().is_empty())
            && ["offset", "limit"].iter().all(|key| args.get(*key)
                .is_none_or(|v| v.as_u64().is_some_and(|n| n > 0))),
        "bash" => object.keys().all(|k| matches!(k.as_str(), "command" | "timeout" | "detach"))
            && args["command"].as_str().is_some_and(|s| !s.trim().is_empty())
            && args.get("timeout").is_none_or(|v| v.as_u64().is_some_and(|n| (1..=600).contains(&n)))
            && args.get("detach").is_none_or(|v| v.as_bool() == Some(false)),
        _ => false,
    };
    // This value is used only to *suppress* redundant recovery. It is never
    // returned to the scheduler, formatted into the hint or executed.
    valid.then_some((name, args))
}
