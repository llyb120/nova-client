//! Antigravity CLI 远程提问（`ask_question`）编解码与 Rust 直写 PTY 执行器。
//!
//! 将 `src/agyTerminalPrompt.ts` 中 `agy` TUI `AskQuestionModel` 的状态机键位编码
//! 同步到 Rust 侧，直接经 `TerminalManager::write_to_thread` + `tokio::time::sleep` 写入 PTY：
//! - 不受桌面窗口最小化/锁屏时的 WebView2 `setTimeout` 节流影响；
//! - 同时兼容桌面端与无界面（headless）服务模式；
//! - 支持把待回答的 CLI 提问同步投射为标准 `PermissionRequest`（`questions` 协议），
//!   并支持把远程自由文本消息直接路由为提问作答或跳过。

use crate::workspace_terminal::{
    AgyAskBlock, AgyAskQuestion, AgyAskStatus, AgyTurn, TerminalManager,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::sleep;

pub(crate) const TERMINAL_ASK_REQUEST_PREFIX: &str = "agy-term-ask:";

const KEY_UP: &[u8] = &[0x1b, 0x5b, 0x41];
const KEY_DOWN: &[u8] = &[0x1b, 0x5b, 0x42];
const KEY_ENTER: &[u8] = &[0x0d];
const KEY_ESC: &[u8] = &[0x1b];
const KEY_SPACE: &[u8] = &[0x20];
const SOFT_NEWLINE: &[u8] = &[0x1b, 0x0d];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgyAskSubmissionItem {
    pub selected_indices: Vec<usize>,
    pub custom_text: String,
    pub skipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TerminalKeyStep {
    Bytes { bytes: Vec<u8>, delay_after_ms: u64 },
    Text { text: String, delay_after_ms: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParsedAskAction {
    SkipAll,
    Submit(Vec<AgyAskSubmissionItem>),
}

static THREAD_WRITE_LOCKS: OnceLock<StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>> =
    OnceLock::new();

fn thread_write_lock(thread_id: &str) -> Arc<AsyncMutex<()>> {
    let map = THREAD_WRITE_LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(thread_id.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

pub(crate) fn terminal_ask_request_key(thread_id: &str, ask_id: &str) -> String {
    format!("{TERMINAL_ASK_REQUEST_PREFIX}{thread_id}:{ask_id}")
}

/// 解析 `agy-term-ask:<threadId>:<askId>`；`askId` 自身可能含 `:`（如 `3:0`），故按首个 `:` 拆分。
pub(crate) fn parse_terminal_ask_request_key(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix(TERMINAL_ASK_REQUEST_PREFIX)?;
    let (thread_id, ask_id) = rest.split_once(':')?;
    if thread_id.trim().is_empty() || ask_id.trim().is_empty() {
        return None;
    }
    Some((thread_id, ask_id))
}

fn turn_active_pending_ask(turn: &AgyTurn) -> Option<&AgyAskBlock> {
    let pending = turn
        .asks
        .iter()
        .rev()
        .find(|ask| ask.status == AgyAskStatus::Pending)?;
    if !turn.responses.is_empty() {
        if turn
            .responses
            .iter()
            .any(|resp| resp.step_index > pending.step_index)
        {
            return None;
        }
        return Some(pending);
    }
    if turn.response.is_some() {
        return None;
    }
    Some(pending)
}

/// 查找当前活跃待回答的 `ask_question` 块。
/// 跳过末尾完全为空的占位轮次；遇到带有新用户输入的更晚轮次则停止（与前端语义一致）。
pub(crate) fn find_active_pending_agy_ask(turns: &[AgyTurn]) -> Option<&AgyAskBlock> {
    for turn in turns.iter().rev() {
        if let Some(ask) = turn_active_pending_ask(turn) {
            return Some(ask);
        }
        let is_blank_trailing = turn.prompt.trim().is_empty()
            && turn.images.is_empty()
            && turn.asks.is_empty()
            && turn.responses.is_empty()
            && turn.response.is_none()
            && turn.background_tasks.is_empty();
        if !is_blank_trailing {
            return None;
        }
    }
    None
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let count = first_line.chars().count();
    if count <= max_chars {
        return first_line.to_string();
    }
    let mut out: String = first_line.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 将 Antigravity CLI 待回答提问投射为标准 `PermissionRequest` JSON，
/// 与 `antigravity/runtime.rs` 的 `EV_PERMISSION` 及 `PermissionCard.tsx` 结构完全一致。
pub(crate) fn synthesize_terminal_ask_permission(thread_id: &str, ask: &AgyAskBlock) -> Value {
    let total = ask.questions.len();
    let title = ask
        .preamble
        .as_deref()
        .map(|s| truncate_chars(s, 80))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ask.questions
                .first()
                .map(|q| truncate_chars(&q.question, 80))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "反重力 CLI 提问".to_string());

    let questions: Vec<Value> = ask
        .questions
        .iter()
        .enumerate()
        .map(|(idx, q)| {
            let header = if total > 1 {
                format!("问题 {}", idx + 1)
            } else {
                "问题".to_string()
            };
            let options: Vec<Value> = q
                .options
                .iter()
                .map(|opt| json!({ "label": opt, "description": "" }))
                .collect();
            json!({
                "header": header,
                "question": q.question,
                "options": options,
                "multiple": q.is_multi_select,
                "custom": true,
            })
        })
        .collect();

    json!({
        "threadId": thread_id,
        "agentKind": "antigravity",
        "requestKey": terminal_ask_request_key(thread_id, &ask.id),
        "toolCall": {
            "toolCallId": format!("ask:{}", ask.id),
            "title": title,
            "kind": "other",
        },
        "options": [],
        "questions": questions,
        "terminalAsk": true,
        "askId": ask.id,
    })
}

fn strip_recommended_prefix(text: &str) -> &str {
    let trimmed = text.trim();
    const PREFIX: &str = "(recommended)";
    if let Some(head) = trimmed.get(..PREFIX.len()) {
        if head.eq_ignore_ascii_case(PREFIX) {
            let rest = trimmed[PREFIX.len()..].trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    trimmed
}

fn strip_leading_option_number(text: &str) -> &str {
    let trimmed = text.trim();
    let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return trimmed;
    }
    let after = &trimmed[digits_len..];
    for sep in [". ", ".", "、", ") ", ")", ": ", "："] {
        if let Some(rest) = after.strip_prefix(sep) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    trimmed
}

pub(crate) fn match_option_index(options: &[String], candidate: &str) -> Option<usize> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. 精确匹配原文本
    if let Some(idx) = options.iter().position(|opt| opt.trim() == trimmed) {
        return Some(idx);
    }
    // 2. 大小写不敏感或去除 `(Recommended)` 前缀匹配
    let cand_norm = strip_recommended_prefix(trimmed);
    if let Some(idx) = options.iter().position(|opt| {
        let opt_trim = opt.trim();
        opt_trim.eq_ignore_ascii_case(trimmed)
            || strip_recommended_prefix(opt_trim).eq_ignore_ascii_case(cand_norm)
    }) {
        return Some(idx);
    }
    // 3. 纯 1-based 数字序号匹配（如 "1".."N"）
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(one_based) = trimmed.parse::<usize>() {
            if one_based >= 1 && one_based <= options.len() {
                return Some(one_based - 1);
            }
        }
    }
    // 4. 带有 "1. 选项名" / "1、选项名" 编号前缀的拷贝匹配
    let stripped_num = strip_leading_option_number(trimmed);
    if stripped_num != trimmed {
        let stripped_norm = strip_recommended_prefix(stripped_num);
        if let Some(idx) = options.iter().position(|opt| {
            let opt_trim = opt.trim();
            opt_trim.eq_ignore_ascii_case(stripped_num)
                || strip_recommended_prefix(opt_trim).eq_ignore_ascii_case(stripped_norm)
        }) {
            return Some(idx);
        }
    }
    None
}

pub(crate) fn is_skip_keyword(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "/skip" | "skip" | "/cancel" | "跳过" | "跳过全部" | "取消"
    )
}

fn submission_from_labels(question: &AgyAskQuestion, labels: &[String]) -> AgyAskSubmissionItem {
    let mut selected_indices = Vec::new();
    let mut custom_parts = Vec::new();
    for raw in labels {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some(idx) = match_option_index(&question.options, entry) {
            if question.is_multi_select {
                if !selected_indices.contains(&idx) {
                    selected_indices.push(idx);
                }
            } else if selected_indices.is_empty() {
                selected_indices.push(idx);
            }
        } else {
            custom_parts.push(entry.to_string());
        }
    }
    let custom_text = custom_parts.join("; ");
    if !question.is_multi_select && !selected_indices.is_empty() && !custom_text.is_empty() {
        // 单选场景优先保留显式选中的选项；若用户仅填自定义文本才会走写屏。
        return AgyAskSubmissionItem {
            selected_indices,
            custom_text: String::new(),
            skipped: false,
        };
    }
    let skipped = selected_indices.is_empty() && custom_text.is_empty();
    AgyAskSubmissionItem {
        selected_indices,
        custom_text,
        skipped,
    }
}

/// 解析 `agy_ask` 命令的 `submissions` 数组，同时兼容索引格式与文本标签格式。
pub(crate) fn parse_remote_ask_submissions(
    questions: &[AgyAskQuestion],
    raw_submissions: &[Value],
) -> Vec<AgyAskSubmissionItem> {
    questions
        .iter()
        .enumerate()
        .map(|(qi, question)| {
            let Some(val) = raw_submissions.get(qi) else {
                return AgyAskSubmissionItem {
                    selected_indices: Vec::new(),
                    custom_text: String::new(),
                    skipped: true,
                };
            };
            if val["skipped"].as_bool().unwrap_or(false) {
                return AgyAskSubmissionItem {
                    selected_indices: Vec::new(),
                    custom_text: String::new(),
                    skipped: true,
                };
            }
            let mut selected_indices = Vec::new();
            let raw_indices = val
                .get("selectedIndices")
                .or_else(|| val.get("selected_indices"))
                .and_then(Value::as_array);
            if let Some(arr) = raw_indices {
                for item in arr {
                    if let Some(idx) = item.as_u64().map(|n| n as usize) {
                        if idx < question.options.len() && !selected_indices.contains(&idx) {
                            selected_indices.push(idx);
                        }
                    }
                }
            } else if let Some(idx) = val
                .get("selectedIndex")
                .or_else(|| val.get("selected_index"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
            {
                if idx < question.options.len() {
                    selected_indices.push(idx);
                }
            }

            let mut custom_text = val
                .get("customText")
                .or_else(|| val.get("custom_text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .trim()
                .to_string();

            if selected_indices.is_empty() && custom_text.is_empty() {
                if let Some(answers) = val.get("answers").and_then(Value::as_array) {
                    let labels: Vec<String> = answers
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    return submission_from_labels(question, &labels);
                }
            }

            if !question.is_multi_select && !selected_indices.is_empty() {
                selected_indices.truncate(1);
                custom_text.clear();
            }
            let skipped = selected_indices.is_empty() && custom_text.is_empty();
            AgyAskSubmissionItem {
                selected_indices,
                custom_text,
                skipped,
            }
        })
        .collect()
}

/// 将 `permission` 命令的 `optionId`（`JSON.stringify(string[][])` 或 `""`）解码为提问动作。
pub(crate) fn parse_permission_option_id_for_ask(
    questions: &[AgyAskQuestion],
    option_id: &str,
) -> ParsedAskAction {
    let trimmed = option_id.trim();
    if trimmed.is_empty() {
        return ParsedAskAction::SkipAll;
    }
    if let Ok(answers) = serde_json::from_str::<Vec<Vec<String>>>(trimmed) {
        let submissions: Vec<AgyAskSubmissionItem> = questions
            .iter()
            .enumerate()
            .map(|(qi, question)| match answers.get(qi) {
                Some(labels) => submission_from_labels(question, labels),
                None => AgyAskSubmissionItem {
                    selected_indices: Vec::new(),
                    custom_text: String::new(),
                    skipped: true,
                },
            })
            .collect();
        if submissions.iter().all(|s| s.skipped) {
            return ParsedAskAction::SkipAll;
        }
        return ParsedAskAction::Submit(submissions);
    }
    parse_free_text_for_ask(questions, trimmed)
}

fn match_single_question_free_text(
    question: &AgyAskQuestion,
    raw: &str,
) -> AgyAskSubmissionItem {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_skip_keyword(trimmed) {
        return AgyAskSubmissionItem {
            selected_indices: Vec::new(),
            custom_text: String::new(),
            skipped: true,
        };
    }
    if !question.is_multi_select {
        if let Some(idx) = match_option_index(&question.options, trimmed) {
            return AgyAskSubmissionItem {
                selected_indices: vec![idx],
                custom_text: String::new(),
                skipped: false,
            };
        }
        return AgyAskSubmissionItem {
            selected_indices: Vec::new(),
            custom_text: trimmed.to_string(),
            skipped: false,
        };
    }

    // 多选场景：先尝试整段作为一个选项精确匹配（兼容选项名自身含逗号）。
    if let Some(idx) = match_option_index(&question.options, trimmed) {
        return AgyAskSubmissionItem {
            selected_indices: vec![idx],
            custom_text: String::new(),
            skipped: false,
        };
    }
    let tokens: Vec<&str> = trimmed
        .split([',', '，', '、', ';', '；'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() > 1 {
        let mut matched = Vec::new();
        let mut all_matched = true;
        for tok in &tokens {
            if let Some(idx) = match_option_index(&question.options, tok) {
                if !matched.contains(&idx) {
                    matched.push(idx);
                }
            } else {
                all_matched = false;
                break;
            }
        }
        if all_matched && !matched.is_empty() {
            return AgyAskSubmissionItem {
                selected_indices: matched,
                custom_text: String::new(),
                skipped: false,
            };
        }
    }
    AgyAskSubmissionItem {
        selected_indices: Vec::new(),
        custom_text: trimmed.to_string(),
        skipped: false,
    }
}

fn parse_labeled_question_line(line: &str, total: usize) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix('A')
        .or_else(|| trimmed.strip_prefix('a'))
        .or_else(|| trimmed.strip_prefix('Q'))
        .or_else(|| trimmed.strip_prefix('q'))
        .unwrap_or(trimmed);
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let idx = rest[..digits_len].parse::<usize>().ok()?;
    if idx == 0 || idx > total {
        return None;
    }
    let after = &rest[digits_len..];
    for sep in [":", "：", ".", "、", ")"] {
        if let Some(body) = after.strip_prefix(sep) {
            return Some((idx - 1, body.trim()));
        }
    }
    None
}

/// 将远程聊天框发来的自由文本转换为当前待回答提问的结构化作答或跳过动作。
pub(crate) fn parse_free_text_for_ask(
    questions: &[AgyAskQuestion],
    text: &str,
) -> ParsedAskAction {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() || is_skip_keyword(trimmed) {
        return ParsedAskAction::SkipAll;
    }
    if questions.is_empty() {
        return ParsedAskAction::SkipAll;
    }
    if questions.len() == 1 {
        return ParsedAskAction::Submit(vec![match_single_question_free_text(
            &questions[0],
            trimmed,
        )]);
    }

    let total = questions.len();
    // 1. 尝试解析多题标注格式（如 `A1: ...` / `1: ...` / `1. ...`）
    let mut buckets: Vec<Vec<&str>> = vec![Vec::new(); total];
    let mut current_slot: Option<usize> = None;
    let mut distinct_labels = 0usize;
    let mut seen_slot = vec![false; total];
    for line in trimmed.lines() {
        if let Some((slot, body)) = parse_labeled_question_line(line, total) {
            if !seen_slot[slot] {
                seen_slot[slot] = true;
                distinct_labels += 1;
            }
            current_slot = Some(slot);
            if !body.is_empty() {
                buckets[slot].push(body);
            }
        } else if let Some(slot) = current_slot {
            buckets[slot].push(line);
        }
    }
    if distinct_labels >= 2 {
        let submissions: Vec<AgyAskSubmissionItem> = questions
            .iter()
            .enumerate()
            .map(|(qi, q)| {
                let joined = buckets[qi].join("\n");
                match_single_question_free_text(q, &joined)
            })
            .collect();
        return ParsedAskAction::Submit(submissions);
    }

    // 2. 若非空行数恰好等于问题数，逐行对应每一题
    let non_empty_lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty_lines.len() == total {
        let submissions: Vec<AgyAskSubmissionItem> = questions
            .iter()
            .zip(non_empty_lines.iter())
            .map(|(q, line)| match_single_question_free_text(q, line))
            .collect();
        return ParsedAskAction::Submit(submissions);
    }

    // 3. 单段自由文本：作为第 1 题回答并跳过其余题，避免多题 TUI 卡在后续题目。
    let mut submissions = Vec::with_capacity(total);
    submissions.push(match_single_question_free_text(&questions[0], trimmed));
    for _ in 1..total {
        submissions.push(AgyAskSubmissionItem {
            selected_indices: Vec::new(),
            custom_text: String::new(),
            skipped: true,
        });
    }
    ParsedAskAction::Submit(submissions)
}

fn digit_bytes(one_based: usize) -> Vec<u8> {
    vec![b'0' + (one_based as u8)]
}

fn push_move_steps(steps: &mut Vec<TerminalKeyStep>, from: usize, to: usize) {
    if from == to {
        return;
    }
    let (bytes, count) = if to > from {
        (KEY_DOWN, to - from)
    } else {
        (KEY_UP, from - to)
    };
    for _ in 0..count {
        steps.push(TerminalKeyStep::Bytes {
            bytes: bytes.to_vec(),
            delay_after_ms: 25,
        });
    }
}

/// 为全部问题生成逐题按 Esc 跳过的终端按键序列（间隔 > 50ms 以避开 BubbleTea ESC 序列合并）。
pub(crate) fn build_agy_ask_skip_steps(question_count: usize) -> Vec<TerminalKeyStep> {
    (0..question_count)
        .map(|_| TerminalKeyStep::Bytes {
            bytes: KEY_ESC.to_vec(),
            delay_after_ms: 90,
        })
        .collect()
}

/// 根据 `agy` TUI `AskQuestionModel` 状态机将结构化回答编码为有序 PTY 键位步骤，
/// 与 `src/agyTerminalPrompt.ts` 的 `buildAgyAskKeySteps` 保持逐字节一致。
pub(crate) fn build_agy_ask_key_steps(
    questions: &[AgyAskQuestion],
    submissions: &[AgyAskSubmissionItem],
) -> Vec<TerminalKeyStep> {
    let mut steps = Vec::new();
    for (qi, q) in questions.iter().enumerate() {
        let sub = submissions.get(qi);
        let option_count = q.options.len();
        let mut valid_selected = Vec::new();
        if let Some(sub) = sub {
            for &idx in &sub.selected_indices {
                if idx < option_count && !valid_selected.contains(&idx) {
                    valid_selected.push(idx);
                }
            }
        }
        let custom = sub
            .map(|s| {
                s.custom_text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .trim()
                    .to_string()
            })
            .unwrap_or_default();
        let skipped = sub.is_some_and(|s| s.skipped);

        if skipped || (valid_selected.is_empty() && custom.is_empty()) {
            steps.push(TerminalKeyStep::Bytes {
                bytes: KEY_ESC.to_vec(),
                delay_after_ms: 90,
            });
            continue;
        }

        if !q.is_multi_select {
            if let Some(&idx) = valid_selected.first() {
                if idx < 9 {
                    steps.push(TerminalKeyStep::Bytes {
                        bytes: digit_bytes(idx + 1),
                        delay_after_ms: 85,
                    });
                } else {
                    push_move_steps(&mut steps, 0, idx);
                    steps.push(TerminalKeyStep::Bytes {
                        bytes: KEY_ENTER.to_vec(),
                        delay_after_ms: 85,
                    });
                }
            } else {
                if option_count < 9 {
                    steps.push(TerminalKeyStep::Bytes {
                        bytes: digit_bytes(option_count + 1),
                        delay_after_ms: 150,
                    });
                } else {
                    push_move_steps(&mut steps, 0, option_count);
                    steps.push(TerminalKeyStep::Bytes {
                        bytes: KEY_ENTER.to_vec(),
                        delay_after_ms: 150,
                    });
                }
                steps.push(TerminalKeyStep::Text {
                    text: custom,
                    delay_after_ms: 100,
                });
                steps.push(TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 150,
                });
            }
            continue;
        }

        let mut sorted = valid_selected;
        sorted.sort_unstable();
        let mut cursor = 0usize;
        for idx in sorted {
            if idx < 9 {
                steps.push(TerminalKeyStep::Bytes {
                    bytes: digit_bytes(idx + 1),
                    delay_after_ms: 45,
                });
            } else {
                push_move_steps(&mut steps, cursor, idx);
                steps.push(TerminalKeyStep::Bytes {
                    bytes: KEY_SPACE.to_vec(),
                    delay_after_ms: 45,
                });
            }
            cursor = idx;
        }
        if !custom.is_empty() {
            if option_count < 9 {
                steps.push(TerminalKeyStep::Bytes {
                    bytes: digit_bytes(option_count + 1),
                    delay_after_ms: 150,
                });
            } else {
                push_move_steps(&mut steps, cursor, option_count);
                steps.push(TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 150,
                });
            }
            steps.push(TerminalKeyStep::Text {
                text: custom,
                delay_after_ms: 100,
            });
            steps.push(TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 150,
            });
        } else {
            steps.push(TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 90,
            });
        }
    }
    steps
}

/// 将多行文本编码为 UTF-8 安全、适合 Windows ConPTY 的字节分块，
/// 行间插入原子 2 字节软换行 `ESC + CR`（`[0x1b, 0x0d]`），末尾不附带提交回车。
pub(crate) fn encode_soft_multiline_chunks(text: &str, max_chunk_bytes: usize) -> Vec<Vec<u8>> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.is_empty() {
        return Vec::new();
    }
    let limit = max_chunk_bytes.max(4);
    let mut chunks = Vec::new();

    for (line_idx, line) in normalized.split('\n').enumerate() {
        if line_idx > 0 {
            chunks.push(SOFT_NEWLINE.to_vec());
        }
        if line.is_empty() {
            continue;
        }
        let mut buf = Vec::new();
        let mut char_buf = [0u8; 4];
        for ch in line.chars() {
            let encoded = ch.encode_utf8(&mut char_buf).as_bytes();
            if buf.len() + encoded.len() > limit && !buf.is_empty() {
                chunks.push(std::mem::take(&mut buf));
            }
            buf.extend_from_slice(encoded);
        }
        if !buf.is_empty() {
            chunks.push(buf);
        }
    }
    chunks
}

async fn write_text_chunks_with<F>(
    text: &str,
    conpty_chunk_mode: bool,
    mut write_fn: F,
) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    let max_chunk = if conpty_chunk_mode { 256 } else { 4096 };
    let chunks = encode_soft_multiline_chunks(text, max_chunk);
    for (i, chunk) in chunks.iter().enumerate() {
        let is_soft_newline = chunk.as_slice() == SOFT_NEWLINE;
        if is_soft_newline && i > 0 {
            sleep(Duration::from_millis(16)).await;
        }
        write_fn(chunk)?;
        if i + 1 < chunks.len() {
            let pause_ms = if is_soft_newline {
                24
            } else if conpty_chunk_mode {
                8
            } else {
                0
            };
            if pause_ms > 0 {
                sleep(Duration::from_millis(pause_ms)).await;
            }
        }
    }
    Ok(())
}

async fn execute_key_steps_with<F>(
    steps: &[TerminalKeyStep],
    conpty_chunk_mode: bool,
    mut write_fn: F,
) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    for (i, step) in steps.iter().enumerate() {
        let delay_ms = match step {
            TerminalKeyStep::Bytes {
                bytes,
                delay_after_ms,
            } => {
                if !bytes.is_empty() {
                    write_fn(bytes)?;
                }
                *delay_after_ms
            }
            TerminalKeyStep::Text {
                text,
                delay_after_ms,
            } => {
                write_text_chunks_with(text, conpty_chunk_mode, &mut write_fn).await?;
                *delay_after_ms
            }
        };
        if delay_ms > 0 && i + 1 < steps.len() {
            sleep(Duration::from_millis(delay_ms)).await;
        }
    }
    Ok(())
}

pub(crate) async fn execute_key_steps_on_thread(
    terminals: &TerminalManager,
    thread_id: &str,
    steps: &[TerminalKeyStep],
) -> Result<(), String> {
    if steps.is_empty() {
        return Err("未生成可执行的提问按键序列".into());
    }
    if !terminals.has_live_session_for_thread(thread_id) {
        return Err("CLI 终端未运行，无法回答提问".into());
    }
    let lock = thread_write_lock(thread_id);
    let _guard = lock.lock().await;
    execute_key_steps_with(steps, cfg!(windows), |bytes| {
        terminals.write_to_thread(thread_id, bytes)
    })
    .await
}

/// `Ok(false)` means no bytes were written; after any write error replay is unsafe.
pub(crate) async fn write_callback_to_pty(
    terminals: &TerminalManager,
    thread_id: &str,
    pty_id: &str,
    session: &Arc<crate::workspace_terminal::Session>,
    payload: &str,
    image_paths: &[String],
    claim_delivery: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let lock = thread_write_lock(thread_id);
    let _guard = lock.lock().await;
    if session.is_closed() || !terminals.pty_is_idle(pty_id) || !claim_delivery() {
        return Ok(false);
    }
    write_prompt_with_images_to_session(session.clone(), payload, image_paths, &[]).await?;
    Ok(true)
}

/// 将带图片的提示词直写到已运行的反重力 CLI PTY：
/// 先尝试以原生图片方式粘贴 `native_image_paths`（失败路径自动并入 `fallback_paths` 降级为文本路径），
/// 再通过后端单次快速写入正文并发送回车。
pub(crate) async fn write_prompt_with_images_to_live_thread(
    terminals: &TerminalManager,
    thread_id: &str,
    text: &str,
    native_image_paths: &[String],
    fallback_paths: &[String],
) -> Result<(), String> {
    let lock = thread_write_lock(thread_id);
    let _guard = lock.lock().await;
    let session = terminals
        .live_session_for_thread(thread_id)
        .ok_or("CLI 终端未运行")?;
    write_prompt_with_images_to_session(session, text, native_image_paths, fallback_paths).await
}

// Keep the paste and submit on the exact same PTY under the caller's write
// lock. Another viewer can resume the same thread while a paste is in flight.
async fn write_prompt_with_images_to_session(
    session: Arc<crate::workspace_terminal::Session>,
    text: &str,
    native_image_paths: &[String],
    fallback_paths: &[String],
) -> Result<(), String> {
    let paste_res = crate::workspace_terminal::paste_pty_images(
        session.clone(),
        native_image_paths.to_vec(),
    ).await;
    let mut merged_fallback = paste_res.fallback_paths;
    merged_fallback.extend(fallback_paths.iter().cloned());
    let payload = crate::workspace_terminal::format_agy_prompt_after_image_paste(
        text,
        paste_res.pasted_paths.len(),
        &merged_fallback,
        true,
    );
    if !paste_res.pasted_paths.is_empty() {
        sleep(Duration::from_millis(120)).await;
    }
    let allow_editor_fast_path = paste_res.pasted_paths.is_empty();
    crate::workspace_terminal::write_prompt_to_session(
        session,
        payload,
        crate::workspace_terminal::TerminalPromptSubmitMode::Enter,
        false,
        allow_editor_fast_path,
    )
    .await
}

/// 向运行中的 CLI 终端发送 `esc_count` 次 Esc（多题 `ask_question` 需逐题取消）。
pub(crate) async fn send_cancel_to_live_thread(
    terminals: &TerminalManager,
    thread_id: &str,
    esc_count: usize,
) -> Result<(), String> {
    if !terminals.has_live_session_for_thread(thread_id) {
        return Err("CLI 终端未运行，无法中断".into());
    }
    let count = esc_count.max(1);
    let steps = build_agy_ask_skip_steps(count);
    let lock = thread_write_lock(thread_id);
    let _guard = lock.lock().await;
    execute_key_steps_with(&steps, cfg!(windows), |bytes| {
        terminals.write_to_thread(thread_id, bytes)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_terminal::AgyTurnResponse;

    fn sample_question(question: &str, options: &[&str], multi: bool) -> AgyAskQuestion {
        AgyAskQuestion {
            question: question.to_string(),
            options: options.iter().map(|s| s.to_string()).collect(),
            is_multi_select: multi,
            answers: Vec::new(),
            skipped: false,
        }
    }

    fn sample_ask(id: &str, step_index: u64, questions: Vec<AgyAskQuestion>) -> AgyAskBlock {
        AgyAskBlock {
            id: id.to_string(),
            step_index,
            preamble: Some("先确认以下选项：".to_string()),
            questions,
            status: AgyAskStatus::Pending,
            raw_answer: None,
            timestamp: Some(1000),
        }
    }

    fn sample_turn(index: usize, prompt: &str, asks: Vec<AgyAskBlock>) -> AgyTurn {
        AgyTurn {
            index,
            prompt: prompt.to_string(),
            prompt_timestamp: 1000 * index as i64,
            asks,
            ..Default::default()
        }
    }

    #[test]
    fn key_steps_match_frontend_state_machine_for_all_ask_shapes() {
        // 1. Single-select 1..9 uses direct digit key without Enter.
        let single_fast = build_agy_ask_key_steps(
            &[sample_question("Pick", &["Alpha", "Beta"], false)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![1],
                custom_text: String::new(),
                skipped: false,
            }],
        );
        assert_eq!(
            single_fast,
            vec![TerminalKeyStep::Bytes {
                bytes: vec![0x32],
                delay_after_ms: 85,
            }]
        );

        // 2. Single-select >= 10 uses 9 Downs + Enter.
        let eleven: Vec<String> = (1..=11).map(|i| format!("Opt {i}")).collect();
        let eleven_refs: Vec<&str> = eleven.iter().map(String::as_str).collect();
        let single_overflow = build_agy_ask_key_steps(
            &[sample_question("Pick", &eleven_refs, false)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![9],
                custom_text: String::new(),
                skipped: false,
            }],
        );
        assert_eq!(single_overflow.len(), 10);
        for step in &single_overflow[..9] {
            assert_eq!(
                step,
                &TerminalKeyStep::Bytes {
                    bytes: KEY_DOWN.to_vec(),
                    delay_after_ms: 25,
                }
            );
        }
        assert_eq!(
            single_overflow[9],
            TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 85,
            }
        );

        // 3. Single-select write-in (< 9 options): digit(optionCount+1), text, Enter.
        let single_custom = build_agy_ask_key_steps(
            &[sample_question("Pick", &["A", "B"], false)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![],
                custom_text: "custom\nline".into(),
                skipped: false,
            }],
        );
        assert_eq!(
            single_custom,
            vec![
                TerminalKeyStep::Bytes {
                    bytes: vec![0x33],
                    delay_after_ms: 150,
                },
                TerminalKeyStep::Text {
                    text: "custom\nline".into(),
                    delay_after_ms: 100,
                },
                TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 150,
                },
            ]
        );

        // 4. Single-select write-in (>= 9 options): optionCount Downs + Enter, text, Enter.
        let nine: Vec<String> = (1..=9).map(|i| format!("Opt {i}")).collect();
        let nine_refs: Vec<&str> = nine.iter().map(String::as_str).collect();
        let single_custom_large = build_agy_ask_key_steps(
            &[sample_question("Pick", &nine_refs, false)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![],
                custom_text: "other".into(),
                skipped: false,
            }],
        );
        assert_eq!(single_custom_large.len(), 12);
        assert_eq!(
            single_custom_large[9],
            TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 150,
            }
        );
        assert_eq!(
            single_custom_large[10],
            TerminalKeyStep::Text {
                text: "other".into(),
                delay_after_ms: 100,
            }
        );

        // 5. Multi-select (<9) + unsorted indices -> sorted toggles then Enter.
        let multi = build_agy_ask_key_steps(
            &[sample_question("Features", &["X", "Y", "Z"], true)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![2, 0],
                custom_text: String::new(),
                skipped: false,
            }],
        );
        assert_eq!(
            multi,
            vec![
                TerminalKeyStep::Bytes {
                    bytes: vec![0x31],
                    delay_after_ms: 45,
                },
                TerminalKeyStep::Bytes {
                    bytes: vec![0x33],
                    delay_after_ms: 45,
                },
                TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 90,
                },
            ]
        );

        // 6. Multi-select >= 10 options + write-in: digit 2, 8 Downs, Space, 2 Downs, Enter, text, Enter.
        let multi_overflow = build_agy_ask_key_steps(
            &[sample_question("Features", &eleven_refs, true)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![1, 9],
                custom_text: "extra".into(),
                skipped: false,
            }],
        );
        assert_eq!(
            multi_overflow[0],
            TerminalKeyStep::Bytes {
                bytes: vec![0x32],
                delay_after_ms: 45,
            }
        );
        assert_eq!(
            multi_overflow[9],
            TerminalKeyStep::Bytes {
                bytes: KEY_SPACE.to_vec(),
                delay_after_ms: 45,
            }
        );
        assert_eq!(
            multi_overflow[12],
            TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 150,
            }
        );
        assert_eq!(
            multi_overflow[13],
            TerminalKeyStep::Text {
                text: "extra".into(),
                delay_after_ms: 100,
            }
        );
        assert_eq!(
            multi_overflow[14],
            TerminalKeyStep::Bytes {
                bytes: KEY_ENTER.to_vec(),
                delay_after_ms: 150,
            }
        );

        // 7. Mixed multi-question (single + skipped + multi with custom).
        let mixed = build_agy_ask_key_steps(
            &[
                sample_question("Q1", &["Yes", "No"], false),
                sample_question("Q2", &["P1", "P2"], false),
                sample_question("Q3", &["F1", "F2"], true),
            ],
            &[
                AgyAskSubmissionItem {
                    selected_indices: vec![0],
                    custom_text: String::new(),
                    skipped: false,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![],
                    custom_text: String::new(),
                    skipped: true,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![1],
                    custom_text: "more".into(),
                    skipped: false,
                },
            ],
        );
        assert_eq!(
            mixed,
            vec![
                TerminalKeyStep::Bytes {
                    bytes: vec![0x31],
                    delay_after_ms: 85,
                },
                TerminalKeyStep::Bytes {
                    bytes: KEY_ESC.to_vec(),
                    delay_after_ms: 90,
                },
                TerminalKeyStep::Bytes {
                    bytes: vec![0x32],
                    delay_after_ms: 45,
                },
                TerminalKeyStep::Bytes {
                    bytes: vec![0x33],
                    delay_after_ms: 150,
                },
                TerminalKeyStep::Text {
                    text: "more".into(),
                    delay_after_ms: 100,
                },
                TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 150,
                },
            ]
        );

        // 8. Skip steps space ESC by >= 80ms.
        let skips = build_agy_ask_skip_steps(3);
        assert_eq!(skips.len(), 3);
        assert!(skips.iter().all(|s| {
            matches!(s, TerminalKeyStep::Bytes { bytes, delay_after_ms } if bytes == KEY_ESC && *delay_after_ms >= 80)
        }));
    }

    #[test]
    fn permission_projection_and_reverse_decoding_cover_recommended_multi_custom_and_skip() {
        let ask = sample_ask(
            "3:0",
            3,
            vec![
                sample_question("选择方案", &["(Recommended) 方案A", "方案B"], false),
                sample_question("选择特性", &["日志", "单测", "缓存"], true),
            ],
        );
        let perm = synthesize_terminal_ask_permission("thread-uuid-1", &ask);
        assert_eq!(perm["threadId"], "thread-uuid-1");
        assert_eq!(perm["agentKind"], "antigravity");
        assert_eq!(perm["requestKey"], "agy-term-ask:thread-uuid-1:3:0");
        assert_eq!(perm["options"], json!([]));
        assert_eq!(perm["terminalAsk"], true);
        assert_eq!(perm["askId"], "3:0");
        assert_eq!(perm["questions"].as_array().unwrap().len(), 2);
        assert_eq!(perm["questions"][0]["header"], "问题 1");
        assert_eq!(perm["questions"][0]["multiple"], false);
        assert_eq!(perm["questions"][0]["custom"], true);
        assert_eq!(perm["questions"][0]["options"][0]["label"], "(Recommended) 方案A");
        assert_eq!(perm["questions"][1]["header"], "问题 2");
        assert_eq!(perm["questions"][1]["multiple"], true);

        // Request key round-trip preserves colon inside ask_id.
        assert_eq!(
            parse_terminal_ask_request_key("agy-term-ask:thread-uuid-1:3:0"),
            Some(("thread-uuid-1", "3:0"))
        );
        assert_eq!(parse_terminal_ask_request_key("agy-elicit-1"), None);

        // Reverse decoding: matches stripped `(Recommended)` label + multi-select + custom write-in.
        let option_id = json!([["方案A"], ["日志", "缓存", "额外指标"]]).to_string();
        assert_eq!(
            parse_permission_option_id_for_ask(&ask.questions, &option_id),
            ParsedAskAction::Submit(vec![
                AgyAskSubmissionItem {
                    selected_indices: vec![0],
                    custom_text: String::new(),
                    skipped: false,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![0, 2],
                    custom_text: "额外指标".into(),
                    skipped: false,
                },
            ])
        );

        // Empty optionId declines/skips all questions.
        assert_eq!(
            parse_permission_option_id_for_ask(&ask.questions, ""),
            ParsedAskAction::SkipAll
        );
    }

    #[test]
    fn free_text_routing_handles_digits_labels_multiselect_multiline_and_skip() {
        let single_q = vec![sample_question(
            "选择语言",
            &["(Recommended) Rust", "Go", "TypeScript"],
            false,
        )];
        assert_eq!(
            parse_free_text_for_ask(&single_q, "2"),
            ParsedAskAction::Submit(vec![AgyAskSubmissionItem {
                selected_indices: vec![1],
                custom_text: String::new(),
                skipped: false,
            }])
        );
        assert_eq!(
            parse_free_text_for_ask(&single_q, "rust"),
            ParsedAskAction::Submit(vec![AgyAskSubmissionItem {
                selected_indices: vec![0],
                custom_text: String::new(),
                skipped: false,
            }])
        );
        assert_eq!(
            parse_free_text_for_ask(&single_q, "用 Python 写脚本"),
            ParsedAskAction::Submit(vec![AgyAskSubmissionItem {
                selected_indices: vec![],
                custom_text: "用 Python 写脚本".into(),
                skipped: false,
            }])
        );
        assert_eq!(
            parse_free_text_for_ask(&single_q, "/skip"),
            ParsedAskAction::SkipAll
        );
        assert_eq!(
            parse_free_text_for_ask(&single_q, "跳过"),
            ParsedAskAction::SkipAll
        );

        let multi_q = vec![sample_question("特性", &["日志", "监控", "单测"], true)];
        assert_eq!(
            parse_free_text_for_ask(&multi_q, "1, 3"),
            ParsedAskAction::Submit(vec![AgyAskSubmissionItem {
                selected_indices: vec![0, 2],
                custom_text: String::new(),
                skipped: false,
            }])
        );
        assert_eq!(
            parse_free_text_for_ask(&multi_q, "日志，单测"),
            ParsedAskAction::Submit(vec![AgyAskSubmissionItem {
                selected_indices: vec![0, 2],
                custom_text: String::new(),
                skipped: false,
            }])
        );

        let two_q = vec![
            sample_question("语言", &["Rust", "Go"], false),
            sample_question("特性", &["日志", "单测"], true),
        ];
        // Labeled lines map directly to each question.
        assert_eq!(
            parse_free_text_for_ask(&two_q, "A1: Rust\nA2: 1, 2"),
            ParsedAskAction::Submit(vec![
                AgyAskSubmissionItem {
                    selected_indices: vec![0],
                    custom_text: String::new(),
                    skipped: false,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![0, 1],
                    custom_text: String::new(),
                    skipped: false,
                },
            ])
        );
        // Exact N non-empty lines map 1-to-1.
        assert_eq!(
            parse_free_text_for_ask(&two_q, "2\n单测"),
            ParsedAskAction::Submit(vec![
                AgyAskSubmissionItem {
                    selected_indices: vec![1],
                    custom_text: String::new(),
                    skipped: false,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![1],
                    custom_text: String::new(),
                    skipped: false,
                },
            ])
        );
        // Single free-text sentence for multi-question ask goes to Q1 and skips Q2 so turn unblocks.
        assert_eq!(
            parse_free_text_for_ask(&two_q, "先用 Rust，两项特性都要"),
            ParsedAskAction::Submit(vec![
                AgyAskSubmissionItem {
                    selected_indices: vec![],
                    custom_text: "先用 Rust，两项特性都要".into(),
                    skipped: false,
                },
                AgyAskSubmissionItem {
                    selected_indices: vec![],
                    custom_text: String::new(),
                    skipped: true,
                },
            ])
        );
    }

    #[test]
    fn find_active_pending_ask_skips_blank_trailing_turn_but_respects_newer_user_turn_and_responses() {
        let ask = sample_ask("2", 2, vec![sample_question("Q", &["A"], false)]);

        // Trailing completely blank turn does not hide pending ask.
        let turns_with_blank = vec![
            sample_turn(1, "u1", vec![ask.clone()]),
            sample_turn(2, "   ", vec![]),
        ];
        assert_eq!(
            find_active_pending_agy_ask(&turns_with_blank).map(|a| a.id.as_str()),
            Some("2")
        );

        // Newer turn with real user prompt hides older pending ask.
        let turns_with_newer_prompt = vec![
            sample_turn(1, "u1", vec![ask.clone()]),
            sample_turn(2, "u2", vec![]),
        ];
        assert!(find_active_pending_agy_ask(&turns_with_newer_prompt).is_none());

        // Trailing turn with background_tasks is NOT considered blank.
        let mut bg_turn = sample_turn(2, "", vec![]);
        bg_turn
            .background_tasks
            .push(crate::workspace_terminal::AgyBackgroundTask {
                id: "conv/task-1".into(),
                short_id: "1".into(),
                command: "cargo test".into(),
                running: true,
                started_at: Some(2000),
                status: Some("running".into()),
            });
        let turns_with_bg = vec![sample_turn(1, "u1", vec![ask.clone()]), bg_turn];
        assert!(find_active_pending_agy_ask(&turns_with_bg).is_none());

        // Earlier response (stepIndex < ask.stepIndex) keeps ask pending; later response resolves it.
        let mut with_early_resp = sample_turn(1, "u1", vec![ask.clone()]);
        with_early_resp.response = Some("阶段说明".into());
        with_early_resp.responses.push(AgyTurnResponse {
            step_index: 1,
            text: "阶段说明".into(),
            timestamp: Some(1100),
            model: None,
        });
        assert_eq!(
            find_active_pending_agy_ask(&[with_early_resp.clone()]).map(|a| a.id.as_str()),
            Some("2")
        );
        with_early_resp.responses.push(AgyTurnResponse {
            step_index: 3,
            text: "最终结论".into(),
            timestamp: Some(1200),
            model: None,
        });
        assert!(find_active_pending_agy_ask(&[with_early_resp]).is_none());
    }

    #[test]
    fn soft_multiline_chunks_preserve_utf8_and_atomic_esc_cr() {
        let chunks = encode_soft_multiline_chunks("你好世界\r\n第二行", 6);
        assert!(chunks.iter().any(|c| c.as_slice() == SOFT_NEWLINE));
        for chunk in &chunks {
            assert!(chunk.len() <= 6);
            if chunk.as_slice() != SOFT_NEWLINE {
                assert!(std::str::from_utf8(chunk).is_ok());
            }
        }
        let flattened: Vec<u8> = chunks.into_iter().flatten().collect();
        assert_eq!(
            String::from_utf8(flattened).unwrap(),
            "你好世界\x1b\r第二行"
        );
    }

    #[tokio::test]
    async fn execute_key_steps_writes_expected_sequence_including_multiline_write_in() {
        let steps = build_agy_ask_key_steps(
            &[sample_question("Pick", &["A", "B"], false)],
            &[AgyAskSubmissionItem {
                selected_indices: vec![],
                custom_text: "第一行\n第二行".into(),
                skipped: false,
            }],
        );
        let mut written: Vec<Vec<u8>> = Vec::new();
        execute_key_steps_with(&steps, true, |bytes| {
            written.push(bytes.to_vec());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(written.first().map(Vec::as_slice), Some(&[0x33][..]));
        assert!(written.iter().any(|b| b.as_slice() == SOFT_NEWLINE));
        assert_eq!(written.last().map(Vec::as_slice), Some(KEY_ENTER));
    }

    #[tokio::test]
    async fn first_question_custom_write_in_followed_by_options_advances_in_order() {
        let questions = vec![
            sample_question("传参方式", &["CLI 参数", "配置文件"], false),
            sample_question("目录位置", &["仅创建在 ~/.nova/skills/sql-picker", "仓库内"], false),
            sample_question("提取策略", &["(Recommended) 查 CLS refer", "精确匹配"], false),
        ];
        let submissions = vec![
            AgyAskSubmissionItem {
                selected_indices: vec![],
                custom_text: "看看skill的规范是用什么".into(),
                skipped: false,
            },
            AgyAskSubmissionItem {
                selected_indices: vec![0],
                custom_text: String::new(),
                skipped: false,
            },
            AgyAskSubmissionItem {
                selected_indices: vec![0],
                custom_text: String::new(),
                skipped: false,
            },
        ];
        let steps = build_agy_ask_key_steps(&questions, &submissions);
        assert_eq!(
            steps,
            vec![
                TerminalKeyStep::Bytes {
                    bytes: vec![0x33],
                    delay_after_ms: 150,
                },
                TerminalKeyStep::Text {
                    text: "看看skill的规范是用什么".into(),
                    delay_after_ms: 100,
                },
                TerminalKeyStep::Bytes {
                    bytes: KEY_ENTER.to_vec(),
                    delay_after_ms: 150,
                },
                TerminalKeyStep::Bytes {
                    bytes: vec![0x31],
                    delay_after_ms: 85,
                },
                TerminalKeyStep::Bytes {
                    bytes: vec![0x31],
                    delay_after_ms: 85,
                },
            ]
        );
        let mut written: Vec<Vec<u8>> = Vec::new();
        execute_key_steps_with(&steps, true, |bytes| {
            written.push(bytes.to_vec());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(written.first().map(Vec::as_slice), Some(&[0x33][..]));
        assert_eq!(written.get(1).map(|b| String::from_utf8_lossy(b)), Some("看看skill的规范是用什么".into()));
        assert_eq!(written.get(2).map(Vec::as_slice), Some(KEY_ENTER));
        assert_eq!(written.get(3).map(Vec::as_slice), Some(&[0x31][..]));
        assert_eq!(written.get(4).map(Vec::as_slice), Some(&[0x31][..]));
    }
}
