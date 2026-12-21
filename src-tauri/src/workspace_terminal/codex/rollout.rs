//! 原生 Codex CLI rollout（`$CODEX_HOME/sessions/**/rollout-*.jsonl`）定位与对话世界线解析。
//!
//! 对齐反重力 CLI / Devin CLI：会话 JSON 仅记录 `codex_session_id`（与可选 `codex_rollout_path` 提示），
//! 离线历史、搜索索引与换号接力文档均直接读取 Codex 原生落盘文件，不在 Nova `threads/*.json` 中冗余复制对话正文。

use super::{
    classify_cli_tool_call, parse_rfc3339_ms, truncate_cli_preview, AgyAskBlock, AgyAskQuestion,
    AgyAskStatus, AgyProcessItem, AgyTurn, AgyTurnResponse,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// 判断给定字符串是否为合法的 Codex 会话 UUID。
pub(crate) fn is_valid_codex_session_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty() && uuid::Uuid::parse_str(trimmed).is_ok()
}

/// 定位某 `codex_home` 下指定 `session_id` 对应的最新原生 rollout JSONL 路径。
///
/// 若提供 `hint_path` 且文件存在（且属于 `codex_home` 或有效 `.jsonl`），优先直接命中（O(1)）；
/// 否则逆序扫描 `$CODEX_HOME/sessions/YYYY/MM/DD/`，匹配文件名含 `<session_id>` 的最新 `.jsonl`。
pub(crate) fn find_codex_rollout_path(
    codex_home: &Path,
    session_id: &str,
    hint_path: Option<&str>,
) -> Option<PathBuf> {
    let sid = session_id.trim();
    if !is_valid_codex_session_id(sid) {
        return None;
    }
    if let Some(hint) = hint_path.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(hint);
        if candidate.is_file()
            && candidate
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        {
            return Some(candidate);
        }
    }

    let sessions_root = codex_home.join("sessions");
    if !sessions_root.is_dir() {
        return None;
    }

    let sid_lower = sid.to_ascii_lowercase();
    let exact_suffix = format!("-{sid_lower}.jsonl");
    let mut best_exact: Option<(std::time::SystemTime, PathBuf)> = None;
    let mut best_partial: Option<(std::time::SystemTime, PathBuf)> = None;

    let mut stack = vec![sessions_root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(|s| s.to_ascii_lowercase()) else {
                continue;
            };
            if !name.ends_with(".jsonl") || !name.contains(&sid_lower) {
                continue;
            }
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            if name.ends_with(&exact_suffix) {
                if best_exact.as_ref().is_none_or(|(t, _)| mtime > *t) {
                    best_exact = Some((mtime, path));
                }
            } else if best_partial.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best_partial = Some((mtime, path));
            }
        }
    }

    best_exact
        .or(best_partial)
        .map(|(_, path)| path)
}

/// A stale rollout hint or an ID mentioned in another session's title is
/// insufficient for an unattended launch in a pinned account.
pub(super) fn has_bound_session(home: &Path, sid: &str) -> bool {
    if !is_valid_codex_session_id(sid) {
        return false;
    }
    if find_codex_rollout_path(home, sid, None).is_some() {
        return true;
    }
    let Ok(file) = std::fs::File::open(home.join("session_index.jsonl")) else {
        return false;
    };
    BufReader::new(file).lines().map_while(Result::ok).any(|line| {
        serde_json::from_str::<Value>(&line).ok().is_some_and(|row| {
            row["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(sid))
        })
    })
}

/// 校验指定 `codex_home` 中是否存在可恢复的 Codex 会话。
pub(crate) fn codex_session_exists(
    codex_home: &Path,
    session_id: &str,
    hint_path: Option<&str>,
) -> bool {
    if !is_valid_codex_session_id(session_id) {
        return false;
    }
    if find_codex_rollout_path(codex_home, session_id, hint_path).is_some() {
        return true;
    }
    // 兜底：检查 session_index.jsonl 或 SQLite 会话库是否存在该 ID，兼容刚迁移到分页存储的会话。
    if read_codex_session_index_title(codex_home, session_id).is_some() {
        return true;
    }
    let idx_path = codex_home.join("session_index.jsonl");
    if let Ok(file) = std::fs::File::open(idx_path) {
        let sid_lower = session_id.trim().to_ascii_lowercase();
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if line.to_ascii_lowercase().contains(&sid_lower) {
                return true;
            }
        }
    }
    false
}

/// 从 `$CODEX_HOME/session_index.jsonl` 读取指定会话的最新标题。
pub(crate) fn read_codex_session_index_title(codex_home: &Path, session_id: &str) -> Option<String> {
    let sid = session_id.trim();
    if !is_valid_codex_session_id(sid) {
        return None;
    }
    let file = std::fs::File::open(codex_home.join("session_index.jsonl")).ok()?;
    let mut title = None;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(sid))
        {
            if let Some(name) = val["thread_name"]
                .as_str()
                .or_else(|| val["name"].as_str())
                .and_then(super::format_prompt_title)
            {
                title = Some(name);
            }
        }
    }
    title
}

/// 判断用户输入文本是否为 Codex 内部注入的环境/权限上下文块，而非用户真实提问。
fn is_codex_injected_context(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<environment_context>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<skills_instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<AGENTS")
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("<user_instructions>")
}

fn extract_content_parts(content: &Value) -> (String, Vec<String>) {
    let mut texts = Vec::new();
    let mut images = Vec::new();
    let mut has_inline_image = false;
    if let Some(s) = content.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            texts.push(trimmed.to_string());
        }
        return (texts.join("\n"), images);
    }
    if let Some(arr) = content.as_array() {
        for part in arr {
            let kind = part["type"].as_str().unwrap_or("");
            match kind {
                "text" | "Text" | "input_text" | "output_text" => {
                    if let Some(t) = part["text"].as_str() {
                        if !t.is_empty() {
                            texts.push(t.to_string());
                        }
                    }
                }
                "localImage" | "local_image" => {
                    if let Some(p) = part["path"].as_str().map(str::trim).filter(|p| !p.is_empty())
                    {
                        images.push(p.to_string());
                    }
                }
                "image" | "input_image" | "Image" => {
                    has_inline_image = true;
                }
                _ => {}
            }
        }
    }
    if has_inline_image && !texts.iter().any(|s| s.contains("[Image #")) && images.is_empty() {
        texts.insert(0, "[图片]".to_string());
    }
    (texts.join("\n"), images)
}

/// 解析 Codex `request_user_input` 工具调用的提问列表。
pub(crate) fn parse_codex_ask_questions(args: &Value) -> Option<Vec<AgyAskQuestion>> {
    let parsed_str;
    let obj = if args.is_object() {
        args
    } else if let Some(raw) = args.as_str() {
        parsed_str = serde_json::from_str::<Value>(raw).ok()?;
        &parsed_str
    } else {
        return None;
    };
    let arr = obj["questions"].as_array()?;
    let mut questions = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(question_text) = item["question"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let options: Vec<String> = item["options"]
            .as_array()
            .map(|opts| {
                opts.iter()
                    .filter_map(|opt| {
                        let label = opt
                            .as_str()
                            .or_else(|| opt["label"].as_str())
                            .or_else(|| opt["text"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())?;
                        Some(label.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let is_multi_select = item["multiSelect"]
            .as_bool()
            .or_else(|| item["multi_select"].as_bool())
            .or_else(|| item["is_multi_select"].as_bool())
            .unwrap_or(false);
        questions.push(AgyAskQuestion {
            question: question_text.to_string(),
            options,
            is_multi_select,
            answers: Vec::new(),
            skipped: false,
        });
    }
    (!questions.is_empty()).then_some(questions)
}

/// 将 Codex `ToolRequestUserInputResponse` JSON（`{ answers: { [qid]: { answers: [...] } } }`）应用到提问列表。
pub(crate) fn apply_codex_ask_answers(
    questions: &mut [AgyAskQuestion],
    question_ids: &[String],
    raw_output: &Value,
) -> (AgyAskStatus, Option<String>) {
    let parsed_str;
    let obj = if raw_output.is_object() {
        raw_output
    } else if let Some(raw) = raw_output.as_str() {
        let trimmed = raw.trim();
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            parsed_str = v;
            &parsed_str
        } else {
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("cancel") || lower.contains("declined") || lower.contains("dismiss") {
                return (
                    AgyAskStatus::Cancelled,
                    (!trimmed.is_empty()).then(|| trimmed.to_string()),
                );
            }
            super::parse_ask_question_output(trimmed, questions);
            return (
                AgyAskStatus::Answered,
                (!trimmed.is_empty()).then(|| trimmed.to_string()),
            );
        }
    } else {
        return (AgyAskStatus::Answered, None);
    };

    let Some(map) = obj["answers"].as_object() else {
        return (AgyAskStatus::Answered, None);
    };

    let mut summary_lines = Vec::new();
    let mut any_answered = false;
    for (idx, q) in questions.iter_mut().enumerate() {
        let entry = question_ids
            .get(idx)
            .and_then(|qid| map.get(qid))
            .or_else(|| map.get(&q.question));
        let vals: Vec<String> = entry
            .and_then(|v| v["answers"].as_array().or_else(|| v.as_array()))
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if vals.is_empty() {
            q.skipped = true;
        } else {
            any_answered = true;
            q.skipped = false;
            summary_lines.push(vals.join(", "));
            q.answers = vals;
        }
    }
    let raw = (!summary_lines.is_empty()).then(|| summary_lines.join("\n"));
    if any_answered {
        (AgyAskStatus::Answered, raw)
    } else {
        (AgyAskStatus::Cancelled, raw)
    }
}

/// 从单个 Codex rollout JSONL 文件解析完整对话轮次（兼容新版 `event_msg.item_completed` 与旧版 `response_item`）。
pub(crate) fn read_codex_rollout_turns(rollout_path: &Path) -> Vec<AgyTurn> {
    let Ok(file) = std::fs::File::open(rollout_path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);

    let mut turns: Vec<AgyTurn> = Vec::new();
    let mut current_model: Option<String> = None;
    let mut seen_item_ids: HashSet<String> = HashSet::new();
    let mut saw_structured_user_items = false;
    let mut step_counter = 0u64;
    // call_id -> (turn_index, ask_index, question_ids)
    let mut pending_asks: HashMap<String, (usize, usize, Vec<String>)> = HashMap::new();

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let entry_type = entry["type"].as_str().unwrap_or("");
        let payload = &entry["payload"];
        let entry_ts = parse_rfc3339_ms(entry["timestamp"].as_str());

        match entry_type {
            "turn_context" => {
                if let Some(m) = payload["model"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    current_model = Some(m.to_string());
                }
            }
            "event_msg" => {
                let ptype = payload["type"].as_str().unwrap_or("");
                match ptype {
                    "thread_settings_applied" => {
                        if let Some(m) = payload["thread_settings"]["model"]
                            .as_str()
                            .or_else(|| payload["model"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            current_model = Some(m.to_string());
                        }
                    }
                    "item_completed" => {
                        let item = &payload["item"];
                        let item_type = item["type"].as_str().unwrap_or("");
                        let item_id = item["id"].as_str().unwrap_or("").to_string();
                        if !item_id.is_empty() && !seen_item_ids.insert(item_id.clone()) {
                            continue;
                        }
                        let ts = payload["started_at_ms"]
                            .as_i64()
                            .or_else(|| item["started_at_ms"].as_i64())
                            .or_else(|| payload["completed_at_ms"].as_i64())
                            .unwrap_or(entry_ts);
                        match item_type {
                            "UserMessage" | "userMessage" => {
                                let (text, images) = extract_content_parts(&item["content"]);
                                let prompt = text.trim().to_string();
                                if prompt.is_empty() && images.is_empty() {
                                    continue;
                                }
                                saw_structured_user_items = true;
                                close_pending_asks_on_new_turn(&mut turns);
                                turns.push(AgyTurn {
                                    index: turns.len() + 1,
                                    prompt,
                                    images,
                                    prompt_timestamp: ts,
                                    model: current_model.clone(),
                                    ..Default::default()
                                });
                            }
                            "AgentMessage" | "agentMessage" | "Plan" | "plan" => {
                                let text = if let Some(s) = item["text"].as_str() {
                                    s.trim().to_string()
                                } else {
                                    extract_content_parts(&item["content"]).0.trim().to_string()
                                };
                                if text.is_empty() {
                                    continue;
                                }
                                if let Some(turn) = turns.last_mut() {
                                    step_counter += 1;
                                    let resp_ts = (ts > 0).then_some(ts);
                                    turn.responses.push(AgyTurnResponse {
                                        step_index: step_counter,
                                        text: text.clone(),
                                        timestamp: resp_ts,
                                        model: current_model.clone(),
                                    });
                                    turn.response = Some(text);
                                    turn.response_timestamp = resp_ts;
                                    if turn.model.is_none() {
                                        turn.model = current_model.clone();
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    "user_message" => {
                        if saw_structured_user_items {
                            continue;
                        }
                        let text = payload["message"]
                            .as_str()
                            .or_else(|| payload["text"].as_str())
                            .map(str::trim)
                            .unwrap_or_default()
                            .to_string();
                        let images: Vec<String> = payload["local_images"]
                            .as_array()
                            .or_else(|| payload["images"].as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        if text.is_empty() && images.is_empty() {
                            continue;
                        }
                        close_pending_asks_on_new_turn(&mut turns);
                        turns.push(AgyTurn {
                            index: turns.len() + 1,
                            prompt: text,
                            images,
                            prompt_timestamp: entry_ts,
                            model: current_model.clone(),
                            ..Default::default()
                        });
                    }
                    "agent_message" => {
                        if saw_structured_user_items {
                            continue;
                        }
                        let text = payload["message"]
                            .as_str()
                            .or_else(|| payload["text"].as_str())
                            .map(str::trim)
                            .unwrap_or_default()
                            .to_string();
                        if text.is_empty() {
                            continue;
                        }
                        if let Some(turn) = turns.last_mut() {
                            step_counter += 1;
                            let resp_ts = (entry_ts > 0).then_some(entry_ts);
                            turn.responses.push(AgyTurnResponse {
                                step_index: step_counter,
                                text: text.clone(),
                                timestamp: resp_ts,
                                model: current_model.clone(),
                            });
                            turn.response = Some(text);
                            turn.response_timestamp = resp_ts;
                        }
                    }
                    "task_complete" => {
                        if let Some(last_msg) = payload["last_agent_message"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some(turn) = turns.last_mut() {
                                let already_recorded = turn
                                    .responses
                                    .last()
                                    .is_some_and(|r| r.text.trim() == last_msg);
                                if !already_recorded {
                                    step_counter += 1;
                                    let resp_ts = (entry_ts > 0).then_some(entry_ts);
                                    turn.responses.push(AgyTurnResponse {
                                        step_index: step_counter,
                                        text: last_msg.to_string(),
                                        timestamp: resp_ts,
                                        model: current_model.clone(),
                                    });
                                    turn.response = Some(last_msg.to_string());
                                    turn.response_timestamp = resp_ts;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "response_item" => {
                let ptype = payload["type"].as_str().unwrap_or("");
                match ptype {
                    "function_call" => {
                        let name = payload["name"].as_str().unwrap_or("");
                        if name.eq_ignore_ascii_case("request_user_input")
                            || name.eq_ignore_ascii_case("ask_user_question")
                        {
                            let raw_args = &payload["arguments"];
                            if let Some(questions) = parse_codex_ask_questions(raw_args) {
                                let parsed_obj;
                                let args_obj = if raw_args.is_object() {
                                    Some(raw_args)
                                } else if let Some(s) = raw_args.as_str() {
                                    parsed_obj = serde_json::from_str::<Value>(s).ok();
                                    parsed_obj.as_ref()
                                } else {
                                    None
                                };
                                let q_ids: Vec<String> = args_obj
                                    .and_then(|o| o["questions"].as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .map(|q| {
                                                q["id"].as_str().unwrap_or_default().to_string()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let turn_idx = turns.len().saturating_sub(1);
                                if let Some(turn) = turns.last_mut() {
                                    step_counter += 1;
                                    let call_id = payload["call_id"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .to_string();
                                    let ask_id = if call_id.is_empty() {
                                        step_counter.to_string()
                                    } else {
                                        call_id.clone()
                                    };
                                    let ask_idx = turn.asks.len();
                                    turn.asks.push(AgyAskBlock {
                                        id: ask_id,
                                        step_index: step_counter,
                                        preamble: None,
                                        questions,
                                        status: AgyAskStatus::Pending,
                                        raw_answer: None,
                                        timestamp: (entry_ts > 0).then_some(entry_ts),
                                    });
                                    if !call_id.is_empty() {
                                        pending_asks.insert(call_id, (turn_idx, ask_idx, q_ids));
                                    }
                                }
                            }
                        } else if !name.is_empty() {
                            if let Some(turn) = turns.last_mut() {
                                step_counter += 1;
                                let call_id = payload["call_id"].as_str().unwrap_or("");
                                let (kind, title, locations, input_preview) =
                                    classify_cli_tool_call(name, &payload["arguments"]);
                                turn.process_items.push(AgyProcessItem {
                                    id: if call_id.is_empty() {
                                        format!("codex-call:{step_counter}")
                                    } else {
                                        format!("codex-call:{call_id}")
                                    },
                                    step_index: step_counter,
                                    item_type: "tool".into(),
                                    kind: Some(kind),
                                    title,
                                    status: Some("in_progress".into()),
                                    locations,
                                    input_preview,
                                    output_preview: None,
                                    timestamp: (entry_ts > 0).then_some(entry_ts),
                                    duration_ms: None,
                                });
                            }
                        }
                    }
                    "function_call_output" => {
                        if let Some(call_id) = payload["call_id"].as_str() {
                            if let Some((turn_idx, ask_idx, q_ids)) = pending_asks.remove(call_id) {
                                if let Some(ask) = turns
                                    .get_mut(turn_idx)
                                    .and_then(|t| t.asks.get_mut(ask_idx))
                                {
                                    let (status, raw) = apply_codex_ask_answers(
                                        &mut ask.questions,
                                        &q_ids,
                                        &payload["output"],
                                    );
                                    ask.status = status;
                                    ask.raw_answer = raw;
                                }
                            } else {
                                let target_id = format!("codex-call:{call_id}");
                                if let Some(proc_item) = turns
                                    .iter_mut()
                                    .rev()
                                    .find_map(|t| t.process_items.iter_mut().find(|p| p.id == target_id))
                                {
                                    proc_item.status = Some("completed".into());
                                    let out = payload["output"]
                                        .as_str()
                                        .map(|s| truncate_cli_preview(s, 2400))
                                        .filter(|s| !s.is_empty());
                                    if out.is_some() {
                                        proc_item.output_preview = out;
                                    }
                                }
                            }
                        }
                    }
                    "reasoning" => {
                        let summary = payload["summary"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v["text"].as_str().or_else(|| v.as_str()))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        let trimmed = summary.trim();
                        if !trimmed.is_empty() {
                            if let Some(turn) = turns.last_mut() {
                                step_counter += 1;
                                turn.process_items.push(AgyProcessItem {
                                    id: format!("codex-thought:{step_counter}"),
                                    step_index: step_counter,
                                    item_type: "thought".into(),
                                    kind: None,
                                    title: truncate_cli_preview(trimmed, 4000),
                                    status: None,
                                    locations: Vec::new(),
                                    input_preview: None,
                                    output_preview: None,
                                    timestamp: (entry_ts > 0).then_some(entry_ts),
                                    duration_ms: None,
                                });
                            }
                        }
                    }
                    // 兜底兼容非常旧版 rollout（无 event_msg.item_completed 且无 event_msg.user_message）
                    "message" if !saw_structured_user_items => {
                        let role = payload["role"].as_str().unwrap_or("");
                        let msg_id = payload["id"].as_str().unwrap_or("").to_string();
                        if !msg_id.is_empty() && !seen_item_ids.insert(msg_id) {
                            continue;
                        }
                        if role == "user" {
                            let (text, images) = extract_content_parts(&payload["content"]);
                            let trimmed = text.trim();
                            if (trimmed.is_empty() && images.is_empty())
                                || is_codex_injected_context(trimmed)
                            {
                                continue;
                            }
                            close_pending_asks_on_new_turn(&mut turns);
                            turns.push(AgyTurn {
                                index: turns.len() + 1,
                                prompt: trimmed.to_string(),
                                images,
                                prompt_timestamp: entry_ts,
                                model: current_model.clone(),
                                ..Default::default()
                            });
                        } else if role == "assistant" {
                            let (text, _) = extract_content_parts(&payload["content"]);
                            let trimmed = text.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Some(turn) = turns.last_mut() {
                                step_counter += 1;
                                let resp_ts = (entry_ts > 0).then_some(entry_ts);
                                turn.responses.push(AgyTurnResponse {
                                    step_index: step_counter,
                                    text: trimmed.to_string(),
                                    timestamp: resp_ts,
                                    model: current_model.clone(),
                                });
                                turn.response = Some(trimmed.to_string());
                                turn.response_timestamp = resp_ts;
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    turns
}

fn close_pending_asks_on_new_turn(turns: &mut [AgyTurn]) {
    if let Some(prev) = turns.last_mut() {
        for ask in &mut prev.asks {
            if ask.status == AgyAskStatus::Pending {
                ask.status = AgyAskStatus::Cancelled;
            }
        }
    }
}

/// 读取指定 `codex_home` 与 `session_id` 的完整世界线对话轮次。
pub(crate) fn read_codex_turns(
    codex_home: &Path,
    session_id: &str,
    hint_path: Option<&str>,
) -> Vec<AgyTurn> {
    let Some(path) = find_codex_rollout_path(codex_home, session_id, hint_path) else {
        return Vec::new();
    };
    read_codex_rollout_turns(&path)
}
