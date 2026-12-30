//! Personal Bot backing helpers: model resolution, work-session ledger,
//! summary helper, and brain-thread visibility isolation.
use crate::{
    lyra::{config, provider},
    settings::{ModelTarget, Scene},
    AgentKind, AppState, Item, Thread,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};
use tauri::State;

fn resolve(state: &AppState, model: &str) -> Result<config::Resolved, String> {
    if !state.agent_enabled(&AgentKind::Lyra) || model.trim().is_empty() {
        return Err("请选择启用的 Lyra 模型".into());
    }
    let simple = state.settings.lock().unwrap().simple_mode;
    if simple && state.scene_model(Scene::Lightweight)?.1 != model {
        return Err("简易模式仅支持中转站指定的模型，请重新选择".into());
    }
    let cfg = crate::lyra_complete::load_config(&state.config_dir)?;
    let target = config::resolve_model(&cfg, Some(model), &config::process_env())
        .map_err(|_| "模型配置不可用，请检查 Bot 的模型选择")?;
    verify_effort(model, &target)?;
    Ok(target)
}

pub(crate) fn verify_effort(selection: &str, target: &config::Resolved) -> Result<(), String> {
    if let Some((_, variant)) = selection.rsplit_once("/variant/") {
        if !config::bot_effort_matches(
            variant,
            target.thinking_level.as_deref(),
            target.model.supports_reasoning_effort,
        ) {
            return Err(format!(
                "请求的推理档 {variant} 与执行器配置不符或不可用，已停止"
            ));
        }
    }
    Ok(())
}

// Use the same explicit Lyra lightweight scene as Nova's other tool-free
// helpers. An empty scene must never select the provider's default model.
fn lightweight(state: &AppState) -> Result<(String, config::Resolved), String> {
    let guide = if state.settings.lock().unwrap().simple_mode {
        "目标机的受管轻量化场景不可用，请检查中转站连接和模型配置"
    } else {
        "请在目标机「设置 → 场景模型 → 轻量化」配置可用的 Lyra 模型"
    };
    let model = state.lyra_lightweight_model().ok_or(guide)?;
    let target = resolve(state, &model).map_err(|_| guide)?;
    Ok((model, target))
}

// Check before committing the user's input, including on a paired device.
#[tauri::command]
pub fn personal_bot_lightweight(state: State<'_, AppState>) -> Result<String, String> {
    lightweight(&state).map(|(model, _)| model)
}

#[tauri::command]
pub async fn bot_drive_listing(drive: String, only: String) -> Result<crate::bot_probe::Probe, String> {
    crate::bot_probe::explicit_drive_root(drive, only).await
}

// A WebView can disappear while the backing turn is still running. Read only
// that turn, never the previous answer or a later command on the same thread.
// Do not copy accumulated history, attachments or tool outputs on every poll.
fn brain_turn(items: &[Item], after: u64, expected: &str, running: bool) -> Value {
    let start = items.partition_point(|item| item.id() <= after);
    let mut rows = Vec::new();
    let mut matched = false;
    for item in &items[start..] {
        match item {
            Item::User { text, .. } => {
                if matched || !text.ends_with(&format!("【用户消息】\n{expected}")) {
                    return Value::Null;
                }
                matched = true;
            }
            Item::Turn { .. } => {
                if !matched {
                    return Value::Null;
                }
                rows.push(json!(item));
                break;
            }
            Item::Assistant { id, text, ts, .. } => rows.push(json!({"type":"assistant","id":id,"text":text,"ts":ts})),
            Item::System { .. } => rows.push(json!(item)),
            Item::Tool { id, call, .. } => {
                let mut row = json!({
                    "type": "tool", "id": id, "kind": call.kind, "title": call.title,
                    "status": call.status, "rawInput": call.raw_input,
                });
                if matches!(call.kind.as_str(), "bot_history" | "bot_read_session")
                    || (call.kind == "nova_control"
                        && call.status == "completed"
                        && crate::nova_control::is_mutating_action(
                            call.raw_input.as_ref().unwrap_or(&Value::Null),
                        ))
                {
                    row["rawOutput"] = call.raw_output.clone().unwrap_or(Value::Null);
                }
                rows.push(row);
            }
            Item::Thought { .. } => {}
        }
    }
    json!({ "running": running, "items": rows })
}

#[tauri::command]
pub fn bot_brain_turn(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    thread_id: String,
    after: u64,
    expected: String,
) -> Result<Value, String> {
    crate::workspace_terminal::require_main(&webview)?;
    let store = state.store.lock().unwrap();
    let Some(thread) = store.get(&thread_id).filter(|t| t.bot_brain && !t.terminal_thread) else {
        return Ok(Value::Null);
    };
    Ok(brain_turn(&thread.items, after, &expected, crate::is_running(&state, thread)))
}

#[tauri::command]
pub fn bot_mark_brain_thread(state: State<'_, AppState>, thread_id: String) -> Result<(), String> {
    let mut store = state.store.lock().unwrap();
    let thread = store.get_mut(&thread_id).ok_or("找不到指定 Bot 大脑会话")?;
    thread.bot_brain = true;
    store.save_thread(&thread_id);
    Ok(())
}

fn has_non_rollbackable_control_write(items: &[Item], after_item_id: u64) -> bool {
    items.iter().any(|item| match item {
        Item::Tool { id, call, .. } if *id > after_item_id && call.kind == "nova_control" => {
            let raw_input = call.raw_input.as_ref().unwrap_or(&Value::Null);
            if crate::nova_control::is_read_only_action(raw_input) {
                return false;
            }
            if call.status != "failed" {
                return true;
            }
            let err_text = call
                .content
                .iter()
                .filter_map(|c| c.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            crate::nova_control::is_uncertain_network_write(raw_input, &err_text)
        }
        _ => false,
    })
}

fn rollback_brain_turn_in_store(
    store: &mut crate::ThreadStore,
    thread_id: &str,
    after_item_id: u64,
    clear_session_id: bool,
) -> Result<(), String> {
    let thread = store.get_mut(thread_id).ok_or("找不到指定 Bot 大脑会话")?;
    if !thread.bot_brain {
        return Err("该会话不是 Bot 大脑会话，拒绝回滚".into());
    }
    if has_non_rollbackable_control_write(&thread.items, after_item_id) {
        return Err("本轮已执行或正在执行 Nova 设置/Skill 变更，拒绝回滚重放".into());
    }
    thread.items.retain(|i| i.id() <= after_item_id);
    thread.handoff_from = None;
    thread.pending_stage_context = None;
    if clear_session_id || thread.items.is_empty() {
        thread.acp_session_id = None;
    }
    store.save_thread(thread_id);
    if let Some(mut snapshot) = store.take_persist_snapshot() {
        if let Err(error) = crate::ThreadStore::write_persist_snapshot(&mut snapshot) {
            store.retry_persist_snapshot(&snapshot);
            return Err(format!("Bot 大脑回滚未能落盘：{error}"));
        }
    }
    Ok(())
}

/// Cleanly roll back a single aborted read-only turn on the Bot's persistent
/// `bot_brain` thread after handing the work off to an independent inferred
/// work executor (without forking the Bot's own brain model or thread).
#[tauri::command]
pub fn bot_rollback_brain_turn(
    state: State<'_, AppState>,
    thread_id: String,
    after_item_id: Option<u64>,
    user_input: Option<String>,
    prompt_text: Option<String>,
) -> Result<(), String> {
    let after = after_item_id.unwrap_or(0);
    let rollout_target = {
        let store = state.store.lock().unwrap();
        let thread = store.get(&thread_id).ok_or("找不到指定 Bot 大脑会话")?;
        if !thread.bot_brain {
            return Err("该会话不是 Bot 大脑会话，拒绝回滚".into());
        }
        if has_non_rollbackable_control_write(&thread.items, after) {
            return Err("本轮已执行或正在执行 Nova 设置/Skill 变更，拒绝回滚重放".into());
        }
        if thread.agent_kind == AgentKind::Lyra && thread.terminal_config.is_none() {
            thread
                .acp_session_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|sid| {
                    let retained_turns = thread
                        .items
                        .iter()
                        .filter(|i| i.id() <= after && matches!(i, Item::Turn { .. }))
                        .count();
                    (sid.to_string(), retained_turns)
                })
        } else {
            None
        }
    };

    let clear_session_id = if let Some((sid, retained_turns)) = rollout_target {
        let sessions_root = crate::lyra::config::Roots::global().sessions();
        match crate::lyra::rollout::truncate_before_turn(
            &sessions_root,
            &sid,
            prompt_text.as_deref(),
            user_input.as_deref(),
            Some(retained_turns),
        ) {
            Ok(0) => true,
            Ok(_) => false,
            Err(error) => {
                eprintln!("[personal_bot] truncate_before_turn 失败（{sid}）：{error}");
                false
            }
        }
    } else {
        after == 0
    };

    let mut store = state.store.lock().unwrap();
    rollback_brain_turn_in_store(&mut store, &thread_id, after, clear_session_id)
}

#[tauri::command]
pub async fn personal_bot_summarize(
    state: State<'_, AppState>,
    system_prompt: String,
    input: String,
    model: Option<String>,
) -> Result<String, String> {
    // A conversational retry must stay with the Bot's chosen provider.
    // Background helpers without an explicit model use the lightweight scene.
    let target = match model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        Some(selection) => resolve(&state, selection)?,
        None => lightweight(&state)?.1,
    };
    let msgs = vec![json!({
        "role": "user",
        "content": [{ "type": "text", "text": input.chars().take(8000).collect::<String>() }]
    })];
    let http = crate::lyra::route::client(&target.model).unwrap_or_else(provider::http_client);
    let mut text = String::new();
    let result = tokio::time::timeout(
        Duration::from_secs(45),
        provider::stream_chat(
            &http,
            &target.model,
            &target.api_key,
            Some("off"),
            &system_prompt,
            &msgs,
            &[],
            None,
            None,
            &Arc::new(AtomicBool::new(false)),
            &mut |event| {
                if let provider::StreamEvent::TextDelta(delta) = event {
                    text.push_str(&delta);
                }
            },
        ),
    )
    .await
    .map_err(|_| "摘要请求超时")?
    .map_err(|e| format!("摘要模型请求失败：{e}"))?;
    if let Some(err) = result.error_message {
        return Err(format!("摘要返回错误：{err}"));
    }
    if text.trim().is_empty() {
        return Err("未返回可用摘要".into());
    }
    Ok(text)
}

/// Metadata for an existing session the user picked in the Bot composer.
/// No transcript, file contents, project inventory, or generalized search.
#[tauri::command]
pub fn bot_inspect_session(state: State<'_, AppState>, thread_id: String) -> Result<Value, String> {
    let store = state.store.lock().unwrap();
    let thread = store.get(&thread_id).ok_or("找不到指定会话")?;
    if !ordinary_session(thread) {
        return Err("请选择普通 Nova 会话".into());
    }
    Ok(json!({
        "running": crate::is_running(&state, thread),
        "cursor": thread.items.last().map(Item::id).unwrap_or_default(),
        "reasoningEffort": thread.reasoning_effort,
        "report": Value::Null,
        "target": selection(thread),
        "terminal": thread.terminal_config.as_ref().map(|c| &c.mode)
    }))
}

fn ordinary_session(thread: &Thread) -> bool {
    !thread.subagent && !thread.experience_thread && !thread.employee_thread && !thread.bot_brain
}

fn sanitize_public_excerpt(text: &str, max_chars: usize) -> String {
    // Strip private <think>...</think> blocks if present in historical text.
    let mut cleaned = String::with_capacity(text.len().min(max_chars * 4));
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        cleaned.push_str(&rest[..start]);
        let after = &rest[start + 7..];
        if let Some(end) = after.find("</think>") {
            rest = &after[end + 8..];
        } else {
            rest = "";
            break;
        }
    }
    cleaned.push_str(rest);
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

/// Read-only Bot brain queries (`query_history` / `read_session`).
/// Strictly excludes `bot_brain`, subagents, experience/employee threads, and private thoughts.
pub async fn execute_bot_query(
    app: &tauri::AppHandle,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    use tauri::Manager;
    let state = app.state::<AppState>();
    let show_mcp = state.settings.lock().unwrap().show_automation_mcp_sessions;
    let config_dir = state.config_dir.clone();

    match name {
        "query_history" => {
            let query = args["query"].as_str().unwrap_or("").trim().to_string();
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, 12))
                .unwrap_or(6);

            enum Candidate {
                Direct {
                    id: String,
                    title: String,
                    cwd: String,
                    updated_at: i64,
                    running: bool,
                    snippet: String,
                },
                Cli {
                    thread: Thread,
                    running: bool,
                },
            }

            let candidates: Vec<Candidate> = {
                let store = state.store.lock().unwrap();
                let indexed = if query.is_empty() {
                    None
                } else {
                    store.indexed_candidates(&query)
                };
                let query_lower = query.to_lowercase();
                let mut threads_sorted: Vec<&Thread> = store
                    .threads
                    .iter()
                    .filter(|t| ordinary_session(t) && t.visible_in_history(show_mcp))
                    .collect();
                threads_sorted.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

                let mut out = Vec::new();
                for t in threads_sorted {
                    if out.len() >= limit * 4 {
                        break;
                    }
                    let running = crate::is_running(&state, t);
                    if query.is_empty() {
                        let snippet = t
                            .items
                            .iter()
                            .rev()
                            .find_map(|item| match item {
                                Item::Assistant { text, .. } | Item::User { text, .. }
                                    if !text.trim().is_empty() =>
                                {
                                    Some(sanitize_public_excerpt(text, 160))
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        out.push(Candidate::Direct {
                            id: t.id.clone(),
                            title: sanitize_public_excerpt(&t.title, 100),
                            cwd: t.cwd.clone(),
                            updated_at: t.updated_at,
                            running,
                            snippet,
                        });
                        if out.len() >= limit {
                            break;
                        }
                        continue;
                    }

                    let title_hit = t.title.to_lowercase().contains(&query_lower);
                    if crate::workspace_terminal::is_cli_terminal_thread(t) {
                        out.push(Candidate::Cli {
                            thread: t.clone(),
                            running,
                        });
                    } else if title_hit || indexed.as_ref().is_none_or(|ids| ids.contains(&t.id)) {
                        let hit_snippet = store
                            .history_search(&t.id, &query, 2)
                            .and_then(|h| h.hits.into_iter().next())
                            .map(|h| sanitize_public_excerpt(&h.snippet, 180));
                        if title_hit || hit_snippet.is_some() {
                            out.push(Candidate::Direct {
                                id: t.id.clone(),
                                title: sanitize_public_excerpt(&t.title, 100),
                                cwd: t.cwd.clone(),
                                updated_at: t.updated_at,
                                running,
                                snippet: hit_snippet.unwrap_or_default(),
                            });
                        }
                    }
                }
                out
            };

            let q_clone = query.clone();
            let matches = tokio::time::timeout(
                Duration::from_secs(4),
                tokio::task::spawn_blocking(move || {
                    let mut cache = crate::workspace_terminal::CliTurnsSearchCache::default();
                    let q_lower = q_clone.to_lowercase();
                    let mut out = Vec::new();
                    for cand in candidates {
                        if out.len() >= limit {
                            break;
                        }
                        match cand {
                            Candidate::Direct {
                                id,
                                title,
                                cwd,
                                updated_at,
                                running,
                                snippet,
                            } => {
                                out.push(json!({
                                    "id": id,
                                    "title": if title.is_empty() { "未命名会话".to_string() } else { title },
                                    "cwd": cwd,
                                    "updatedAt": updated_at,
                                    "running": running,
                                    "snippet": snippet,
                                }));
                            }
                            Candidate::Cli { thread, running } => {
                                let turns = cache.turns_for_thread(&config_dir, &thread);
                                let title_hit = thread.title.to_lowercase().contains(&q_lower);
                                let hit_snippet = crate::threads::search_cli_thread(&thread, &turns, &q_clone, 2)
                                    .and_then(|h| h.hits.into_iter().next())
                                    .map(|h| sanitize_public_excerpt(&h.snippet, 180));
                                if title_hit || hit_snippet.is_some() {
                                    let title = sanitize_public_excerpt(&thread.title, 100);
                                    out.push(json!({
                                        "id": thread.id,
                                        "title": if title.is_empty() { "未命名会话".to_string() } else { title },
                                        "cwd": thread.cwd,
                                        "updatedAt": thread.updated_at,
                                        "running": running,
                                        "snippet": hit_snippet.unwrap_or_default(),
                                    }));
                                }
                            }
                        }
                    }
                    out
                }),
            )
            .await
            .map_err(|_| "查询历史会话超时，请缩小关键词范围。".to_string())?
            .map_err(|e| format!("查询历史会话失败：{e}"))?;

            Ok(json!({ "query": query, "matches": matches }).to_string())
        }
        "read_session" => {
            let session_id = args["session_id"].as_str().unwrap_or("").trim().to_string();
            let (meta_json, cli_thread, native_items) = {
                let store = state.store.lock().unwrap();
                let meta = store
                    .get_metadata(&session_id)
                    .filter(|t| ordinary_session(t))
                    .ok_or_else(|| "找不到该普通会话，或无权限读取。".to_string())?;
                let running = crate::is_running(&state, meta);
                let info = json!({
                    "id": meta.id,
                    "title": sanitize_public_excerpt(&meta.title, 100),
                    "cwd": meta.cwd,
                    "running": running,
                    "updatedAt": meta.updated_at,
                });
                if crate::workspace_terminal::is_cli_terminal_thread(meta) {
                    (info, Some(meta.clone()), Vec::new())
                } else {
                    let mut msgs: Vec<(String, String)> = Vec::new();
                    if let Some(full) = store.get(&session_id) {
                        for item in &full.items {
                            match item {
                                Item::User { text, .. } if !text.trim().is_empty() => {
                                    msgs.push(("user".into(), sanitize_public_excerpt(text, 500)));
                                }
                                Item::Assistant { text, .. } if !text.trim().is_empty() => {
                                    msgs.push(("assistant".into(), sanitize_public_excerpt(text, 600)));
                                }
                                _ => {}
                            }
                        }
                    } else if let Ok(Some(page)) = store.history_page(&session_id, None) {
                        for val in page.items {
                            let kind = val["type"].as_str().unwrap_or("");
                            let text = val["text"].as_str().unwrap_or("");
                            if matches!(kind, "user" | "assistant") && !text.trim().is_empty() {
                                msgs.push((kind.into(), sanitize_public_excerpt(text, 550)));
                            }
                        }
                    }
                    (info, None, msgs)
                }
            };

            let messages = if let Some(thread) = cli_thread {
                tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::task::spawn_blocking(move || {
                        let mut cache = crate::workspace_terminal::CliTurnsSearchCache::default();
                        let turns = cache.turns_for_thread(&config_dir, &thread);
                        let mut msgs: Vec<(String, String)> = Vec::new();
                        for turn in turns.iter().rev().take(6).rev() {
                            if !turn.prompt.trim().is_empty() {
                                msgs.push(("user".into(), sanitize_public_excerpt(&turn.prompt, 500)));
                            }
                            let resp = turn
                                .responses
                                .last()
                                .map(|r| r.text.as_str())
                                .or(turn.response.as_deref())
                                .unwrap_or("");
                            if !resp.trim().is_empty() {
                                msgs.push(("assistant".into(), sanitize_public_excerpt(resp, 600)));
                            }
                        }
                        msgs
                    }),
                )
                .await
                .map_err(|_| "读取终端会话记录超时。".to_string())?
                .map_err(|e| format!("读取终端会话记录失败：{e}"))?
            } else {
                native_items
            };

            // Keep the last 12 messages and cap total output around 5000 chars.
            let mut selected = Vec::new();
            let mut budget = 4800usize;
            for (role, text) in messages.into_iter().rev().take(12) {
                let len = text.chars().count();
                if len + 20 > budget && !selected.is_empty() {
                    break;
                }
                budget = budget.saturating_sub(len + 20);
                selected.push(json!({ "role": role, "text": text }));
            }
            selected.reverse();

            Ok(json!({ "session": meta_json, "messages": selected }).to_string())
        }
        _ => Err("不支持的查询工具。".into()),
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    owner: String,
    requests: Vec<String>,
    requested: ModelTarget,
    requested_effort: Option<String>,
    confirmed: Option<String>,
    #[serde(default)]
    adopted: bool,
    #[serde(default)]
    pub allow_subagents: bool,
}

fn reserve(
    thread: &mut Thread,
    bot_id: String,
    request_id: String,
    target: ModelTarget,
) -> Result<bool, String> {
    reserve_with_adopt(thread, bot_id, request_id, target, false)
}

fn reserve_with_adopt(
    thread: &mut Thread,
    bot_id: String,
    request_id: String,
    target: ModelTarget,
    adopt: bool,
) -> Result<bool, String> {
    let current = selection(thread);
    if let Some(binding) = &mut thread.bot_work {
        if binding.owner != bot_id
            || (!binding.adopted && binding.requests.first() != Some(&thread.id))
        {
            return Err("工作不属于此 Bot".into());
        }
        if binding.requests.contains(&request_id) {
            return Ok(false);
        }
        if current != target {
            return Err("工作模型已变化，请确认工作会话后再补充".into());
        }
        binding.requests.push(request_id);
        binding.requested = target;
        binding.requested_effort = thread.reasoning_effort.clone();
        binding.confirmed = None;
    } else {
        if !adopt && thread.id != request_id {
            return Err("工作会话不可用".into());
        }
        thread.bot_work = Some(Binding {
            owner: bot_id,
            requests: vec![request_id],
            requested: target,
            requested_effort: thread.reasoning_effort.clone(),
            confirmed: None,
            adopted: adopt,
            allow_subagents: false,
        });
    }
    Ok(true)
}

/// Keep the user's selection and the executor's acknowledgement separate.
/// A local system item makes each actual change visible in the work thread.
pub(crate) fn confirm(state: &AppState, id: &str, model: &str) -> Option<Item> {
    let mut store = state.store.lock().unwrap();
    let thread = store.get_mut(id)?;
    let binding = thread.bot_work.as_mut()?;
    if model.is_empty() || binding.confirmed.as_deref() == Some(model) {
        return None;
    }
    binding.confirmed = Some(model.into());
    let requested = &binding.requested.model;
    let effort = binding.requested_effort.as_deref().unwrap_or("");
    let text = format!("Bot 请求 · {requested} {effort}　执行器确认 · {model}");
    let item = thread.push_system(text, "info");
    store.save_thread(id);
    Some(item)
}

/// Attached to an ordinary create request. No commands, model selection or
/// credentials are accepted through this relationship.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLink {
    bot_id: String,
    request_id: String,
    #[serde(default)]
    allow_subagents: bool,
    // Host-derived public metadata, never raw prompt text. Older clients omit it.
    #[serde(default)]
    safe_title: Option<String>,
}

pub(crate) const BOT_WORK_FALLBACK_TITLE: &str = "Bot · 工作任务";

fn native_bot_title(label: Option<&str>) -> String {
    let label = label.unwrap_or("").trim();
    if label.is_empty() || label.chars().count() > 40 || label.chars().any(char::is_control) {
        return BOT_WORK_FALLBACK_TITLE.into();
    }
    format!("Bot · {label}")
}

impl SessionLink {
    pub fn identify(&self, thread: &mut Thread) -> Result<(), String> {
        for id in [&self.bot_id, &self.request_id] {
            if uuid::Uuid::parse_str(id)
                .map_err(|_| "工作 ID 无效")?
                .to_string()
                != *id
            {
                return Err("工作 ID 无效".into());
            }
        }
        thread.id = self.request_id.clone();
        Ok(())
    }
}

pub fn validate_chat(state: &AppState, thread: &Thread) -> Result<(), String> {
    if !state.agent_enabled(&thread.agent_kind) {
        return Err("所选后端未启用".into());
    }
    if thread.agent_kind == AgentKind::Lyra {
        resolve(state, thread.model.as_deref().unwrap_or_default())?;
    }
    Ok(())
}

fn safe_cli_model_override(model: &str) -> bool {
    let trimmed = model.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 120
        && trimmed.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':' | ' ' | '(' | ')')
        })
}

// The home composer constructs the ordinary preset. Reject stale client state,
// including an account, command or permission change, before starting a PTY.
// For flexible Antigravity presets whose account or model is left blank ("当前账号"/"默认模型"),
// allow Bot habit/user-selected account & model overrides (account existence is verified by caller).
pub fn validate_preset(
    settings: &crate::settings::Settings,
    cfg: Option<&crate::threads::TerminalSessionConfig>,
) -> Result<(), String> {
    let cfg = cfg.ok_or("请先选择新建会话中的终端菜单")?;
    let preset = settings
        .terminal_menu_items
        .iter()
        .find(|m| Some(m.id.as_str()) == cfg.menu_item_id.as_deref() && !m.name.trim().is_empty())
        .ok_or("所选终端菜单已移除")?;
    let is_agy = cfg.mode == crate::settings::TerminalMenuMode::Antigravity;
    let model_ok = if is_agy && preset.model.trim().is_empty() {
        cfg.model.trim().is_empty() || safe_cli_model_override(&cfg.model)
    } else {
        cfg.model.trim() == preset.model.trim()
    };
    let preset_agy = preset
        .agy_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cfg_agy = cfg
        .agy_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let agy_account_ok = !is_agy
        || preset_agy == cfg_agy
        || (preset_agy.is_none() && cfg_agy.is_some_and(|id| id.len() <= 128));
    let preset_codex = preset
        .codex_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cfg_codex = cfg
        .codex_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if settings.simple_mode
        || cfg.mode != preset.mode
        || if cfg.mode.is_command() {
            cfg.init_command != preset.command
                || cfg.shell != preset.shell.trim()
                || cfg.args != preset.args
                || cfg.unlock_region != preset.unlock_region
        } else {
            cfg.bypass_permissions != preset.bypass_permissions
                || !model_ok
                || (is_agy && (!agy_account_ok || cfg.unlock_region != preset.unlock_region))
                || (cfg.mode == crate::settings::TerminalMenuMode::Codex
                    && cfg_codex != preset_codex)
        }
    {
        return Err("终端设置已变化，请重新选择".into());
    }
    Ok(())
}

fn selection(thread: &Thread) -> ModelTarget {
    ModelTarget {
        agent_kind: thread.agent_kind.as_str().to_string(),
        model: thread
            .terminal_config
            .as_ref()
            .map(|c| c.model.clone())
            .or_else(|| thread.model.clone())
            .unwrap_or_default(),
    }
}

pub fn insert_session(
    store: &mut crate::ThreadStore,
    thread: &mut Thread,
    link: Option<&SessionLink>,
) -> Result<(), String> {
    let Some(link) = link else {
        store.threads.push(thread.clone());
        store.save();
        return Ok(());
    };
    if store.get(&thread.id).is_some() {
        return Err("该请求已经创建会话，未重复启动".into());
    }
    // Initialize only a newly claimed ordinary Lyra Bot's own default title.
    // No title provider or raw prompt-derived fallback is needed. Existing
    // names, terminal presets, roaming labels and Bot brain titles are intact.
    if thread.agent_kind == AgentKind::Lyra && !thread.terminal_thread
        && thread.terminal_config.is_none() && !thread.bot_brain && thread.title == "新会话"
    {
        thread.title = native_bot_title(link.safe_title.as_deref());
    }
    claim(
        store,
        &thread.id,
        link.bot_id.clone(),
        link.request_id.clone(),
        selection(thread),
        thread.reasoning_effort.as_deref(),
        || thread.clone(),
    )?;
    if link.allow_subagents {
        if let Some(saved) = store.get_mut(&thread.id) {
            if let Some(binding) = saved.bot_work.as_mut() {
                binding.allow_subagents = true;
            }
        }
        store.save_thread(&thread.id);
    }
    thread.bot_work = store.get(&thread.id).and_then(|t| t.bot_work.clone());
    Ok(())
}

/// Atomically claim a follow-up before using the ordinary composer/queue. Never
/// create, spawn or replay a session here. When `adopt` is true, allows a Bot
/// to command an existing non-subagent manual Nova session.
#[tauri::command]
pub fn claim_bot_input(
    state: State<'_, AppState>,
    bot_id: String,
    thread_id: String,
    request_id: String,
    adopt: Option<bool>,
) -> Result<bool, String> {
    if thread_id == request_id || uuid::Uuid::parse_str(&request_id).is_err() {
        return Err("补充请求无效".into());
    }
    let mut store = state.store.lock().unwrap();
    let thread = store.get(&thread_id).ok_or("找不到原工作会话")?;
    let target = selection(thread);
    let effort = thread.reasoning_effort.clone();
    claim_with_adopt(
        &mut store,
        &thread_id,
        bot_id,
        request_id,
        target,
        effort.as_deref(),
        adopt.unwrap_or(false),
        || unreachable!(),
    )
}

// The same critical section handles a first delivery, reconnect and follow-up.
// The caller enters dispatch_prompt only after the receipt has reached disk.
fn claim(
    store: &mut crate::ThreadStore,
    thread_id: &str,
    bot_id: String,
    request_id: String,
    target: ModelTarget,
    effort: Option<&str>,
    create: impl FnOnce() -> Thread,
) -> Result<bool, String> {
    claim_with_adopt(store, thread_id, bot_id, request_id, target, effort, false, create)
}

fn claim_with_adopt(
    store: &mut crate::ThreadStore,
    thread_id: &str,
    bot_id: String,
    request_id: String,
    target: ModelTarget,
    effort: Option<&str>,
    adopt: bool,
    create: impl FnOnce() -> Thread,
) -> Result<bool, String> {
    // A continuation ID must not become a new session on a stale replay.
    if store.threads.iter().any(|t| {
        t.id != thread_id
            && t.bot_work
                .as_ref()
                .is_some_and(|b| b.requests.contains(&request_id))
    }) {
        return Err("此请求已登记到另一工作会话，未重复派发".into());
    }
    let first = thread_id == request_id;
    if let Some(thread) = store.get_mut(thread_id) {
        if !ordinary_session(thread) || (!adopt && thread.bot_work.is_none()) {
            return Err("此会话不是本机 Bot 工作".into());
        }
        if !first && effort != thread.reasoning_effort.as_deref() {
            return Err("工作会话的推理档已变化，请确认后再补充".into());
        }
        if !reserve_with_adopt(thread, bot_id, request_id, target, adopt)? {
            return Ok(false);
        }
    } else {
        if !first {
            return Err("找不到原工作会话，未重建".into());
        }
        let mut thread = create();
        thread.id = thread_id.to_string();
        reserve(&mut thread, bot_id, request_id, target)?;
        store.threads.push(thread);
    }
    store.save_thread(thread_id);
    if let Some(mut snapshot) = store.take_persist_snapshot() {
        if let Err(error) = crate::ThreadStore::write_persist_snapshot(&mut snapshot) {
            store.retry_persist_snapshot(&snapshot);
            return Err(format!("工作登记未能落盘，未派发：{error}"));
        }
    }

    Ok(true)
}

// The conclusion for a query comes first, but workers put delivery and
// verification at the end. Keep both within the old IPC budget. Never splice
// across markup that could contain a private block or a tool invocation.
fn report_excerpt(answer: &str) -> String {
    if answer.contains('<') || answer.chars().nth(4400).is_none() {
        return answer.chars().take(4400).collect();
    }
    let start = answer.chars().take(3200).collect::<String>();
    let end = answer.char_indices().rev().nth(1196).unwrap().0;
    format!("{start}\n…\n{}", &answer[end..])
}

// Some compatible providers print a tool protocol record in ordinary text
// rather than emitting an actual structured tool call. The native loop must
// not interpret it as executable. A *delegated* worker's delivery contract
// requires a real answer, not a bare unexecuted tool record or a plan to read.
// Restrict this diagnostic to the observed complete, unquoted protocol shape.
fn printed_tool_record(line: &str) -> bool {
    let Some(payload) = line.trim_end().strip_prefix("[Called tool ")
        .and_then(|s| s.strip_suffix(']')) else { return false };
    let Some((name, args)) = payload.split_once(' ') else { return false };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        return false;
    }
    let args = args.trim_start();
    let args = args.strip_prefix("with ").unwrap_or(args);
    // Parse only to recognize the protocol envelope. Never dispatch or retain
    // the JSON arguments in the Bot receipt, and never parse a Markdown quote.
    serde_json::from_str::<Value>(args).is_ok_and(|value| value.is_object())
}

fn incomplete_printed_tool_delivery(answer: &str) -> bool {
    let mut lines = answer.lines().filter(|line| !line.trim().is_empty());
    let Some(first) = lines.next() else { return false };
    if printed_tool_record(first) {
        return lines.all(printed_tool_record);
    }
    // A short, explicitly prospective lead is common immediately before the
    // provider's malformed protocol record. Do NOT classify general prose,
    // progress, completed findings, quotations or reports with embedded
    // examples as missing delivery. Keep this bounded and deliberately narrow.
    let lead = first.trim();
    if lead.chars().take(241).count() > 240 ||
        !["再补查", "先补查", "我先补查", "接下来补查"].iter().any(|p| lead.starts_with(*p)) ||
        ["结论", "结果", "已完成", "已确认", "已核实", "已查明", "已查到", "已经", "发现", "证明"].iter().any(|p| lead.contains(*p))
    {
        return false;
    }
    let Some(next) = lines.next() else { return false };
    printed_tool_record(next) && lines.all(printed_tool_record)
}

// A receipt is not evidence of a delegated input by itself. The saved
// cursor and exact dispatched text must identify one user item. Native Bot
// bindings currently have request IDs, not the resulting user item IDs;
// identical post-cursor user inputs therefore leave the receipt unconfirmed.
fn select_report(items: &[Item], after: u64, expected: Option<&str>, native_delivery: bool, unique: bool)
    -> (Option<Value>, Option<&'static str>)
{
    let mut seen = false;
    let mut matched = !unique && expected.is_none();
    let mut answer = "";
    let mut error = "";
    let mut receipt = None;
    for item in items.iter().filter(|i| i.id() > after) {
        match item {
            Item::User { text, .. } => {
                let same = expected.is_none_or(|input| text.trim() == input.trim());
                if same && seen && unique {
                    return (None, Some("ambiguous"));
                }
                seen |= same;
                matched = same;
                answer = "";
                error = "";
            }
            Item::Assistant { text, .. } if matched && receipt.is_none() && !text.trim().is_empty() => answer = text,
            Item::System { text, level, .. } if matched && receipt.is_none() && level == "error" && !text.trim().is_empty() => {
                error = text
            }
            Item::Turn { id, stop_reason, .. } if matched && receipt.is_none() => {
                // A native turn marker means transport/loop termination, not
                // that the explicitly delegated work was actually delivered.
                let payload = if native_delivery && stop_reason == "end_turn" &&
                    incomplete_printed_tool_delivery(answer)
                {
                    json!({
                        "id": id, "reason": "incomplete_delivery", "answer": "",
                        "error": "末段只有待执行的工具调用文字，并非真实工具回执或最终报告；未确认交付，未自动重试。"
                    })
                } else {
                    let mut payload = json!({
                        "id": id, "reason": stop_reason, "answer": report_excerpt(answer),
                    });
                    if !error.is_empty() {
                        payload["error"] = json!(error.chars().take(400).collect::<String>());
                    }
                    payload
                };
                if !unique { return (Some(payload), None); }
                // Keep looking only for duplicate matching user items. Later
                // unrelated turns must not replace the first exact receipt.
                receipt = Some(payload);
            }
            _ => {}
        }
    }
    (receipt, None)
}

fn strict_delegated_receipt(thread: &Thread) -> bool {
    thread.agent_kind == AgentKind::Lyra && thread.terminal_config.is_none()
}

fn work_receipt(thread: &Thread, binding: &Binding, after: u64, expected: Option<&str>, request: Option<&str>)
    -> (Option<Value>, Option<&'static str>)
{
    // The independent CLI/ACP transcript and legacy executor have their own
    // positional settlement rules. Do not impose Lyra's input contract on them.
    if !strict_delegated_receipt(thread) {
        if expected.is_none() && request.is_none() { return (None, None); }
        return select_report(&thread.items, after, expected, false, false);
    }
    let Some(expected) = expected.filter(|x| !x.trim().is_empty()) else {
        return (None, Some("missing"));
    };
    let Some(request) = request.filter(|r| !r.is_empty()) else {
        return (None, Some("request"));
    };
    if binding.requests.last().map(String::as_str) != Some(request) ||
        binding.requests.iter().filter(|r| r.as_str() == request).count() != 1
    {
        return (None, Some("request"));
    }
    select_report(&thread.items, after, Some(expected), true, true)
}

#[cfg(test)]
fn report(items: &[Item], after: u64, expected: Option<&str>, native_delivery: bool) -> Option<Value> {
    let expected = expected.filter(|x| !x.trim().is_empty())?;
    select_report(items, after, Some(expected), native_delivery, true).0
}

#[cfg(test)]
pub(crate) fn fixture_native_delivery_report(items: &[Item], expected: &str, native_delivery: bool) -> Value {
    report(items, 0, Some(expected), native_delivery).expect("exact persisted delivery turn")
}

// Review only the first few human follow-ups to the latest dispatch. A later
// unrelated conversation, worker output or pasted report is not a correction.
fn project_followups(store: &crate::threads::ThreadStore, id: &str, expected: &str) -> Vec<Value> {
    store
        .user_followups(id, expected, 4)
        .unwrap_or_default()
        .into_iter()
        .filter(|(text, _)| text.len() <= 960 && !text.contains(['\n', '\r']))
        .map(|(text, ts)| json!({"text": text.trim(), "at": ts}))
        .collect()
}

#[tauri::command]
pub fn bot_work_status(
    state: State<'_, AppState>,
    bot_id: String,
    thread_id: String,
    after: u64,
    expected: Option<String>,
    review_request: Option<String>,
    request_id: Option<String>,
    exact_expected: Option<String>,
) -> Value {
    let store = state.store.lock().unwrap();
    let row = if review_request.is_some() {
        store.get_metadata(&thread_id)
    } else {
        store.get(&thread_id)
    };
    let Some(thread) = row else {
        return Value::Null;
    };
    let Some(binding) = thread
        .bot_work
        .as_ref()
        .filter(|w| w.owner == bot_id && (w.adopted || w.requests.first() == Some(&thread_id)))
    else {
        return Value::Null;
    };
    if let Some(request) = review_request {
        if binding.adopted
            || binding.requests.last() != Some(&request)
            || thread.is_roaming_guest()
            || thread.worktree.is_some()
            || crate::is_running(&state, thread)
        {
            return Value::Null;
        }
        let prompts = if thread.terminal_config.is_none() {
            project_followups(&store, &thread_id, expected.as_deref().unwrap_or_default())
        } else {
            vec![]
        };
        return json!({"cwd": thread.cwd, "prompts": prompts, "terminal": thread.terminal_config.is_some()});
    }
    // Only this explicitly supplied durable dispatch text may authenticate a
    // Lyra receipt. The older optional prompt is still used by other executors.
    // Metadata-only existence lookup is not a settlement request.
    let (receipt, input_binding) = if request_id.is_none() && expected.is_none() && exact_expected.is_none() {
        (None, None)
    } else {
        let input = if strict_delegated_receipt(thread) { exact_expected.as_deref() } else { expected.as_deref() };
        work_receipt(thread, binding, after, input, request_id.as_deref())
    };
    json!({
        "confirmed":binding.confirmed,
        "cwd": thread.cwd,
        "reasoningEffort":thread.reasoning_effort,
        "running": crate::is_running(&state, thread),
        "cursor": thread.items.last().map(Item::id).unwrap_or_default(),
        "report": receipt,
        "inputBinding": input_binding,
        "target": selection(thread),
        "terminal": thread.terminal_config.as_ref().map(|c| &c.mode),
        "roaming": thread.is_roaming_guest(),
        "worktree": thread.worktree.is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn correction_evidence_is_bounded_and_excludes_worker_output() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.push_user("wrong project".into(), vec![]);
        thread.push_user("request".into(), vec![]);
        thread.items.push(Item::Thought { id: 3, text: "private".into(), ts: 0 });
        thread.push_user("project B".into(), vec![]);
        thread.push_user("multi\nline".into(), vec![]);
        thread.push_user("x".repeat(1024), vec![]);
        thread.push_user("continue".into(), vec![]);
        thread.push_user("unrelated later request".into(), vec![]);
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::threads::ThreadStore::load(dir.path().to_path_buf());
        let id = thread.id.clone();
        store.threads.push(thread);
        assert!(project_followups(&store, &id, "other").is_empty());
        let prompts = project_followups(&store, &id, "request");
        assert_eq!(prompts.len(), 2);
        assert_eq!(prompts[0]["text"], "project B");
        assert_eq!(prompts[1]["text"], "continue");
    }

    #[test]
    fn brain_receipts_are_bound_to_the_user_after_the_saved_cursor() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.push_user("【用户消息】\n重复".into(), vec![]);
        let after = thread.push_turn(1, None, "bot_handoff", false).id();
        let waiting = brain_turn(&thread.items, after, "重复", true);
        assert_eq!(waiting["running"], true);
        assert_eq!(waiting["items"], json!([]));
        thread.push_user("context\n\n【用户消息】\n重复".into(), vec![]);
        thread.items.push(Item::Thought { id: after + 2, text: "private".into(), ts: 0 });
        thread.push_turn(1, None, "end_turn", false);
        thread.push_user("【用户消息】\n另一轮".into(), vec![]);
        thread.push_turn(1, None, "bot_handoff", false);
        let receipt = brain_turn(&thread.items, after, "重复", false);
        assert_eq!(receipt["items"].as_array().unwrap().len(), 1);
        assert_eq!(receipt["items"][0]["stopReason"], "end_turn");
        assert!(brain_turn(&thread.items, after, "另一轮", false).is_null());
        assert!(brain_turn(&thread.items, after + 1, "重复", false).is_null());
    }

    #[test]
    fn linked_terminal_uses_only_the_current_preset_and_cannot_be_created_twice() {
        use crate::{
            settings::{Settings, TerminalMenuItem, TerminalMenuMode},
            threads::TerminalSessionConfig,
        };
        let mut settings = Settings::default();
        settings.simple_mode = false;
        let mut cfg = TerminalSessionConfig {
            menu_item_id: Some("fixture".into()),
            mode: TerminalMenuMode::Codex,
            bypass_permissions: false,
            model: "fixture-model".into(),
            ..Default::default()
        };
        settings.terminal_menu_items = vec![TerminalMenuItem {
            id: "fixture".into(),
            name: "fixture".into(),
            mode: TerminalMenuMode::Codex,
            bypass_permissions: false,
            model: "fixture-model".into(),
            ..Default::default()
        }];
        validate_preset(&settings, Some(&cfg)).unwrap();
        cfg.bypass_permissions = true;
        assert!(validate_preset(&settings, Some(&cfg)).is_err());
        cfg.bypass_permissions = false;
        cfg.codex_account_id = Some("unexpected".into());
        assert!(validate_preset(&settings, Some(&cfg)).is_err());
        cfg.codex_account_id = None;
        settings.terminal_menu_items.clear();
        assert!(validate_preset(&settings, Some(&cfg)).is_err());
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::ThreadStore::load(dir.path().into());
        let link = SessionLink {
            bot_id: uuid::Uuid::new_v4().to_string(),
            request_id: uuid::Uuid::new_v4().to_string(),
            allow_subagents: false,
            safe_title: None,
        };
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.terminal_config = Some(cfg);
        link.identify(&mut thread).unwrap();
        insert_session(&mut store, &mut thread, Some(&link)).unwrap();
        let mut restored = crate::ThreadStore::load(dir.path().into());
        assert!(insert_session(&mut restored, &mut thread, Some(&link)).is_err());
        assert_eq!(restored.threads.len(), 1);
        assert_eq!(
            restored
                .get(&link.request_id)
                .unwrap()
                .bot_work
                .as_ref()
                .unwrap()
                .requested
                .model,
            "fixture-model"
        );
    }

    #[test]
    fn reserve_once_across_reload_and_reject_cross_bot_delivery() {
        let mut thread = Thread::new(
            ".".into(),
            AgentKind::Lyra,
            Some("local/work/variant/high".into()),
            None,
            None,
            false,
        );
        let id = thread.id.clone();
        let target = ModelTarget {
            agent_kind: "lyra".into(),
            model: thread.model.clone().unwrap(),
        };
        assert!(reserve(&mut thread, "A".into(), id.clone(), target.clone()).unwrap());
        let mut restored: Thread =
            serde_json::from_value(serde_json::to_value(thread).unwrap()).unwrap();
        assert!(!reserve(&mut restored, "A".into(), id, target.clone()).unwrap());
        assert!(reserve(&mut restored, "B".into(), "more".into(), target.clone()).is_err());
        assert!(reserve(&mut restored, "A".into(), "more".into(), target.clone()).unwrap());
        assert!(!reserve(&mut restored, "A".into(), "more".into(), target.clone()).unwrap());
        let receipt = restored.bot_work.unwrap();
        assert_eq!(receipt.requests.len(), 2);
        assert_eq!(receipt.requested, target);
        assert_eq!(receipt.confirmed, None);
    }

    #[test]
    fn bot_can_adopt_existing_manual_session_and_reject_other_bot() {
        let mut thread = Thread::new(
            ".".into(),
            AgentKind::Lyra,
            Some("local/work".into()),
            None,
            None,
            false,
        );
        let target = ModelTarget {
            agent_kind: "lyra".into(),
            model: "local/work".into(),
        };
        assert!(reserve_with_adopt(&mut thread, "A".into(), "req-1".into(), target.clone(), true).unwrap());
        assert!(thread.bot_work.as_ref().unwrap().adopted);
        assert!(reserve_with_adopt(&mut thread, "B".into(), "req-2".into(), target.clone(), true).is_err());
        assert!(reserve_with_adopt(&mut thread, "A".into(), "req-2".into(), target, true).unwrap());
    }

    #[test]
    fn concurrent_replays_claim_one_durable_work_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(std::sync::Mutex::new(crate::ThreadStore::load(
            dir.path().into(),
        )));
        let id = uuid::Uuid::new_v4().to_string();
        let target = ModelTarget {
            agent_kind: "lyra".into(),
            model: "local/worker".into(),
        };
        let claims = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let mut store = store.lock().unwrap();
                    if claim(
                        &mut store,
                        &id,
                        "a".into(),
                        id.clone(),
                        target.clone(),
                        None,
                        || {
                            Thread::new(
                                ".".into(),
                                AgentKind::Lyra,
                                Some(target.model.clone()),
                                None,
                                None,
                                false,
                            )
                        },
                    )
                    .unwrap()
                    {
                        claims.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(claims.load(std::sync::atomic::Ordering::SeqCst), 1);
        let mut restored = crate::ThreadStore::load(dir.path().into());
        assert_eq!(restored.threads.len(), 1);
        let more = uuid::Uuid::new_v4().to_string();
        assert!(claim(
            &mut restored,
            &id,
            "a".into(),
            more.clone(),
            target.clone(),
            None,
            || unreachable!()
        )
        .unwrap());
        let mut restored = crate::ThreadStore::load(dir.path().into());
        assert!(claim(
            &mut restored,
            &more,
            "a".into(),
            more.clone(),
            target.clone(),
            None,
            || unreachable!()
        )
        .is_err());
        assert_eq!(restored.threads.len(), 1);
        assert!(!reserve(
            restored.get_mut(&id).unwrap(),
            "a".into(),
            id.clone(),
            target
        )
        .unwrap());
    }

    #[test]
    fn offered_bot_efforts_must_match_the_executor() {
        let cfg = json!({"provider":{"local":{"api":"openai-completions","options":{
        "baseURL":"http://127.0.0.1:1/v1","apiKey":"synthetic"},
        "models":{"work":{"name":"Work","variants":{
            "medium":{"reasoningEffort":"medium"},"high":{"reasoningEffort":"low"},"xhigh":{}
        }}}}}});
        let options = config::model_options(&cfg);
        assert_eq!(options.len(), 3);
        for choice in &options {
            let selection = choice["value"].as_str().unwrap();
            let target = config::resolve_model(&cfg, Some(selection), &Default::default()).unwrap();
            let supported = selection.ends_with("/medium");
            assert_eq!(choice["_meta"]["nova.ai/botUnavailable"] != true, supported);
            assert_eq!(verify_effort(selection, &target).is_ok(), supported);
        }
        assert!(!config::bot_effort_matches("high", Some("high"), false));
    }

    #[test]
    fn long_reports_keep_the_conclusion_and_verification_without_splitting_private_markup() {
        let answer = format!("结论：12 项\n{}\n结果：已完成\n验证：通过", "明细\n".repeat(2000));
        let excerpt = report_excerpt(&answer);
        assert!(excerpt.starts_with("结论：12 项"));
        assert!(excerpt.ends_with("结果：已完成\n验证：通过"));
        assert_eq!(excerpt.chars().count(), 4400);
        let private = format!("{}<think>private</think>", "长".repeat(5000));
        assert!(!report_excerpt(&private).contains("private"));
    }

    // Real native persistence, not a fabricated completion marker. A Bot's
    // request reservation survives SQLite reopen; the recorded user items
    // are immutable history, not proof of which missing input was delegated.
    fn reopen_delegated_receipts() -> (tempfile::TempDir, crate::ThreadStore, String, u64) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::ThreadStore::load_runtime(dir.path().to_path_buf()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let target = ModelTarget { agent_kind: "lyra".into(), model: "local/worker".into() };
        assert!(claim(&mut store, &id, "fixture-bot".into(), id.clone(), target.clone(), None,
            || Thread::new(".".into(), AgentKind::Lyra, Some(target.model.clone()), None, None, false)).unwrap());
        let after;
        {
            let t=store.get_mut(&id).unwrap();
            let add = |t: &mut Thread, prompt: &str, answer: &str| {
                let user=t.push_user(prompt.into(), vec![]);
                t.items.push(Item::Assistant { printed_tool: None, id:user.id()+1, ts:0, text:answer.into() });
                t.push_turn(1, None, "end_turn", false).id()
            };
            after=add(t,"unrelated manual input","unrelated manual answer");
            add(t,"modern exact input","correct delegated report");
            add(t,"same prompt","first identical answer");
            add(t,"same prompt","another identical answer");
        }
        store.save_thread(&id);
        crate::ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();
        drop(store);
        let db = nova_history_store::open(dir.path()).unwrap();
        assert!(nova_history_store::has_record(&db, &id).unwrap());
        drop(db);
        let restored=crate::ThreadStore::load_runtime(dir.path().to_path_buf()).unwrap();
        (dir, restored, id, after)
    }

    #[test]
    fn delegated_receipt_safe_title_survives_reopen_without_rewriting_user_input() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::ThreadStore::load_runtime(dir.path().to_path_buf()).unwrap();
        let raw = "技术文档 token=synthetic-native-title-fixture <think>literal example</think>";
        let long = "x".repeat(41);
        let mut expected_rows = Vec::new();
        for (label, expected) in [
            (Some("工作任务"), "Bot · 工作任务"),
            (Some("正常索引核查"), "Bot · 正常索引核查"),
            (None, BOT_WORK_FALLBACK_TITLE),
            (Some("bad\nlabel"), BOT_WORK_FALLBACK_TITLE),
            (Some(long.as_str()), BOT_WORK_FALLBACK_TITLE),
        ] {
            // Exercise optional-field decoding, including an older client.
            let mut wire = json!({
                "botId": uuid::Uuid::new_v4().to_string(),
                "requestId": uuid::Uuid::new_v4().to_string(),
            });
            if let Some(label) = label { wire["safeTitle"] = json!(label); }
            let mut link: SessionLink = serde_json::from_value(wire).unwrap();
            let mut thread = Thread::new(
                ".".into(), AgentKind::Lyra, Some("local/worker".into()), None, None, false,
            );
            link.identify(&mut thread).unwrap();
            insert_session(&mut store, &mut thread, Some(&link)).unwrap();
            assert_eq!(thread.title, expected);
            let t = store.get_mut(&link.request_id).unwrap();
            assert_eq!(t.title, expected);
            t.push_user(raw.into(), vec![]);
            store.save_thread(&link.request_id);
            link.safe_title = Some("重命名尝试".into());
            assert!(insert_session(&mut store, &mut thread, Some(&link)).is_err(),
                "a repeated request cannot rename an existing session");
            expected_rows.push((link.request_id, expected));
        }
        crate::ThreadStore::write_persist_snapshot(&mut store.take_persist_snapshot().unwrap()).unwrap();
        drop(store);
        let restored = crate::ThreadStore::load_runtime(dir.path().to_path_buf()).unwrap();
        for (id, expected) in expected_rows {
            let item = restored.get(&id).unwrap();
            assert_eq!(item.title, expected);
            assert!(!item.title.contains("synthetic-native-title-fixture"));
            assert!(matches!(item.items.last(), Some(Item::User { text, .. }) if text == raw));
        }
    }

    #[test]
    fn delegated_receipt_missing_exact_input_cannot_complete_after_reopen() {
        let (_dir, mut restored, id, after)=reopen_delegated_receipts();
        let t=restored.get(&id).unwrap();
        assert!(t.bot_work.is_some());
        assert!(report(&t.items, 0, None, true).is_none(), "missing dispatch input cannot bind unrelated receipt");
        assert!(report(&t.items, 0, Some("  "), true).is_none());
        assert_eq!(report(&t.items,after,Some("modern exact input"),true).unwrap()["answer"],"correct delegated report");
        assert!(report(&t.items,after,Some("never sent"),true).is_none());
    }

    #[test]
    fn delegated_receipt_duplicate_exact_text_is_unconfirmed_after_reopen() {
        let (_dir, mut restored, id, after)=reopen_delegated_receipts();
        let t=restored.get(&id).unwrap();
        assert!(report(&t.items,after,Some("same prompt"),true).is_none(),"two identical prompts cannot uniquely bind a delivery");
        assert_eq!(report(&t.items,after,Some("modern exact input"),true).unwrap()["answer"],"correct delegated report");
    }

    #[test]
    fn delegated_receipt_modern_exact_registration_succeeds_after_reopen() {
        let (_dir, restored, id, after) = reopen_delegated_receipts();
        let t = restored.get(&id).unwrap();
        let (receipt, diagnostic) = work_receipt(t, t.bot_work.as_ref().unwrap(), after, Some("modern exact input"), Some(&id));
        assert_eq!(diagnostic, None);
        assert_eq!(receipt.unwrap()["answer"], "correct delegated report");
        // Same text is not ambiguous when the actual persisted cursor fences
        // off the earlier identical turn.
        let fence = t.items.iter().filter(|i| matches!(i, Item::Turn { .. })).nth(2).unwrap().id();
        let (second, diagnostic) = work_receipt(t, t.bot_work.as_ref().unwrap(), fence, Some("same prompt"), Some(&id));
        assert_eq!(diagnostic, None);
        assert_eq!(second.unwrap()["answer"], "another identical answer");
    }

    #[test]
    fn delegated_receipt_keeps_legacy_cli_and_non_lyra_position_semantics() {
        use crate::{settings::TerminalMenuMode, threads::TerminalSessionConfig};
        let (_dir, restored, id, after) = reopen_delegated_receipts();
        let source = restored.get(&id).unwrap();
        let mut cli = source.clone();
        cli.terminal_config = Some(TerminalSessionConfig { mode: TerminalMenuMode::Antigravity, ..Default::default() });
        let mut legacy = source.clone();
        legacy.agent_kind = AgentKind::Antigravity;
        for thread in [&cli, &legacy] {
            let binding = thread.bot_work.as_ref().unwrap();
            assert!(!strict_delegated_receipt(thread));
            assert_eq!(work_receipt(thread, binding, 0, None, None), (None, None));
            let (first, diagnostic) = work_receipt(thread, binding, after, Some("same prompt"), Some("old-request"));
            assert_eq!(diagnostic, None);
            assert_eq!(first.unwrap()["answer"], "first identical answer");
            let (fallback, diagnostic) = work_receipt(thread, binding, after, None, Some(&id));
            assert_eq!(diagnostic, None);
            assert_eq!(fallback.unwrap()["answer"], "correct delegated report");
        }
    }

    #[test]
    fn delegated_receipt_requires_current_unique_request_registration_after_reopen() {
        let (_dir, restored, id, after) = reopen_delegated_receipts();
        let t = restored.get(&id).unwrap();
        let binding = t.bot_work.as_ref().unwrap();
        assert_eq!(work_receipt(t, binding, 0, None, Some(&id)), (None, Some("missing")));
        assert_eq!(work_receipt(t, binding, after, Some("modern exact input"), None), (None, Some("request")));
        assert_eq!(work_receipt(t, binding, after, Some("modern exact input"), Some("stale")), (None, Some("request")));
        assert_eq!(work_receipt(t, binding, after, Some("same prompt"), Some(&id)), (None, Some("ambiguous")));
        let (receipt, diagnostic) = work_receipt(t, binding, after, Some("modern exact input"), Some(&id));
        assert_eq!(diagnostic, None);
        assert_eq!(receipt.unwrap()["answer"], "correct delegated report");
        let mut corrupted = binding.clone();
        corrupted.requests.push(id.clone());
        assert_eq!(work_receipt(t, &corrupted, after, Some("modern exact input"), Some(&id)), (None, Some("request")));
        let mut moved = binding.clone();
        moved.requests.push("new-request".into());
        assert_eq!(work_receipt(t, &moved, after, Some("modern exact input"), Some(&id)), (None, Some("request")));
    }

    #[test]
    fn report_uses_only_the_requested_turn_and_public_answer() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.push_user("private input".into(), vec![]);
        thread.items.push(Item::Thought {
            id: 2,
            ts: 0,
            text: "private reasoning".into(),
        });
        thread.items.push(Item::Assistant {
            printed_tool: None,
            id: 3,
            ts: 0,
            text: "result".into(),
        });
        thread.push_system("long log".into(), "info".into());
        let first = thread.push_turn(1, None, "end_turn", false).id();
        thread.push_user("new input".into(), vec![]);
        thread.push_turn(1, None, "cancelled", false);
        assert!(report(&thread.items, 0, Some("not sent"), false).is_none());
        assert_eq!(
            report(&thread.items, 0, Some("new input"), false).unwrap()["reason"],
            "cancelled"
        );
        assert_eq!(report(&thread.items, 0, Some("private input"), false).unwrap()["answer"], "result");
        assert!(report(&thread.items, 0, None, false).is_none());
        assert!(report(&thread.items, first, None, false).is_none());
        assert_eq!(report(&thread.items, first, Some("new input"), false).unwrap()["reason"], "cancelled");
    }

    #[test]
    fn bot_brain_threads_are_hidden_from_history_and_ordinary_sessions() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        assert!(thread.visible_in_history(false));
        assert!(ordinary_session(&thread));
        thread.bot_brain = true;
        assert!(!thread.visible_in_history(false));
        assert!(!thread.visible_in_history(true));
        assert!(!ordinary_session(&thread));
    }

    #[test]
    fn rollback_brain_turn_preserves_prior_turns_and_clears_aborted_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::ThreadStore::load(dir.path().into());
        let mut thread = Thread::new(
            ".".into(),
            AgentKind::Lyra,
            Some("local/brain".into()),
            None,
            None,
            false,
        );
        thread.bot_brain = true;
        thread.title = "Bot 大脑".into();
        thread.acp_session_id = Some("lyra-brain-1".into());
        // Prior completed turn (ids 1..=3)
        thread.push_user("你是助手...\n【用户消息】\n第一轮问好".into(), vec![]);
        thread.items.push(Item::Assistant {
            printed_tool: None,
            id: thread.next_item_id(),
            ts: 0,
            text: "你好！".into(),
        });
        let after_item_id = thread.push_turn(10, None, "end_turn", false).id();
        // Aborted over-budget read-only turn (ids 4..=6)
        thread.push_user("【用户消息】\n统计 D 盘各目录占用空间".into(), vec![]);
        thread.push_system("已停止当前任务。".into(), "warn");
        thread.push_turn(50, None, "cancelled", false);
        thread.handoff_from = Some(AgentKind::Lyra);
        thread.pending_stage_context = Some("stale".into());
        let thread_id = thread.id.clone();
        store.threads.push(thread);

        rollback_brain_turn_in_store(&mut store, &thread_id, after_item_id, false).unwrap();

        let brain = store.get(&thread_id).unwrap();
        assert!(brain.bot_brain);
        assert!(!brain.visible_in_history(false));
        assert_eq!(brain.acp_session_id.as_deref(), Some("lyra-brain-1"));
        assert_eq!(brain.items.len(), 3);
        assert_eq!(brain.items.last().unwrap().id(), after_item_id);
        assert!(brain.handoff_from.is_none());
        assert!(brain.pending_stage_context.is_none());

        // Rolling back Turn 1 clears acp_session_id and leaves zero items.
        rollback_brain_turn_in_store(&mut store, &thread_id, 0, true).unwrap();
        let empty = store.get(&thread_id).unwrap();
        assert!(empty.items.is_empty());
        assert!(empty.acp_session_id.is_none());

        // Non-brain threads cannot be rolled back by this command.
        let mut ordinary = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        ordinary.push_user("hi".into(), vec![]);
        let ordinary_id = ordinary.id.clone();
        store.threads.push(ordinary);
        assert!(rollback_brain_turn_in_store(&mut store, &ordinary_id, 0, true).is_err());
    }

    #[tokio::test]
    async fn independent_lyra_work_confirms_requested_model_and_effort() {
        use crate::lyra::turn::tests::{capturing_server, text_reply};
        let (url, bodies) = capturing_server(vec![text_reply("work result")]).await;
        let root = tempfile::tempdir().unwrap();
        let cfg = json!({
            "model":"local/light",
            "provider":{"local":{"name":"Local","api":"openai-completions",
                "options":{"baseURL":url,"apiKey":"synthetic"},
                "models":{"light":{"name":"Light"},"worker":{"name":"Worker","reasoning":true,"variants":{"high":{"reasoningEffort":"high"}}}}}}
        });
        std::fs::create_dir(root.path().join("alkaid")).unwrap();
        std::fs::write(root.path().join("alkaid/config.jsonc"), cfg.to_string()).unwrap();
        for unavailable in ["local/missing", "local/worker/variant/unsupported"] {
            assert!(config::resolve_model(&cfg, Some(unavailable), &Default::default()).is_err());
        }
        let request = json!({"action":"prompt","botWork":true,"cwd":root.path(),"mode":"build","model":"local/worker/variant/high",
            "parts":[{"type":"text","text":"export task"}]});
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut work = crate::lyra::bridge::spawn_prompt(
            Some(http),
            request,
            false,
            Some(root.path().to_owned()),
            None,
        );
        let mut answer = false;
        let mut executor = None;
        while let Some(line) = work.events.recv().await {
            let event: Value = serde_json::from_str(&line).unwrap();
            if event["type"] == "executor_model" {
                executor = event["model"].as_str().map(str::to_owned);
            }
            if event["item"]["text"] == "work result" {
                answer = true;
            }
        }
        assert!(answer);
        assert_eq!(executor.as_deref(), Some("local/worker/variant/high"));
        let requests = bodies.lock().unwrap();
        let work: Value = serde_json::from_str(&requests[0]).unwrap();
        assert_eq!(work["model"], "worker");
        assert_eq!(work["reasoning_effort"], "high");
        assert!(requests[0].contains("export task"));
    }

    #[test]
    fn flexible_antigravity_preset_allows_safe_account_and_model_but_pins_explicit_fields() {
        use crate::{
            settings::{Settings, TerminalMenuItem, TerminalMenuMode},
            threads::TerminalSessionConfig,
        };
        let mut settings = Settings::default();
        settings.simple_mode = false;
        settings.terminal_menu_items = vec![
            TerminalMenuItem {
                id: "agy-flex".into(),
                name: "反重力 CLI".into(),
                mode: TerminalMenuMode::Antigravity,
                bypass_permissions: true,
                model: "".into(),
                agy_account_id: None,
                ..Default::default()
            },
            TerminalMenuItem {
                id: "agy-pinned".into(),
                name: "反重力 固定".into(),
                mode: TerminalMenuMode::Antigravity,
                bypass_permissions: true,
                model: "gemini-3-pro".into(),
                agy_account_id: Some("acc-1".into()),
                ..Default::default()
            },
        ];
        // Flexible preset accepts habitual account & safe model override
        let flex_ok = TerminalSessionConfig {
            menu_item_id: Some("agy-flex".into()),
            mode: TerminalMenuMode::Antigravity,
            bypass_permissions: true,
            model: "gemini-3-pro".into(),
            agy_account_id: Some("acc-work".into()),
            ..Default::default()
        };
        validate_preset(&settings, Some(&flex_ok)).unwrap();

        // Blank string agy_account_id on flexible preset normalizes cleanly to None
        let flex_blank = TerminalSessionConfig {
            agy_account_id: Some("   ".into()),
            ..flex_ok.clone()
        };
        validate_preset(&settings, Some(&flex_blank)).unwrap();

        // Flexible preset rejects unsafe model override
        let flex_bad_model = TerminalSessionConfig {
            model: "gemini;rm -rf".into(),
            ..flex_ok.clone()
        };
        assert!(validate_preset(&settings, Some(&flex_bad_model)).is_err());

        // Pinned preset strictly rejects account or model drift
        let pinned_bad_acc = TerminalSessionConfig {
            menu_item_id: Some("agy-pinned".into()),
            mode: TerminalMenuMode::Antigravity,
            bypass_permissions: true,
            model: "gemini-3-pro".into(),
            agy_account_id: Some("acc-2".into()),
            ..Default::default()
        };
        assert!(validate_preset(&settings, Some(&pinned_bad_acc)).is_err());
        let pinned_bad_model = TerminalSessionConfig {
            agy_account_id: Some("acc-1".into()),
            model: "claude-opus-4-6".into(),
            ..pinned_bad_acc
        };
        assert!(validate_preset(&settings, Some(&pinned_bad_model)).is_err());
    }

    #[tokio::test]
    async fn bot_work_disables_subagents_by_default_even_on_legend_variant() {
        use crate::lyra::turn::tests::{capturing_server, text_reply};
        let (url, bodies) = capturing_server(vec![text_reply("done without subagents")]).await;
        let root = tempfile::tempdir().unwrap();
        let cfg = json!({
            "model":"local/deepseek-v4.1-flash",
            "provider":{"local":{"name":"Local","api":"openai-completions",
                "options":{"baseURL":url,"apiKey":"synthetic"},
                "models":{"deepseek-v4.1-flash":{"name":"Flash","reasoning":true,"variants":{"max":{"reasoningEffort":"max"}}}}}}
        });
        std::fs::create_dir(root.path().join("alkaid")).unwrap();
        std::fs::write(root.path().join("alkaid/config.jsonc"), cfg.to_string()).unwrap();

        let request = json!({
            "action":"prompt",
            "botWork":true,
            "cwd":root.path(),
            "mode":"build",
            "model":"local/deepseek-v4.1-flash/variant/legend",
            "parts":[{"type":"text","text":"check mcp tools"}]
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut work = crate::lyra::bridge::spawn_prompt(
            Some(http),
            request,
            false,
            Some(root.path().to_owned()),
            None,
        );
        while work.events.recv().await.is_some() {}
        let requests = bodies.lock().unwrap();
        assert!(
            requests[0].contains("本会话未开放分身"),
            "botWork without botAllowSubagents must keep subagents disabled: {}",
            &requests[0][..requests[0].len().min(600)]
        );
    }

    #[test]
    fn brain_turn_exposes_mutating_nova_control_receipt_and_blocks_unsafe_rollback() {
        use crate::threads::ToolCall;

        let make_tool = |id: u64, action: &str, status: &str, raw_output: Option<Value>, err_text: &str| {
            Item::Tool {
                id,
                ts: 0,
                call: ToolCall {
                    tool_call_id: format!("tc-{id}"),
                    parallel: false,
                    title: format!("Lyra / nova_control · {action}"),
                    kind: "nova_control".into(),
                    status: status.into(),
                    content: if err_text.is_empty() {
                        Vec::new()
                    } else {
                        vec![json!({ "type": "text", "text": err_text })]
                    },
                    locations: Vec::new(),
                    raw_input: Some(json!({ "action": action })),
                    raw_output,
                },
            }
        };

        let items = vec![
            Item::User {
                id: 1,
                text: "【用户消息】\n场景的轻量模型给我改成kimi k3.2-flash".into(),
                ts: 0,
                images: Vec::new(),
            },
            make_tool(
                2,
                "settings_get",
                "completed",
                Some(json!({"content":[{"type":"text","text":"{\"ok\":true,\"large\":true}"}]})),
                "",
            ),
            make_tool(
                3,
                "settings_update",
                "completed",
                Some(json!({"content":[{"type":"text","text":"{\"ok\":true,\"scene\":\"lightweight\",\"primaryModel\":\"梦嘉/kimi-k3.2-flash\"}"}]})),
                "",
            ),
        ];

        // 1. brain_turn omits rawOutput for read-only settings_get, but includes it for completed settings_update.
        let snap = brain_turn(
            &items,
            0,
            "场景的轻量模型给我改成kimi k3.2-flash",
            true,
        );
        let snap_items = snap["items"].as_array().unwrap();
        assert!(snap_items[0].get("rawOutput").is_none());
        assert!(snap_items[1].get("rawOutput").is_some());

        // 2. Rollback guard refuses when a mutating nova_control completed or is still running.
        assert!(has_non_rollbackable_control_write(&items, 0));
        let in_progress = vec![make_tool(2, "settings_update", "in_progress", None, "")];
        assert!(has_non_rollbackable_control_write(&in_progress, 0));

        // 3. Pure read-only settings_get or local parameter validation failure remains rollbackable.
        let read_only = vec![make_tool(2, "settings_get", "completed", None, "")];
        assert!(!has_non_rollbackable_control_write(&read_only, 0));
        let local_fail = vec![make_tool(
            2,
            "settings_update",
            "failed",
            None,
            "未在可用 Lyra 模型中找到匹配项",
        )];
        assert!(!has_non_rollbackable_control_write(&local_fail, 0));

        // 4. Uncertain relay network failure on team_skill_save blocks automatic rollback/replay.
        let uncertain_relay = vec![make_tool(
            2,
            "team_skill_save",
            "failed",
            None,
            "请求中转站超时：connection timed out",
        )];
        assert!(has_non_rollbackable_control_write(&uncertain_relay, 0));
    }
}
