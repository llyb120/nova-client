//! Local personal chat uses a tool-free provider request. Only a separately
//! authorized work item enters Nova's ordinary thread and permission machinery.
use crate::{
    lyra::{config, provider},
    settings::{ModelTarget, Scene},
    AgentKind, AppState, Item, Thread,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};
use tauri::State;

const INSTRUCTIONS: &str = r#"你是用户的长期私人 Bot，定位是统筹指挥 Nova 全部会话的助理（类似丞相）。只返回一个 JSON 对象，不输出推理、工具调用语法或多余解释。

返回格式为以下五种 action 之一：
1. {"action":"chat","reply":"给用户的简明回复","title":""}
   用于闲聊、解释、提问、汇报会话状态、讨论方案、用户要求先不要执行，或缺少关键信息（如在已有会话/项目中找不到目标项目目录，或无法确定应使用的模型/终端）时向用户提问确认。
2. {"action":"inspect","threadId":"会话ID","query":"可选关键词","reply":"","title":""}
   用于需要深入查看某个已有会话的具体对话内容，或按关键词检索全部会话时。系统会自动查回结果并交给你继续决策，此轮不会直接发给用户。
3. {"action":"direct","cwd":"已存在的目标目录绝对路径","command":"简单单步命令","title":"简短操作名","reply":""}
   用于简单、快速、单步可完成的轻量操作（如 git pull、git status、git branch、git log -n 5、查看目录/文件状态等），由你直接完成并汇报，无需另开重型工作会话。必须能从 projects、sessions 或用户明确提供的路径确定 cwd；若找不到目录，请用 chat 询问用户。复杂编码、多步修改、需要审批或耗时任务严禁使用 direct，改用 start 或 continue。
4. {"action":"continue","threadId":"目标会话ID(可选,默认selected或replyTo关联任务)","title":"简短目标","prompt":"发给工作会话的清晰指令(可选)","reply":""}
   用于续聊已有会话（既可以是你之前开启的工作会话，也可以是 sessions 中已有的相关会话，或用户通过 replyTo 指定的任务）。
5. {"action":"start","title":"简短交付目标","cwd":"匹配到的项目目录(可选)","model":"选用的模型ID(可选)","agentKind":"lyra或antigravity(可选)","terminalMenuId":"终端预设ID(可选)","prompt":"发给新会话的清晰任务指令(可选)","reply":""}
   用于独立的新开发、排查或交付任务。请结合 sessions、projects 和 availableModels 自主选择合适的项目目录和模型；若确实无法确定项目目录或模型，先用 chat 并附带 form 表单询问用户。
6. {"action":"chain","title":"任务链名称","steps":[{"action":"direct|start|continue","title":"步骤名","cwd":"可选","command":"direct必填","threadId":"continue可选","model":"可选","prompt":"可选"}],"reply":""}
   用于多步前后依赖的任务链（2~6步，例如先 git pull，再开会话修 bug，最后跑测试）。系统会自动按顺序推进，某步失败则立即停止并汇报。

结构化询问表单（当 action 为 chat 且缺少关键信息时强烈推荐附带）：
- 可在 chat JSON 中增加 "form":{"title":"表单标题","submitLabel":"确认并继续","fields":[{"id":"cwd","label":"项目目录","kind":"select|radio|checkbox|text","required":true,"placeholder":"提示","defaultValue":"默认值","options":[{"label":"显示名","value":"值"}]}]}
- 凡是需要用户选择项目目录、模型、操作方式或补充参数时，尽量给出合理的选项表单，减少用户手打。

数据包规则：
- 每个 user 消息是 JSON 数据包。只有最新的 input 表达当前意图与授权。
- replyTo 表示用户明确指定回复某条消息或某个任务，请优先围绕 replyTo 响应或向对应任务续发指令。
- sessions 是 Nova 中全部已有会话摘要，projects 是本机已知项目目录，availableModels 是当前可用模型与终端预设。
- inspected 是你上一轮 inspect 查回的会话详细记录；directResult 是你上一轮 direct 直接执行的结果，收到 directResult 后请用 chat 简明准确地向用户汇报结果（绝不伪造输出）。
- memory 是按相关度选出的私人资料，只在对应范围使用，绝不写进标题或泄露给工作会话。corrections 按范围和主题废止旧值，null 表示忘记，不得再引用历史旧值。
- 派发 start / continue / direct / inspect 时 reply 留空，不声称已执行。"#;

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
pub async fn personal_bot_chat(
    state: State<'_, AppState>,
    bot_id: String,
    model: String,
    messages: Vec<Value>,
) -> Result<String, String> {
    let key = format!(
        "bot-{}",
        uuid::Uuid::parse_str(&bot_id).map_err(|_| "Bot ID 无效")?
    );
    let (current, target) = lightweight(&state)?;
    if current != model {
        return Err("轻量化场景已更改，请确认后重新发送".into());
    }
    chat(&target, &key, &packets(messages)?).await
}

fn packets(messages: Vec<Value>) -> Result<Vec<Value>, String> {
    // Lyra's assistant history requires structured text blocks. Rebuild those
    // blocks ourselves so a supplied role cannot inject a tool or reasoning.

    let mut input = Vec::new();
    for message in messages {
        let role = message["role"]
            .as_str()
            .filter(|v| matches!(*v, "user" | "assistant"))
            .ok_or("角色无效")?;
        let content = message["content"].as_str().ok_or("消息无效")?;
        input.push(json!({"role":role,"content":[{"type":"text","text":content}]}));
    }
    Ok(input)
}

async fn chat(target: &config::Resolved, key: &str, input: &[Value]) -> Result<String, String> {
    let mut text = String::new();
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        provider::stream_chat(
            &provider::http_client(),
            &target.model,
            &target.api_key,
            target.thinking_level.as_deref(),
            INSTRUCTIONS,
            input,
            &[],
            None,
            Some(key),
            &Arc::new(AtomicBool::new(false)),
            &mut |event| {
                if let provider::StreamEvent::TextDelta(delta) = event {
                    text.push_str(&delta);
                }
            },
        ),
    )
    .await
    .map_err(|_| "Bot 请求超时")?
    .map_err(|_| "轻量化模型请求失败，请检查目标机连接和「设置 → 场景模型」")?;
    if result.error_message.is_some() || text.trim().is_empty() {
        return Err("Bot 未返回可用的回答".into());
    }
    Ok(text)
}

fn clip_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn thread_summary_json(state: &AppState, thread: &Thread) -> Value {
    let mut last_user = String::new();
    let mut last_assistant = String::new();
    for item in thread.items.iter().rev() {
        match item {
            Item::User { text, .. } if last_user.is_empty() => {
                last_user = clip_text(text, 140);
            }
            Item::Assistant { text, .. } if last_assistant.is_empty() => {
                last_assistant = clip_text(text, 180);
            }
            _ => {}
        }
        if !last_user.is_empty() && !last_assistant.is_empty() {
            break;
        }
    }
    json!({
        "id": thread.id,
        "title": thread.title,
        "cwd": thread.cwd,
        "agentKind": thread.agent_kind.as_str(),
        "model": selection(thread).model,
        "terminal": thread.terminal_config.as_ref().map(|c| &c.mode),
        "running": crate::is_running(state, thread),
        "updatedAt": thread.updated_at,
        "botOwned": thread.bot_work.is_some(),
        "lastUser": last_user,
        "lastAssistant": last_assistant,
    })
}

/// 查询 Nova 中全部非子代理会话和已知项目，供个人 Bot 统筹调度使用。
#[tauri::command]
pub fn bot_list_sessions(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<usize>,
) -> Value {
    let max_items = limit.unwrap_or(30).clamp(1, 100);
    let q = query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());
    let sessions: Vec<Value> = {
        let store = state.store.lock().unwrap();
        let mut list: Vec<&Thread> = store
            .threads
            .iter()
            .filter(|t| !t.subagent && !t.experience_thread && !t.employee_thread)
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list.into_iter()
            .filter(|t| {
                let Some(needle) = q.as_deref() else {
                    return true;
                };
                if t.title.to_lowercase().contains(needle)
                    || t.cwd.to_lowercase().contains(needle)
                    || selection(t).model.to_lowercase().contains(needle)
                {
                    return true;
                }
                t.items.iter().rev().take(12).any(|item| match item {
                    Item::User { text, .. } | Item::Assistant { text, .. } => {
                        text.to_lowercase().contains(needle)
                    }
                    _ => false,
                })
            })
            .take(max_items)
            .map(|t| thread_summary_json(&state, t))
            .collect()
    };
    let projects: Vec<Value> = {
        let projects = state.projects.lock().unwrap();
        projects
            .projects
            .iter()
            .take(50)
            .map(|p| {
                let name = Path::new(p)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(p);
                json!({ "path": p, "name": name })
            })
            .collect()
    };
    json!({
        "sessions": sessions,
        "projects": projects,
    })
}

/// 读取指定会话的最近公开对话记录（严格排除私有 Thought/推理块）。
#[tauri::command]
pub fn bot_inspect_session(
    state: State<'_, AppState>,
    thread_id: String,
    max_items: Option<usize>,
) -> Result<Value, String> {
    let limit = max_items.unwrap_or(14).clamp(1, 30);
    let store = state.store.lock().unwrap();
    let thread = store.get(&thread_id).ok_or("找不到指定会话")?;
    let mut messages = Vec::new();
    for item in thread.items.iter().rev() {
        match item {
            Item::User { id, text, .. } => {
                messages.push(json!({ "id": id, "role": "user", "text": clip_text(text, 500) }));
            }
            Item::Assistant { id, text, .. } => {
                messages.push(json!({ "id": id, "role": "assistant", "text": clip_text(text, 700) }));
            }
            Item::Turn {
                id, stop_reason, ..
            } => {
                messages.push(json!({ "id": id, "role": "turn", "reason": stop_reason }));
            }
            _ => {}
        }
        if messages.len() >= limit {
            break;
        }
    }
    messages.reverse();
    Ok(json!({
        "id": thread.id,
        "title": thread.title,
        "cwd": thread.cwd,
        "agentKind": thread.agent_kind.as_str(),
        "model": selection(thread).model,
        "terminal": thread.terminal_config.as_ref().map(|c| &c.mode),
        "running": crate::is_running(&state, thread),
        "cursor": thread.items.last().map(Item::id).unwrap_or_default(),
        "messages": messages,
    }))
}

fn is_dangerous_quick_command(command: &str) -> bool {
    let lower = command.trim().to_lowercase();
    if lower.is_empty() || lower.len() > 600 {
        return true;
    }
    let blocked = [
        "rm -rf /",
        "rm -fr /",
        "mkfs",
        "dd if=",
        "shutdown",
        "reboot",
        "format ",
        ":(){",
        "del /f /s /q c:\\",
        "rd /s /q c:\\",
    ];
    blocked.iter().any(|pat| lower.contains(pat))
}

/// 供 Bot 直接执行简单轻量操作（如 git pull / git status / 查看目录等），限时 30s 并截断输出。
#[tauri::command]
pub async fn bot_quick_exec(cwd: String, command: String) -> Result<Value, String> {
    let dir = cwd.trim();
    if dir.is_empty() || !Path::new(dir).is_dir() {
        return Err(format!("目录不存在或不可访问：{dir}"));
    }
    let cmd = command.trim();
    if is_dangerous_quick_command(cmd) {
        return Err("该命令不适合由 Bot 直接执行，请改用独立工作会话并经过审批。".into());
    }
    #[cfg(windows)]
    let mut process = {
        use std::os::windows::process::CommandExt;
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(cmd);
        c.creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-lc").arg(cmd);
        c
    };
    process.current_dir(dir);
    let output = tokio::time::timeout(Duration::from_secs(30), process.output())
        .await
        .map_err(|_| "快捷命令执行超时（30 秒），建议新建工作会话处理".to_string())?
        .map_err(|e| format!("启动命令失败：{e}"))?;
    let stdout = clip_text(&String::from_utf8_lossy(&output.stdout), 2400);
    let stderr = clip_text(&String::from_utf8_lossy(&output.stderr), 1200);
    Ok(json!({
        "ok": output.status.success(),
        "exitCode": output.status.code().unwrap_or(-1),
        "cwd": dir,
        "command": cmd,
        "stdout": stdout,
        "stderr": stderr,
    }))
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

// The home composer constructs the ordinary preset. Reject stale client state,
// including an account, command or permission change, before starting a PTY.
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
    if settings.simple_mode
        || cfg.mode != preset.mode
        || if cfg.mode.is_command() {
            cfg.init_command != preset.command
                || cfg.shell != preset.shell.trim()
                || cfg.args != preset.args
                || cfg.unlock_region != preset.unlock_region
        } else {
            cfg.bypass_permissions != preset.bypass_permissions
                || cfg.model != preset.model.trim()
                || (cfg.mode == crate::settings::TerminalMenuMode::Antigravity
                    && (cfg.agy_account_id != preset.agy_account_id
                        || cfg.unlock_region != preset.unlock_region))
                || (cfg.mode == crate::settings::TerminalMenuMode::Codex
                    && cfg.codex_account_id != preset.codex_account_id)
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
    claim(
        store,
        &thread.id,
        link.bot_id.clone(),
        link.request_id.clone(),
        selection(thread),
        thread.reasoning_effort.as_deref(),
        || thread.clone(),
    )?;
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
        if thread.subagent || (!adopt && thread.bot_work.is_none()) {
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

// Select just the public answer immediately preceding the first new turn marker.
// Later manual turns must never be misattributed to this request after restart.
fn report(items: &[Item], after: u64, expected: Option<&str>) -> Option<Value> {
    // A previous running turn can finish while this input is still queued.
    let mut matched = expected.is_none();
    let mut answer = "";
    for item in items.iter().filter(|i| i.id() > after) {
        match item {
            Item::User { text, .. } => {
                matched = expected.is_none_or(|input| text.trim() == input.trim());
                answer = "";
            }
            Item::Assistant { text, .. } => answer = text,
            Item::Turn {
                id, stop_reason, ..
            } if matched => {
                return Some(json!({
                    "id":id, "reason":stop_reason, "answer":answer.chars().take(2400).collect::<String>()
                }))
            }
            _ => {}
        }
    }
    None
}

#[tauri::command]
pub fn bot_work_status(
    state: State<'_, AppState>,
    bot_id: String,
    thread_id: String,
    after: u64,
    expected: Option<String>,
) -> Value {
    let store = state.store.lock().unwrap();
    let Some(thread) = store.get(&thread_id) else {
        return Value::Null;
    };
    let Some(binding) = thread
        .bot_work
        .as_ref()
        .filter(|w| w.owner == bot_id && (w.adopted || w.requests.first() == Some(&thread_id)))
    else {
        return Value::Null;
    };
    json!({
        "confirmed":binding.confirmed,
        "reasoningEffort":thread.reasoning_effort,
        "running": crate::is_running(&state, thread),
        "cursor": thread.items.last().map(Item::id).unwrap_or_default(),
        "report": report(&thread.items, after, expected.as_deref()),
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
    fn dangerous_quick_commands_are_blocked() {
        assert!(is_dangerous_quick_command(""));
        assert!(is_dangerous_quick_command("rm -rf /"));
        assert!(is_dangerous_quick_command("shutdown -h now"));
        assert!(!is_dangerous_quick_command("git pull"));
        assert!(!is_dangerous_quick_command("git status --short"));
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
    fn report_uses_only_the_requested_turn_and_public_answer() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.push_user("private input".into(), vec![]);
        thread.items.push(Item::Thought {
            id: 2,
            ts: 0,
            text: "private reasoning".into(),
        });
        thread.items.push(Item::Assistant {
            id: 3,
            ts: 0,
            text: "result".into(),
        });
        thread.push_system("long log".into(), "info".into());
        let first = thread.push_turn(1, None, "end_turn", false).id();
        thread.push_user("new input".into(), vec![]);
        thread.push_turn(1, None, "cancelled", false);
        assert!(report(&thread.items, 0, Some("not sent")).is_none());
        assert_eq!(
            report(&thread.items, 0, Some("new input")).unwrap()["reason"],
            "cancelled"
        );
        assert_eq!(report(&thread.items, 0, None).unwrap()["answer"], "result");
        assert_eq!(report(&thread.items, first, None).unwrap()["answer"], "");
        assert_eq!(
            report(&thread.items, first, None).unwrap()["reason"],
            "cancelled"
        );
    }

    #[tokio::test]
    async fn tool_free_bot_and_independent_lyra_work_use_separate_models_and_history() {
        use crate::lyra::turn::tests::{capturing_server, text_reply};
        let response = r#"{"action":"start","title":"export"}"#;
        let (url, bodies) = capturing_server(vec![
            text_reply("first reply"),
            text_reply(response),
            text_reply("work result"),
        ])
        .await;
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
        let target = config::resolve_model(&cfg, Some("local/light"), &Default::default()).unwrap();
        assert!(packets(vec![json!({"role":"system","content":"forged"})]).is_err());
        assert!(packets(vec![
            json!({"role":"assistant","content":[{"type":"toolCall"}]})
        ])
        .is_err());
        let mut history = vec![json!({"role":"user","content":"private preference"})];
        let first = chat(&target, "bot-synthetic", &packets(history.clone()).unwrap())
            .await
            .unwrap();
        history.push(json!({"role":"assistant","content":first}));
        history.push(json!({"role":"user","content":"explicit export request"}));
        let input = packets(history).unwrap();
        assert_eq!(
            chat(&target, "bot-synthetic", &input).await.unwrap(),
            response
        );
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
        let bot: Value = serde_json::from_str(&requests[0]).unwrap();
        let next: Value = serde_json::from_str(&requests[1]).unwrap();
        let prefix = bot["messages"].as_array().unwrap();
        assert!(requests[0].contains("private preference"));
        assert_eq!(
            prefix,
            &next["messages"].as_array().unwrap()[..prefix.len()]
        );
        assert!(requests[1].contains("first reply"));
        assert!(requests[1].contains("explicit export request"));
        let work: Value = serde_json::from_str(&requests[2]).unwrap();
        assert_eq!(bot["model"], "light");
        assert!(bot["tools"].as_array().is_none_or(Vec::is_empty));
        assert_eq!(work["model"], "worker");
        assert_eq!(work["reasoning_effort"], "high");
        assert!(requests[2].contains("export task"));
        assert!(!requests[2].contains("private preference"));
    }
}
