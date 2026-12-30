use crate::acp::{
    EV_LOG, EV_OPTIONS, EV_THREADS, EV_TURN, EV_UPDATE,
};
use crate::model_cache;
use crate::threads::{
    file_uri_to_local_path, now_ms, save_attachment_to_temp, AgentKind, Item,
    PrintedToolPresentation, PromptImage, ToolCall,
};
use crate::{nova_data_dir, AppState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager};

/// 会话当前已追加的团队 skill 名称。
fn thread_team_skills(app: &AppHandle, thread_id: &str) -> Vec<String> {
    let state = app.state::<AppState>();
    let store = state.store.lock().unwrap();
    store
        .get(thread_id)
        .map(|thread| thread.team_skills.clone())
        .unwrap_or_default()
}

/// 下发给 bridge 的团队 skill 列表（只影响本会话）。
fn team_skills_request(skills: &[crate::lyra::prompt::Skill]) -> Value {
    json!(skills
        .iter()
        .map(|skill| json!({
            "name": skill.name,
            "description": skill.description,
            "path": skill.path.to_string_lossy(),
        }))
        .collect::<Vec<_>>())
}

struct RunningBridge {
    control: tokio::sync::mpsc::UnboundedSender<String>,
    /// 注册代数（run_epoch），用于区分同一 session 的新旧回合。
    registration: u64,
    abort: tokio::task::AbortHandle,
}

impl RunningBridge {
    fn identity(&self) -> u64 {
        self.registration
    }
}

fn kill_running(bridge: &RunningBridge) {
    bridge.abort.abort();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadEventsOutcome {
    Completed,
    Superseded,
}

pub struct LyraRuntime {
    app: AppHandle,
    running_children: Mutex<HashMap<String, RunningBridge>>,
    running: Mutex<HashSet<String>>,
    turn_started: Mutex<HashMap<String, Instant>>,
    /// 最近已结算的本轮用量，异常出口没有 done 帧时仍能存入 Turn。
    turn_usage: Mutex<HashMap<String, Value>>,
    pending_permissions: Mutex<HashMap<String, (String, String, bool)>>,
    /// 后台 MCP 暂停等待确认的高风险操作，按 threadId 存储，供 `automation_mcp` 读取返回 `needs_confirmation`。
    pending_confirmations: Mutex<HashMap<String, Value>>,
    model_options: Mutex<Option<Value>>,
    model_options_refreshing: AtomicBool,
    model_options_revalidated: AtomicBool,
    /// 本地 Lyra 配置变化代数，避免旧模型列表覆盖新配置结果。
    config_generation: AtomicU64,
    next_run_epoch: AtomicU64,
    run_epochs: Mutex<HashMap<String, u64>>,
    /// 每个会话的推流序号：被门控（非前台会话）的增量也占用序号，前端据此发现漏条并补快照。
    stream_seq: Mutex<HashMap<String, u64>>,
}

#[derive(Clone, Debug, Default)]
pub struct PromptRunOptions {
    pub tool_profile: Option<String>,
    pub tool_scope: Option<String>,
    pub max_tool_rounds: Option<usize>,
    /// Optional sanitized user text to show in UI (`Item::User`) while sending full `text` to the model.
    pub display_text: Option<String>,
    /// Set only by the host's delegated completion callback, not by public prompt IPC.
    pub(crate) advisor_host_event: bool,
}

impl LyraRuntime {
    pub fn new(app: AppHandle) -> Arc<Self> {
        Arc::new(Self {
            app,
            running_children: Mutex::new(HashMap::new()),
            running: Mutex::new(HashSet::new()),
            turn_started: Mutex::new(HashMap::new()),
            turn_usage: Mutex::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            pending_confirmations: Mutex::new(HashMap::new()),
            model_options: Mutex::new(None),
            model_options_refreshing: AtomicBool::new(false),
            model_options_revalidated: AtomicBool::new(false),
            config_generation: AtomicU64::new(0),
            next_run_epoch: AtomicU64::new(1),
            run_epochs: Mutex::new(HashMap::new()),
            stream_seq: Mutex::new(HashMap::new()),
        })
    }

    /// 按当前设置复用 provider 连接池；代理修改后下一次请求立即使用新配置。
    fn native_http(&self) -> reqwest::Client {
        crate::lyra::provider::http_client()
    }

    pub fn is_running(&self, thread_id: &str) -> bool {
        self.running.lock().unwrap().contains(thread_id)
    }

    pub fn has_pending_permission(&self, request_key: &str) -> bool {
        self.pending_permissions
            .lock()
            .unwrap()
            .contains_key(request_key)
    }

    pub fn pending_confirmation(&self, thread_id: &str) -> Option<Value> {
        self.pending_confirmations
            .lock()
            .unwrap()
            .get(thread_id)
            .cloned()
    }

    pub fn clear_pending_confirmation(&self, thread_id: &str) {
        self.pending_confirmations.lock().unwrap().remove(thread_id);
    }

    pub async fn run_prompt(
        self: Arc<Self>,
        thread_id: String,
        text: String,
        images: Vec<PromptImage>,
    ) {
        self.run_prompt_inner(thread_id, text, images, true, PromptRunOptions::default())
            .await;
    }

    pub async fn run_prompt_with_options(
        self: Arc<Self>,
        thread_id: String,
        text: String,
        images: Vec<PromptImage>,
        options: PromptRunOptions,
    ) {
        self.run_prompt_inner(thread_id, text, images, true, options)
            .await;
    }

    async fn run_prompt_inner(
        self: Arc<Self>,
        thread_id: String,
        text: String,
        images: Vec<PromptImage>,
        show_user: bool,
        options: PromptRunOptions,
    ) -> bool {
        if self.is_running(&thread_id) {
            return false;
        }
        let mut title_job: Option<(String, String)> = None;
        let (cwd, model, mode, reasoning_effort, context, session_id, bot_work, bot_allow_subagents, bot_brain) = {
            let state = self.app.state::<AppState>();
            let mut store = state.store.lock().unwrap();
            let Some(thread) = store.get_mut(&thread_id) else {
                return true;
            };
            if thread.agent_kind != AgentKind::Lyra {
                drop(store);
                self.push_system(&thread_id, "该模型尚未迁移到 Lyra，未执行请求".into(), "error");
                self.set_running(&thread_id, false, Some("error"));
                return true;
            }
            let context = thread.take_prompt_context("Lyra");
            let session_id = thread.acp_session_id.clone();
            let first=thread.items.len();
            let ui_text = options
                .display_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&text);
            let item = show_user.then(|| thread.push_user(ui_text.to_string(), images.clone()));
            if show_user && thread.title == "新会话" {
                if thread.bot_brain {
                    thread.title = "Bot 大脑".into();
                } else if thread.bot_work.is_some() {
                    // Keep delegated input out of the optional title provider.
                    let goal = if options.display_text.is_some() {
                        ui_text
                    } else {
                        ui_text.lines().nth(1).unwrap_or(ui_text)
                    };
                    thread.title = format!("Bot · {}", derive_title(goal, !images.is_empty()));
                    let _ = self.app.emit(EV_THREADS, json!({}));
                } else {
                    let fallback = derive_title(ui_text, !images.is_empty());
                    thread.title = fallback.clone();
                    title_job = Some((ui_text.to_string(), fallback));
                    let _ = self.app.emit(EV_THREADS, json!({}));
                }
            }
            if let Some(item) = &item {
                let _ = self.emit_update(&thread_id, item);
            }
            let values = (
                thread.cwd.clone(),
                thread.model.clone(),
                thread.mode.clone(),
                thread.reasoning_effort.clone(),
                context,
                session_id,
                thread.bot_work.is_some(),
                thread.bot_work.as_ref().is_some_and(|b| b.allow_subagents),
                thread.bot_brain,
            );
            store.save_thread_from(&thread_id,first);
            values
        };
        if let Some((prompt, fallback)) = title_job {
            self.app.state::<AppState>().generate_title(
                &AgentKind::Lyra,
                thread_id.clone(),
                prompt,
                fallback,
            );
        }
        // `/team:<name>`：显式追加团队 skill 到本会话（仅本会话生效）。
        // 开头引用的技能找不到（未配置中转站/已关闭团队 Skills/不存在）就直接报错，不白跑模型。
        let requested_team = crate::lyra::prompt::extract_team_skill_names(&text);
        if !bot_brain && !requested_team.is_empty() {
            let leading_team = crate::lyra::prompt::leading_team_skill_names(&text);
            // 先全部校验/落地，任一开头的 /team: 失败就整体放弃，一条也不追加（原子性）。
            let mut resolved: Vec<crate::lyra::prompt::Skill> = Vec::new();
            for name in &requested_team {
                match crate::team_skills::ensure_local_skill(&self.app, name).await {
                    Ok(skill) => resolved.push(skill),
                    Err(error) => {
                        if leading_team.iter().any(|item| item == name) {
                            self.push_system(
                                &thread_id,
                                format!("/team:{name} 无法启用：{error}"),
                                "error",
                            );
                            self.set_running(&thread_id, false, Some("error"));
                            return true;
                        }
                        // 正文中间引用了不可用的技能：不阻塞会话，交给模型按原文处理。
                    }
                }
            }
            if !resolved.is_empty() {
                let appended = {
                    let state = self.app.state::<AppState>();
                    let mut store = state.store.lock().unwrap();
                    let mut appended = false;
                    if let Some(thread) = store.get_mut(&thread_id) {
                        for skill in &resolved {
                            appended |= thread.append_team_skill(&skill.name);
                        }
                    }
                    if appended {
                        store.save_thread_meta(&thread_id);
                    }
                    appended
                };
                if appended {
                    let names = thread_team_skills(&self.app, &thread_id);
                    let _ = self.app.emit(
                        "thread:meta-changed",
                        json!({ "threadId": thread_id, "teamSkills": names }),
                    );
                }
            }
        }
        let run_epoch = self.next_run_epoch.fetch_add(1, Ordering::Relaxed);
        self.run_epochs
            .lock()
            .unwrap()
            .insert(thread_id.clone(), run_epoch);
        self.clear_pending_confirmation(&thread_id);
        self.set_running(&thread_id, true, None);
        let related_context=context.as_ref().is_some_and(|text|!text.trim().is_empty());
        let mut parts = Vec::new();
        if let Some(context) = context {
            parts.push(json!({ "type": "text", "text": context }));
        }
        parts.extend(prompt_parts(&text, &images));
        let lightweight_model = self.app.state::<AppState>().lyra_lightweight_model();
        let mut request = json!({
            "action": "prompt",
            "threadId": thread_id,
            "cwd": cwd,
            "sessionId": session_id,
            "model": model,
            "mode": mode,
            "reasoningEffort": reasoning_effort,
            "lightweightModel": lightweight_model,
            "parts": parts,
            "advisorHumanText": text,
            "advisorHostEvent": options.advisor_host_event || !show_user,
            "advisorRelatedContext":related_context,
            "advisorAttachmentCount": images.len()
        });
        if bot_brain { request["botBrain"] = json!(true); }
        if bot_work { request["botWork"] = json!(true); }
        if bot_allow_subagents { request["botAllowSubagents"] = json!(true); }
        if let Some(profile) = options.tool_profile.filter(|s| !s.is_empty()) {
            request["toolProfile"] = json!(profile);
        }
        if let Some(scope) = options.tool_scope.filter(|s| !s.is_empty()) {
            request["toolScope"] = json!(scope);
        }
        if let Some(max_rounds) = options.max_tool_rounds {
            request["maxToolRounds"] = json!(max_rounds);
        }
        // 本会话已启用的团队 skill：本地缺失则按需拉一次，已删除/不可解析的优雅跳过。
        let session_team_skills = crate::team_skills::resolve_session_skills(
            &self.app,
            &thread_team_skills(&self.app, &thread_id),
        )
        .await;
        if !session_team_skills.is_empty() {
            request["teamSkills"] = team_skills_request(&session_team_skills);
        }
        let outcome = self
            .run_prompt_inprocess(&thread_id, request, run_epoch)
            .await;
        if !self.is_current_run(&thread_id, run_epoch) {
            return true;
        }
        let succeeded = outcome.is_ok();
        if let Err(error) = outcome {
            self.push_system(
                &thread_id,
                format!("Lyra 请求失败：{error}"),
                "error",
            );
        }
        self.finish_turn_if_current(
            &thread_id,
            run_epoch,
            if succeeded { "end_turn" } else { "error" },
            None,
        );
        true
    }

    pub async fn cancel(&self, thread_id: &str) {
        // 先封住分身 调度和排队工作，避免停止过程被当成模型失效后继续派生。
        crate::lyra::session::stop_for_thread(thread_id);
        if self.is_running(thread_id) {
            self.push_system(thread_id, "已停止当前任务。".into(), "warn");
        }
        let bridge = self
            .running_children
            .lock()
            .unwrap()
            .get(thread_id)
            .map(|bridge| (bridge.control.clone(), bridge.identity()));
        let target = bridge.as_ref().map(|(_, identity)| *identity);
        if let Some((control, _)) = bridge {
            let _ = write_control(&control, &json!({ "action": "cancel" })).await;
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let target_is_running = self
                    .running_children
                    .lock()
                    .unwrap()
                    .get(thread_id)
                    .is_some_and(|bridge| Some(bridge.identity()) == target);
                if !target_is_running {
                    break;
                }
            }
        }
        let bridge = {
            let mut running = self.running_children.lock().unwrap();
            running
                .get(thread_id)
                .is_some_and(|bridge| Some(bridge.identity()) == target)
                .then(|| running.remove(thread_id))
                .flatten()
        };
        if let Some(bridge) = bridge {
            kill_running(&bridge);
            // 进程内（Lyra）bridge 的中断轨迹（pendingMessages）只在轮次收尾时写盘；
            // 宽限期内没能自行结束（典型：卡在长时间工具执行里，工具不响应取消），
            // 被强制 abort 意味着这次中断内容没来得及持久化。回退到 Nova 侧接力上下文，
            // 把已流出的中断轮注入下一条提示，避免续聊时上下文退回上次结论。
            let state = self.app.state::<AppState>();
            let mut store = state.store.lock().unwrap();
            if let Some(thread) = store.get_mut(thread_id) {
                thread.handoff_from = Some(AgentKind::Lyra);
            }
            store.save_thread_meta(&thread_id);
        }
        self.finish_turn(thread_id, "cancelled", None);
    }

    /// 原生 steer 直接把用户消息排入当前 Agent run；空闲时开启新轮次。
    pub async fn steer_prompt(
        self: &Arc<Self>,
        thread_id: String,
        text: String,
        images: Vec<PromptImage>,
    ) {
        if self.is_running(&thread_id) {
            self.native_steer_prompt(&thread_id, text, images).await;
            return;
        }
        self.clone().run_prompt(thread_id, text, images).await;
    }

    async fn native_steer_prompt(
        self: &Arc<Self>,
        thread_id: &str,
        text: String,
        images: Vec<PromptImage>,
    ) {
        self.native_steer_prompt_with(thread_id, text, images, true, false).await;
    }

    async fn native_steer_prompt_with(
        self: &Arc<Self>,
        thread_id: &str,
        text: String,
        images: Vec<PromptImage>,
        show_user: bool,
        host_event: bool,
    ) {
        // set_running 早于 bridge 注册，极快的补充提示可能命中这个短窗口；稍候 bridge 就绪。
        let mut control = None;
        for _ in 0..20 {
            control = self
                .running_children
                .lock()
                .unwrap()
                .get(thread_id)
                .map(|bridge| bridge.control.clone());
            if control.is_some() || !self.is_running(thread_id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let Some(control) = control else {
            if !self.is_running(thread_id) {
                self.clone().run_prompt_inner(thread_id.to_string(),text,images,show_user,
                    PromptRunOptions{advisor_host_event:host_event,..Default::default()}).await;
            } else {
                self.push_system(thread_id, "引导失败：运行通道尚未就绪。".into(), "error");
            }
            return;
        };

        // 运行中的 /team:<name>：同样落地并追加到会话（开头引用失败就直接报错，不发无效引导）。
        let requested_team = crate::lyra::prompt::extract_team_skill_names(&text);
        if !requested_team.is_empty() {
            let leading_team = crate::lyra::prompt::leading_team_skill_names(&text);
            // 先全部校验/落地，任一开头的 /team: 失败就一条也不追加。
            let mut resolved: Vec<crate::lyra::prompt::Skill> = Vec::new();
            for name in &requested_team {
                match crate::team_skills::ensure_local_skill(&self.app, name).await {
                    Ok(skill) => resolved.push(skill),
                    Err(error) => {
                        if leading_team.iter().any(|item| item == name) {
                            self.push_system(
                                thread_id,
                                format!("/team:{name} 无法启用：{error}"),
                                "error",
                            );
                            return;
                        }
                    }
                }
            }
            if !resolved.is_empty() {
                let appended = {
                    let state = self.app.state::<AppState>();
                    let mut store = state.store.lock().unwrap();
                    let mut appended = false;
                    if let Some(thread) = store.get_mut(thread_id) {
                        for skill in &resolved {
                            appended |= thread.append_team_skill(&skill.name);
                        }
                    }
                    if appended {
                        store.save_thread_meta(thread_id);
                    }
                    appended
                };
                if appended {
                    let names = thread_team_skills(&self.app, thread_id);
                    let _ = self.app.emit(
                        "thread:meta-changed",
                        json!({ "threadId": thread_id, "teamSkills": names }),
                    );
                }
            }
        }

        // 先落 UI transcript，保证 bridge 注入后产生的新输出一定排在引导消息之后。
        if show_user {
            let state = self.app.state::<AppState>();
            let mut store = state.store.lock().unwrap();
            let Some(thread) = store.get_mut(thread_id) else {
                return;
            };
            let first=thread.items.len();
            let item = thread.push_user(text.clone(), images.clone());
            let _ = self.emit_update(thread_id, &item);
            store.save_thread_from(thread_id,first);
        }

        let parts = prompt_parts(&text, &images);
        let mut message = json!({ "action": "steer", "parts": parts, "advisorHostEvent":host_event || !show_user,
            "advisorHumanText":text,"advisorAttachmentCount":images.len() });
        // 只有本条 steer 显式引用了 /team:<name> 才附带清单：普通引导不再重复拼整段列表。
        if !requested_team.is_empty() {
            let session_team_skills = crate::team_skills::resolve_session_skills(
                &self.app,
                &thread_team_skills(&self.app, thread_id),
            )
            .await;
            if !session_team_skills.is_empty() {
                message["teamSkills"] = team_skills_request(&session_team_skills);
            }
        }
        if let Err(error) = write_control(&control, &message).await {
            self.push_system(thread_id, format!("引导发送失败：{error}"), "error");
        }
    }

    pub(crate) async fn advisor_host_callback(self:Arc<Self>,thread_id:String,text:String) {
        if self.is_running(&thread_id) {
            self.native_steer_prompt_with(&thread_id,text,Vec::new(),true,true).await;
        }else{
            self.run_prompt_inner(thread_id,text,Vec::new(),true,
                PromptRunOptions{advisor_host_event:true,..Default::default()}).await;
        }
    }

    pub fn forget_session_of_thread(&self, thread_id: &str) {
        if let Some(bridge) = self.running_children.lock().unwrap().remove(thread_id) {
            kill_running(&bridge);
        }
    }

    pub async fn fork_session(
        &self,
        cwd: &str,
        session_id: &str,
        retained_turns: usize,
    ) -> Result<String, String> {
        let value = self
            .run_bridge(
                cwd,
                json!({
                    "action": "fork",
                    "cwd": cwd,
                    "sessionId": session_id,
                    "retainedTurns": retained_turns,
                }),
            )
            .await?;
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "Lyra fork 未返回新会话 ID".into())
    }

    pub fn shutdown(&self) {
        for bridge in std::mem::take(&mut *self.running_children.lock().unwrap()).into_values() {
            kill_running(&bridge);
        }
    }

    pub fn seed_model_options(&self, value: Value) {
        *self.model_options.lock().unwrap() = Some(value);
    }

    /// 后端启动配置（API Key / 可执行文件 / 代理）变化后，缓存的模型列表就过期了，
    /// 必须立刻用新配置重拉，成功后由 EV_OPTIONS 推给前端。否则用户填完 API Key
    /// 也只能看到空列表，直到下次重启应用。
    /// 不先清内存：旧缓存继续服务前端，拉到新列表后再覆盖。
    pub fn refresh_model_options_soon(self: &Arc<Self>) {
        self.model_options_revalidated
            .store(false, Ordering::SeqCst);
        // 旧配置的探测可能仍在飞行中，等它退出 refreshing 闸门再用新配置重拉。
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            while manager.model_options_refreshing.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            manager.spawn_revalidate_model_options();
        });
    }

    /// 本地 `config.jsonc` 发生变化时调用。当前正在执行的任务不打断，
    /// 但会让下一轮请求和模型列表使用新配置。
    pub fn notify_config_changed(self: &Arc<Self>) {
        self.invalidate_lyra_config();
    }

    fn invalidate_lyra_config(self: &Arc<Self>) {
        crate::lyra_complete::invalidate_config_cache();
        self.config_generation.fetch_add(1, Ordering::SeqCst);
        *self.model_options.lock().unwrap() = None;
        let _ = self.app.emit(
            EV_OPTIONS,
            json!({
                "agentKind": "lyra",
                "options": self.pending_model_options(),
            }),
        );
        self.refresh_model_options_soon();
    }

    /// 返回当前缓存的模型列表，供同步的远程快照构建逻辑使用。
    pub fn get_model_options(&self) -> Option<Value> {
        self.model_options.lock().unwrap().clone()
    }

    pub fn spawn_revalidate_model_options(self: &Arc<Self>) {
        if self.model_options_revalidated.load(Ordering::SeqCst)
            || self
                .model_options_refreshing
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return;
        }
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = manager.refresh_model_options().await {
                let _ = manager.app.emit(
                    EV_LOG,
                    format!("[Lyra] 拉取模型列表失败：{error}"),
                );
            }
            manager
                .model_options_refreshing
                .store(false, Ordering::SeqCst);
        });
    }

    pub async fn ensure_model_options(self: &Arc<Self>) -> Result<Value, String> {
        if let Some(value) = self.model_options.lock().unwrap().clone() {
            self.spawn_revalidate_model_options();
            return Ok(value);
        }
        self.spawn_revalidate_model_options();
        Ok(self.pending_model_options())
    }

    /// 真实列表还没拉到时给前端的占位。带 pending 标记，前端才知道这不是最终结果，
    /// 下次打开选择器可以再问一次，而不是把空列表当成已加载缓存住。
    fn pending_model_options(&self) -> Value {
        json!({
            "configOptions": [{ "id": "model", "name": "Model", "currentValue": "", "options": [] }],
            "modes": null,
            "pending": true,
        })
    }

    async fn refresh_model_options(&self) -> Result<Value, String> {
        let generation = self.config_generation.load(Ordering::SeqCst);
        let cwd = std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let value = self
            .run_bridge(&cwd, json!({ "action": "models", "cwd": cwd }))
            .await?;
        if generation != self.config_generation.load(Ordering::SeqCst) {
            return Err("Lyra 配置已更新，丢弃旧模型列表".into());
        }
        *self.model_options.lock().unwrap() = Some(value.clone());
        model_cache::save(&crate::nova_data_dir(&self.app), "lyra", &value);
        let _ = self.app.emit(
            EV_OPTIONS,
            json!({ "agentKind": "lyra", "options": value }),
        );
        self.model_options_revalidated.store(true, Ordering::SeqCst);
        Ok(value)
    }

    pub fn generate_title_async(
        self: &Arc<Self>,
        thread_id: String,
        prompt: String,
        fallback: String,
        model: String,
    ) {
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            let cwd = std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let request = json!({
                "action": "title",
                "cwd": cwd,
                "model": model,
                "prompt": format!(
                    "请为下面用户第一次提示词生成一个简短会话标题。\n只输出标题本身，不要解释，不要引号，不要句号。\n中文最多12个字，英文最多6个词。\n\n用户提示词：\n{}",
                    prompt.trim()
                )
            });
            let Ok(output) = manager.run_bridge(&cwd, request).await else {
                return;
            };
            let title = normalize_title(output.as_str().unwrap_or(""), &fallback);
            if title == fallback {
                return;
            }
            let state = manager.app.state::<AppState>();
            let mut store = state.store.lock().unwrap();
            if let Some(thread) = store.get_mut(&thread_id) {
                if thread.title == "新会话" || thread.title == fallback {
                    thread.title = title;
                    store.save_thread_meta(&thread_id);
                    let _ = manager.app.emit(EV_THREADS, json!({}));
                }
            }
        });
    }

    /// Lyra 一次性全长无工具生成，不使用行内补全的短输出限制。
    pub async fn generate_text_once(&self, model: &str, prompt: String) -> Result<String, String> {
        let output = crate::lyra::run_oneshot(
            &self.native_http(),
            &json!({ "action": "generate", "model": model, "prompt": prompt }),
            None,
        ).await?;
        output.as_str().map(str::to_owned)
            .ok_or_else(|| "Lyra 文本生成返回了非文本结果".to_string())
    }

    /// 一次性行内补全：Rust 直连 provider HTTP（不冷启 Node）。
    /// 仅 openai-completions / openai-responses；其它协议再回退 bridge。
    pub async fn complete_once(
        &self,
        cwd: &str,
        model: &str,
        prompt: String,
    ) -> Result<String, String> {
        let data_dir = nova_data_dir(&self.app);
        match crate::lyra_complete::complete_direct(
            &self.native_http(),
            &data_dir,
            &HashMap::new(),
            model,
            &prompt,
        )
        .await
        {
            Ok(text) => return Ok(text),
            Err(error)
                if error.contains("补全暂不支持直连协议")
                    || error.contains("provider 缺少 api") =>
            {
                // anthropic / google 等仍走 bridge
            }
            Err(error) => return Err(error),
        }
        let request = json!({
            "action": "complete",
            "cwd": cwd,
            "model": model,
            "prompt": prompt,
        });
        let output = self.run_bridge(cwd, request).await?;
        Ok(output.as_str().unwrap_or_default().trim().to_string())
    }

    async fn run_bridge(&self, _cwd: &str, request: Value) -> Result<Value, String> {
        crate::lyra::run_oneshot(&self.native_http(), &request, None).await
    }

    /// 原生会话控制在同进程 tokio 任务中执行，事件/控制行走 mpsc 通道。
    async fn run_prompt_inprocess(
        &self,
        thread_id: &str,
        mut request: Value,
        run_epoch: u64,
    ) -> Result<(), String> {
        let context_tools = {
            let state = self.app.state::<AppState>();
            let enabled = state.settings.lock().unwrap().context_tools_enabled();
            enabled
        };
        // Lyra 分身 的 Stage 只用于展示，不经主轮次的短生命周期事件通道。
        request["novaThreadId"] = json!(thread_id);
        let bot_work = request["botWork"] == true;
        let session = crate::lyra::spawn_prompt(
            None,
            request,
            context_tools,
            None,
            Some(self.app.clone()),
        );
        let abort = session.task.abort_handle();
        self.running_children.lock().unwrap().insert(
            thread_id.to_string(),
            RunningBridge {
                control: session.control.clone(),
                registration: run_epoch,
                abort: abort.clone(),
            },
        );
        let crate::lyra::InProcessSession { events, task, .. } = session;
        let mut source = events;
        let event_result = self
            .read_events(thread_id, run_epoch, bot_work, &mut source)
            .await;
        // 仅当注册项仍属于本回合时才移除（新回合可能已重新注册）。
        {
            let mut running = self.running_children.lock().unwrap();
            if running
                .get(thread_id)
                .is_some_and(|bridge| bridge.identity() == run_epoch)
            {
                running.remove(thread_id);
            }
        }
        let result = event_result.map(|_| ());
        // 错误均已作为 {ok:false} 事件流出；这里只打捞 panic 信息，interrupt 的 abort 属正常。
        match tokio::time::timeout(std::time::Duration::from_secs(5), task).await {
            Ok(Err(join_error)) if join_error.is_panic() => Err(format!(
                "{}；原生任务 panic：{join_error}",
                result
                    .err()
                    .unwrap_or_else(|| "原生任务异常结束".to_string())
            )),
            Err(_) => {
                abort.abort();
                result
            }
            _ => result,
        }
    }

    async fn read_events(
        &self,
        thread_id: &str,
        run_epoch: u64,
        bot_work: bool,
        source: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Result<ReadEventsOutcome, String> {
        let mut item_ids = HashMap::new();
        while let Some(line) = source.recv().await {
            let event: Value = serde_json::from_str(&line).map_err(|e| {
                format!("解析 Lyra 事件失败：{e}；输出：{line}")
            })?;
            if event.get("ok").and_then(Value::as_bool) == Some(false) {
                return Err(event["error"]
                    .as_str()
                    .unwrap_or("Lyra 任务执行失败")
                    .into());
            }
            let event_type = event.get("type").and_then(Value::as_str);
            // 静默换轮期间仍接收 session id，确保新轮能够续接原上下文。
            if event_type == Some("ready") {
                if let Some(session_id) = event.get("sessionId").and_then(Value::as_str) {
                    self.save_session_id(thread_id, session_id);
                }
            }
            if !self.is_current_run(thread_id, run_epoch) {
                return Ok(ReadEventsOutcome::Superseded);
            }
            match event_type {
                Some("ready") => {}
                Some("executor_model") if bot_work => {
                    let state = self.app.state::<AppState>();
                    if let Some(item) = event["model"].as_str().and_then(|m| crate::personal_bot::confirm(&state, thread_id, m)) {
                        let _ = self.emit_update(thread_id, &item);
                    }
                }
                Some("executor_model") => {}
                Some("timing") => {
                    let phase = event
                        .get("phase")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let elapsed_ms = event.get("elapsedMs").and_then(Value::as_u64).unwrap_or(0);
                    let cancelled_runs = event
                        .get("cancelledRuns")
                        .and_then(Value::as_u64)
                        .map(|count| format!(" cancelled_runs={count}"))
                        .unwrap_or_default();
                    let _ = self.app.emit(
                        EV_LOG,
                        format!("[Lyra][timing] {phase} {elapsed_ms}ms{cancelled_runs}"),
                    );
                    // provider 出错后 turn 会退避重试（每次可能等满 180s），只写日志时界面像卡死。
                    if phase == "provider_retry" {
                        let error = event.get("error").and_then(Value::as_str).unwrap_or("未知错误");
                        self.push_system(
                            thread_id,
                            format!("Lyra 请求出错，正在自动重试：{error}"),
                            "warn",
                        );
                    }
                }
                Some("item") => self.apply_item(thread_id, &event["item"], &mut item_ids),
                Some("working_directory_changed") => {
                    if let Some(cwd) = event.get("cwd").and_then(Value::as_str) {
                        self.change_working_directory(thread_id, cwd);
                    }
                }
                Some("plan") => self.apply_plan(thread_id, &event["plan"]),
                Some("permission") => self.emit_permission(thread_id, &event["permission"]),
                Some("permission_resolved") => {
                    if let Some(id) = event["id"].as_str() {
                        self.clear_permission(thread_id, id);
                    }
                }
                Some("usage") => self.publish_usage(thread_id, &event["usage"]),
                Some("done") => {
                    let usage = event.get("usage").cloned();
                    if let Some(pending) = event.get("pendingConfirmation").filter(|v| v.is_object()) {
                        self.pending_confirmations
                            .lock()
                            .unwrap()
                            .insert(thread_id.to_string(), pending.clone());
                    }
                    let stop_reason = if event.get("cancelled").and_then(Value::as_bool) == Some(true) {
                        "cancelled"
                    } else if event.get("pendingConfirmation").is_some_and(Value::is_object) {
                        "needs_confirmation"
                    } else if event["botHandoff"] == true {
                        "bot_handoff"
                    } else if event["botQuickAnswer"] == true {
                        "bot_quick_answer"
                    } else {
                        "end_turn"
                    };
                    self.finish_turn_if_current(thread_id, run_epoch, stop_reason, usage);
                    return Ok(ReadEventsOutcome::Completed);
                }
                _ => {}
            }
        }
        Err("Lyra 事件通道意外关闭".into())
    }

    fn change_working_directory(&self, thread_id: &str, cwd: &str) {
        let path = std::path::PathBuf::from(cwd);
        let canonical = dunce::canonicalize(&path).unwrap_or(path);
        if !canonical.is_dir() {
            return;
        }
        let cwd = display_working_directory(&canonical);
        let state = self.app.state::<AppState>();
        {
            let mut store = state.store.lock().unwrap();
            if let Some(thread) = store.get_mut(thread_id) {
                thread.cwd = cwd.clone();
            }
            store.save_thread_meta(thread_id);
        }
        // touch 同时覆盖“已有则切换到最前、没有则创建”，并持久化 projects.json。
        state.projects.lock().unwrap().touch(&cwd);
        let _ = self.app.emit("projects:changed", json!({}));
        let _ = self.app.emit(
            "thread:cwd-changed",
            json!({ "threadId": thread_id, "cwd": cwd }),
        );
        let _ = self.app.emit(EV_THREADS, json!({}));
    }

    fn save_session_id(&self, thread_id: &str, session_id: &str) {
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(thread_id) {
            thread.acp_session_id = Some(session_id.to_string());
        }
        store.save_thread_meta(thread_id);
    }

    pub(crate) fn apply_item(&self, thread_id: &str, value: &Value, ids: &mut HashMap<(String, Option<u64>), u64>) {
        let Some(item_key) = event_item_key(value) else {
            return;
        };
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        let Some(thread) = store.get_mut(thread_id) else {
            return;
        };
        let existing = ids.get(&item_key).copied();
        let id = existing.unwrap_or_else(|| thread.next_item_id());
        // Share the existing item lookup between snapshot validation and
        // replacement, rather than rescanning the transcript on each delta.
        let existing_index = existing.and_then(|old_id| {
            if thread.items.last().is_some_and(|row| row.id() == old_id) {
                thread.items.len().checked_sub(1)
            } else { thread.items.iter().position(|row| row.id() == old_id) }
        });
        let item = match value.get("type").and_then(Value::as_str) {
            Some("agent_message") => {
                value.get("text").and_then(Value::as_str).and_then(|text| {
                    let previous = existing_index.and_then(|i| thread.items.get(i));
                    assistant_snapshot(id, text, value, previous)
                })
            }
            Some("reasoning") => {
                value
                    .get("text")
                    .and_then(Value::as_str)
                    // 签名或空增量不代表可展示的思考；也不能清空已有摘要。
                    .filter(|text| !text.trim().is_empty())
                    .map(|text| Item::Thought {
                        id,
                        text: text.into(),
                        ts: now_ms(),
                    })
            }
            Some("error" | "system") => {
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|text| Item::System {
                        id,
                        text: text.into(),
                        level: if value["type"] == "error" {
                            "error".into()
                        } else {
                            value.get("level").and_then(Value::as_str).filter(|level| !level.is_empty()).unwrap_or("info").into()
                        },
                        ts: now_ms(),
                    })
            }
            Some(_) => Some(Item::Tool {
                id,
                ts: now_ms(),
                call: map_tool_call(value),
            }),
            None => None,
        };
        let Some(item) = item else {
            return;
        };
        let mut update = Some(json!({ "t": "upsert", "item": item }));
        let mut first=thread.items.len();
        if existing.is_some() {
            if let Some(index)=existing_index{
                first=index;
                let slot=&mut thread.items[index];
                let mut item = item;
                if let (Item::Tool { ts: started_at, call: previous, .. }, Item::Tool { ts, call, .. }) =
                    (&*slot, &mut item)
                {
                    // A delayed progress snapshot must not erase a terminal
                    // receipt, or turn a known failure into a success.
                    if stale_tool_snapshot(previous, call, item_key.1.is_some()) { return; }
                    *ts = *started_at;
                    if matches!(call.status.as_str(), "completed" | "failed") {
                        set_tool_duration(call, now_ms().saturating_sub(*started_at) as u64);
                    }
                }
                update = match text_snapshot_change(slot, &item) {
                    TextSnapshotChange::Delta(delta) => {
                        Some(json!({ "t": "delta", "itemId": id, "text": delta }))
                    }
                    TextSnapshotChange::Unchanged => None,
                    TextSnapshotChange::Replace => Some(json!({ "t": "upsert", "item": item })),
                };
                *slot = item.clone();
            }
        } else {
            ids.insert(item_key, id);
            thread.items.push(item.clone());
        }
        thread.updated_at = now_ms();
        if let Some(op) = update {
            let _ = self.emit_op(thread_id, op);
        }
        store.save_thread_from(thread_id,first);
    }

    fn apply_plan(&self, thread_id: &str, plan: &Value) {
        let Some(entries) = plan.as_array() else {
            return;
        };
        let plan = Value::Array(entries.clone());
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        let Some(thread) = store.get_mut(thread_id) else {
            return;
        };
        thread.plan = Some(plan.clone());
        thread.updated_at = now_ms();
        let _ = self.emit_op(thread_id, json!({ "t": "plan", "plan": plan }));
        store.save_thread_meta(thread_id);
    }

    fn emit_permission(&self, thread_id: &str, permission: &Value) {
        let Some(request_id) = permission.get("id").and_then(Value::as_str) else {
            return;
        };
        // Provider tool IDs may repeat across turns. A stale click must never
        // resolve a later tool with the same provider ID.
        let request_key = format!("lyr-perm-{thread_id}-{}", uuid::Uuid::new_v4());
        let one_shot = permission["metadata"]["interleavedOneShot"] == true;
        self.pending_permissions.lock().unwrap().insert(
            request_key.clone(),
            (thread_id.to_string(), request_id.to_string(), one_shot),
        );
        let once = json!({ "optionId": "once", "name": "允许一次", "kind": "allow_once" });
        let reject = json!({ "optionId": "reject", "name": "拒绝", "kind": "reject_once" });
        let options = if one_shot {
            vec![once, reject]
        } else {
            vec![once, json!({ "optionId": "session", "name": "本会话信任", "kind": "allow_always" }), reject]
        };
        let _ = self.app.emit(crate::acp::EV_PERMISSION, json!({
            "threadId": thread_id,
            "agentKind": "lyra",
            "requestKey": request_key,
            "toolCall": {
                "title": permission.get("permission").and_then(Value::as_str).unwrap_or("工具调用"),
                "kind": "other",
                "rawInput": permission.get("metadata").cloned().unwrap_or(Value::Null)
            },
            "options": options
        }));
    }

    fn clear_permission(&self, thread_id: &str, request_id: &str) {
        let mut removed = Vec::new();
        self.pending_permissions.lock().unwrap().retain(|key, (owner, id, _)| {
            let matched = owner == thread_id && id == request_id;
            if matched { removed.push(key.clone()); }
            !matched
        });
        for key in removed {
            let _ = self.app.emit(crate::acp::EV_PERMISSION_RESOLVED, json!({ "requestKey": key }));
        }
    }

    pub async fn respond_permission(
        &self,
        request_key: &str,
        option_id: &str,
    ) -> Result<(), String> {
        let (thread_id, request_id, one_shot) = self
            .pending_permissions
            .lock()
            .unwrap()
            .remove(request_key)
            .ok_or("该权限请求已失效")?;
        let control = self
            .running_children
            .lock()
            .unwrap()
            .get(&thread_id)
            .map(|bridge| bridge.control.clone())
            .ok_or("Lyra 会话已结束")?;
        let reply = match option_id {
            "once" => "once",
            "allow_once" if !one_shot => "once",
            "session" | "allow_always" if !one_shot => "session",
            _ => "reject",
        };
        write_control(&control, &json!({ "action": "permission", "requestId": request_id, "reply": reply })).await?;
        let _ = self.app.emit(
            crate::acp::EV_PERMISSION_RESOLVED,
            json!({ "requestKey": request_key }),
        );
        Ok(())
    }

    pub(crate) fn push_system(&self, thread_id: &str, text: String, level: &str) {
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(thread_id) {
            let first=thread.items.len();
            let item=thread.push_system(text,level);
            let _=self.emit_update(thread_id,&item);
            store.save_thread_from(thread_id,first);
        }
    }

    pub(crate) fn set_running(&self, thread_id: &str, running: bool, stop_reason: Option<&str>) {
        self.app
            .state::<AppState>()
            .sleep_inhibitor
            .set_running(thread_id, running);
        if running {
            self.running.lock().unwrap().insert(thread_id.into());
            self.turn_started
                .lock()
                .unwrap()
                .entry(thread_id.into())
                .or_insert_with(Instant::now);
        } else {
            self.running.lock().unwrap().remove(thread_id);
            let mut expired = Vec::new();
            self.pending_permissions.lock().unwrap().retain(|key, (owner, _, _)| {
                if owner == thread_id { expired.push(key.clone()); }
                owner != thread_id
            });
            for key in expired {
                let _ = self.app.emit(crate::acp::EV_PERMISSION_RESOLVED, json!({ "requestKey": key }));
            }
        }
        let _ = self.app.emit(
            EV_TURN,
            json!({ "threadId": thread_id, "running": running, "stopReason": stop_reason }),
        );
        let is_bot_brain = self
            .app
            .state::<AppState>()
            .store
            .lock()
            .unwrap()
            .get(thread_id)
            .is_some_and(|t| t.bot_brain);
        if !is_bot_brain {
            let _ = self.app.emit(EV_THREADS, json!({}));
        }
    }

    pub(crate) fn publish_usage(&self, thread_id: &str, raw: &Value) {
        if let Some(usage) = normalize_usage(Some(raw)) {
            self.turn_usage.lock().unwrap().insert(thread_id.into(), usage.clone());
            let _ = self.emit_op(thread_id, json!({ "t": "usage", "usage": usage }));
        }
    }

    pub(crate) fn finish_turn(&self, thread_id: &str, stop_reason: &str, usage: Option<Value>) {
        if !self.is_running(thread_id) {
            return;
        }
        self.run_epochs.lock().unwrap().remove(thread_id);
        let duration = self
            .turn_started
            .lock()
            .unwrap()
            .remove(thread_id)
            .map(|started| started.elapsed().as_millis() as u64)
            .unwrap_or(0);
        let last_report = self.turn_usage.lock().unwrap().remove(thread_id);
        let usage = normalize_usage(usage.as_ref()).or(last_report);
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap();
        if let Some(thread) = store.get_mut(thread_id) {
            let mut first=thread.items.len();
            for (idx,item) in complete_pending_tools(thread){
                first=first.min(idx);
                let _=self.emit_update(thread_id,&item);
            }
            let item=thread.push_turn(duration,usage.as_ref(),stop_reason,true);
            let _=self.emit_update(thread_id,&item);
            state.usage.lock().unwrap().account(thread);
            store.save_thread_from(thread_id,first);
        }
        drop(store);
        state.usage.lock().unwrap().flush();
        self.set_running(thread_id, false, Some(stop_reason));
    }

    fn is_current_run(&self, thread_id: &str, run_epoch: u64) -> bool {
        self.run_epochs
            .lock()
            .unwrap()
            .get(thread_id)
            .is_some_and(|current| *current == run_epoch)
    }

    fn finish_turn_if_current(
        &self,
        thread_id: &str,
        run_epoch: u64,
        stop_reason: &str,
        usage: Option<Value>,
    ) {
        if self.is_current_run(thread_id, run_epoch) {
            self.finish_turn(thread_id, stop_reason, usage);
        }
    }

    pub(crate) fn emit_update(&self, thread_id: &str, item: &Item) -> Result<(), tauri::Error> {
        self.emit_op(thread_id, json!({ "t": "upsert", "item": item }))
    }

    fn emit_op(&self, thread_id: &str, op: Value) -> Result<(), tauri::Error> {
        // 序号先于门控自增：被挡下的增量也占号，恢复推流时前端能看出跳号并补一次快照。
        let seq = {
            let mut seqs = self.stream_seq.lock().unwrap();
            let next = seqs.entry(thread_id.to_string()).or_insert(0);
            *next += 1;
            *next
        };
        // 后台不推高频文本和工具增量。请求结算与 Turn 每次只发小量数据，切回时无需等下一次请求。
        let always = matches!(op["t"].as_str(), Some("plan" | "usage")) || op["item"]["type"] == "turn";
        if !always {
            let state = self.app.state::<AppState>();
            if !state.is_thread_visible(thread_id) {
                return Ok(());
            }
        }
        self.app.emit(
            EV_UPDATE,
            json!({ "threadId": thread_id, "seq": seq, "op": op }),
        )
    }
}

impl Drop for LyraRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn normalize_usage(usage: Option<&Value>) -> Option<Value> {
    let usage = usage?;
    let input = usage.get("input")?.as_u64()?;
    let output = usage.get("output")?.as_u64()?;
    let cache_read = usage.get("cacheRead").and_then(Value::as_u64);
    let cache_write = usage.get("cacheWrite").and_then(Value::as_u64);
    let input = input.saturating_add(cache_read.unwrap_or(0).saturating_add(cache_write.unwrap_or(0)));
    let mut normalized = json!({
        "inputTokens": input,
        "outputTokens": output,
        "totalTokens": input.saturating_add(output),
    });
    if let Some(value) = cache_read { normalized["cacheReadTokens"] = value.into(); }
    if let Some(value) = cache_write { normalized["cacheWriteTokens"] = value.into(); }
    if let Some(value) = usage.get("contextTokens").and_then(Value::as_u64) {
        normalized["contextTokens"] = value.into();
    }
    // 记忆消息与完整固定前缀的估算归属只用于用量分解；没有前缀的轮次不写这些字段。
    for key in ["memoryTokens", "memoryCacheRead", "memoryPrefixTokens", "memoryPrefixCacheRead"] {
        if let Some(value) = usage.get(key).and_then(Value::as_u64).filter(|value| *value > 0) {
            normalized[key] = value.into();
        }
    }
    for key in ["outputTokensPerSec", "costUsd"] {
        if let Some(value) = usage.get(key).and_then(Value::as_f64).filter(|value| value.is_finite() && *value >= 0.0) {
            normalized[key] = value.into();
        }
    }
    for key in ["unpricedTokens", "unknownRequests"] {
        if let Some(value) = usage.get(key).and_then(Value::as_u64) { normalized[key] = value.into(); }
    }
    Some(normalized)
}

// This key lives only in the current bridge event stream. Persisted UI rows
// retain their normal local numeric ID and original provider toolCallId.
fn event_item_key(value: &Value) -> Option<(String, Option<u64>)> {
    let id = value.get("id")?.as_str()?.to_owned();
    Some((id, value.get("toolInvocation").and_then(Value::as_u64)))
}

fn stale_tool_snapshot(previous: &ToolCall, next: &ToolCall, exact_invocation: bool) -> bool {
    let terminal = matches!(previous.status.as_str(), "completed" | "failed");
    previous.tool_call_id == next.tool_call_id
        && ((terminal && (matches!(next.status.as_str(), "pending" | "in_progress")
            // The host emitted just one terminal result for this exact
            // invocation. Replaying it cannot change content or duration.
            || exact_invocation && matches!(next.status.as_str(), "completed" | "failed")))
            || (previous.status == "failed" && next.status == "completed"))
}

// The bridge's `completed` is a lifecycle event, not proof of success. Keep
// explicit failure metadata alongside the existing display text and payload,
// without inferring failure from arbitrary prose or tool-specific JSON.
fn preserve_failure_details(value: &Value, output: Option<Value>) -> Option<Value> {
    if value.get("isError").and_then(Value::as_bool) != Some(true)
        && value.get("status").and_then(Value::as_str) != Some("failed")
    {
        return output;
    }
    let details = value.get("details").or_else(|| value.pointer("/result/details"))
        .filter(|details| !details.is_null());
    // Command results already use details directly when there is no result.
    // Do not duplicate that payload in the same receipt.
    let details = details.filter(|details| output.as_ref() != Some(*details));
    let mut meta = match output {
        Some(Value::Object(object)) => object,
        Some(raw) => serde_json::Map::from_iter([("result".into(), raw)]),
        None => serde_json::Map::new(),
    };
    if let Some(details) = details {
        meta.insert("details".into(), details.clone());
    }
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        meta.entry("error".to_owned()).or_insert_with(|| error.clone());
    }
    meta.insert("isError".into(), json!(true));
    Some(Value::Object(meta))
}

fn map_tool_call(value: &Value) -> ToolCall {
    let item_type = value.get("type").and_then(Value::as_str).unwrap_or("tool");
    let status = if value.get("isError").and_then(Value::as_bool) == Some(true) {
        "failed"
    } else {
        value.get("status").and_then(Value::as_str).unwrap_or("completed")
    }.to_string();
    let arguments = value.get("arguments").cloned();
    let result = value.get("result").or_else(|| value.get("error")).cloned();
    if item_type == "command_execution" {
        let command = value
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("bash");
        let output = value
            .get("aggregated_output")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return ToolCall {
            tool_call_id: value["id"].as_str().unwrap_or("tool").into(),
            parallel: value["parallel"] == true,
            title: command.into(),
            kind: "execute".into(),
            status,
            content: text_content(output),
            locations: Vec::new(),
            raw_input: arguments.or_else(|| Some(json!({ "command": command }))),
            raw_output: preserve_failure_details(value, result.or_else(|| value.get("details").cloned())),
        };
    }
    if item_type == "file_change" {
        let changes = value
            .get("changes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let locations = changes
            .iter()
            .filter_map(|change| change.get("path").and_then(Value::as_str))
            .map(|path| json!({ "path": path }))
            .collect();
        let title = if changes.len() == 1 {
            format!("修改 {}", changes[0]["path"].as_str().unwrap_or("文件"))
        } else {
            format!("修改 {} 个文件", changes.len())
        };
        return ToolCall {
            tool_call_id: value["id"].as_str().unwrap_or("tool").into(),
            parallel: value["parallel"] == true,
            title,
            kind: "edit".into(),
            status,
            content: Vec::new(),
            locations,
            raw_input: arguments,
            raw_output: preserve_failure_details(value, result),
        };
    }
    let server = value
        .get("server")
        .and_then(Value::as_str)
        .unwrap_or("Lyra");
    let tool = value.get("tool").and_then(Value::as_str).unwrap_or("tool");
    let detail = tool_detail(tool, value.get("arguments"));
    let is_visual = crate::browser::tools::is_tool(tool) || crate::jianlai_tools::is_tool(tool);
    let output = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| value.get("result").and_then(result_text));
    let (ui_content, ui_raw_output) = if is_visual {
        slim_visual_tool_payload(output.as_deref(), result)
    } else {
        (
            output.map(|output| text_content(&output)).unwrap_or_default(),
            result,
        )
    };
    ToolCall {
        tool_call_id: value["id"].as_str().unwrap_or("tool").into(),
        parallel: value["parallel"] == true,
        title: format!(
            "{server} / {tool}{}",
            detail
                .map(|detail| format!(" · {detail}"))
                .unwrap_or_default()
        ),
        kind: match tool {
            "bash" | "shell" => "execute",
            "delegate_work" => "bot_dispatch",
            "query_history" => "bot_history",
            "read_session" => "bot_read_session",
            "ask_user" => "bot_ask",
            "nova_control" => "nova_control",
            "read" | "load_skill" | "file_info" | "list_directory" | "git_head" => "read",
            "edit" | "write" => "edit",
            "grep" | "find" | "ls" | "glob" => "search",
            _ => "other",
        }
        .into(),
        status,
        content: ui_content,
        locations: argument_paths(value.get("arguments")),
        raw_input: arguments,
        raw_output: preserve_failure_details(value, ui_raw_output),
    }
}

/// Prevent visual tool results (up to 32KB JSON) from being sent twice into `EV_UPDATE`
/// (`content` AND `raw_output`). Preserves structured telemetry fields (`url`, `activeWindow`,
/// `foreground`, `images`, `imagePath`, `status`, `ok`, `snapshotId`, `delta`, `windowId`, `error`)
/// in `raw_output` and caps UI preview text in `content` to <= 2048 bytes.
fn slim_visual_tool_payload(output: Option<&str>, result: Option<Value>) -> (Vec<Value>, Option<Value>) {
    const UI_PREVIEW_MAX_BYTES: usize = 2048;
    const TELEMETRY_KEYS: &[&str] = &[
        "status",
        "ok",
        "url",
        "title",
        "activeWindow",
        "foreground",
        "windowId",
        "tab",
        "tabTag",
        "snapshotId",
        "images",
        "imagePath",
        "unchanged",
        "delta",
        "completed",
        "completedActions",
        "archivedToolOutput",
        "originalBytes",
        "error",
    ];
    let mut meta = serde_json::Map::new();
    if let Some(res) = result.as_ref() {
        if let Some(details) = res.get("details").and_then(Value::as_object) {
            for (k, v) in details {
                if TELEMETRY_KEYS.contains(&k.as_str()) {
                    meta.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(obj) = res.as_object() {
            for key in TELEMETRY_KEYS {
                if !meta.contains_key(*key) {
                    if let Some(v) = obj.get(*key) {
                        meta.insert((*key).into(), v.clone());
                    }
                }
            }
        }
    }
    if let Some(text) = output {
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            if let Some(obj) = parsed.as_object() {
                for key in TELEMETRY_KEYS {
                    if !meta.contains_key(*key) {
                        if let Some(v) = obj.get(*key) {
                            meta.insert((*key).into(), v.clone());
                        }
                    }
                }
            }
        }
    }
    let content = output
        .map(|text| {
            if text.len() <= UI_PREVIEW_MAX_BYTES {
                text_content(text)
            } else {
                let mut end = UI_PREVIEW_MAX_BYTES;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                text_content(&format!("{}…[UI 预览已截断，共 {} 字节]", &text[..end], text.len()))
            }
        })
        .unwrap_or_default();
    let raw_output = if meta.is_empty() {
        None
    } else {
        Some(Value::Object(meta))
    };
    (content, raw_output)
}

fn tool_detail(tool: &str, arguments: Option<&Value>) -> Option<String> {
    let arguments = arguments?;
    let value = match tool {
        "ctf_flow" => arguments
            .get("notes")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{} 步", arguments["steps"].as_array().map_or(0, Vec::len))),
        "read" | "edit" | "write" | "ls" => arguments.get("path")?.as_str()?.to_string(),
        "grep" | "find" => arguments.get("pattern")?.as_str()?.to_string(),
        "load_skill" => arguments.get("name")?.as_str()?.to_string(),
        "browser_tabs" => {
            let action = arguments.get("action").and_then(Value::as_str).unwrap_or("list");
            let extra = arguments
                .get("url")
                .or_else(|| arguments.get("query"))
                .or_else(|| arguments.get("tab"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            match extra {
                Some(e) => format!("{action} {e}"),
                None => action.to_string(),
            }
        }
        "browser_view" => arguments
            .get("query")
            .or_else(|| arguments.get("tab"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                if arguments.get("screenshot") == Some(&json!(false)) {
                    "DOM only".into()
                } else {
                    "viewport".into()
                }
            }),
        "browser_act" => arguments
            .get("notes")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let ops: Vec<&str> = arguments
                    .get("steps")
                    .and_then(Value::as_array)?
                    .iter()
                    .filter_map(|s| s.get("op").and_then(Value::as_str))
                    .collect();
                (!ops.is_empty()).then(|| ops.join(" → "))
            })?,
        "browser_eval" => arguments
            .get("code")
            .and_then(Value::as_str)?
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_string(),
        "browser_debug" => arguments.get("kind")?.as_str()?.to_string(),
        "browser_experience" | "jianlai_experience" => {
            let action = arguments.get("action").and_then(Value::as_str).unwrap_or("search");
            let scope = arguments.get("scope").and_then(Value::as_str).unwrap_or_default();
            if scope.is_empty() { action.to_string() } else { format!("{action} {scope}") }
        }
        "list_windows" => {
            if let Some(pid) = arguments.get("pid").and_then(Value::as_u64) {
                format!("pid={pid}")
            } else {
                "all".into()
            }
        }
        "get_window_state" => {
            let pid = arguments.get("pid").and_then(Value::as_u64);
            let wid = arguments.get("window_id").and_then(Value::as_u64);
            let q = arguments.get("query").and_then(Value::as_str).filter(|s| !s.is_empty());
            match (pid, wid, q) {
                (Some(p), Some(w), Some(q)) => format!("pid={p} #{w} query={q}"),
                (Some(p), Some(w), None) => format!("pid={p} #{w}"),
                (_, _, Some(q)) => format!("query={q}"),
                _ => "window".into(),
            }
        }
        "run_steps" => arguments
            .get("notes")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let ops: Vec<&str> = arguments
                    .get("steps")
                    .and_then(Value::as_array)?
                    .iter()
                    .filter_map(|s| s.get("tool").and_then(Value::as_str))
                    .collect();
                (!ops.is_empty()).then(|| ops.join(" → "))
            })?,
        "run_script" => arguments
            .get("script")
            .and_then(Value::as_str)?
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .to_string(),
        "cua_driver" => arguments.get("tool")?.as_str()?.to_string(),
        _ => return None,
    };
    Some(value.chars().take(160).collect())
}

fn argument_paths(arguments: Option<&Value>) -> Vec<Value> {
    let Some(arguments) = arguments else {
        return Vec::new();
    };
    if let Some(path) = arguments.get("path").and_then(Value::as_str) {
        return vec![json!({ "path": path })];
    }
    arguments
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|path| {
            path.as_str()
                .or_else(|| path.get("path").and_then(Value::as_str))
                .map(|path| json!({ "path": path }))
        })
        .collect()
}

fn result_text(result: &Value) -> Option<String> {
    let text = result
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn text_content(text: &str) -> Vec<Value> {
    if text.trim().is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "content", "content": { "type": "text", "text": text } })]
    }
}

pub(crate) fn prompt_parts(text: &str, images: &[PromptImage]) -> Vec<Value> {
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    for image in images {
        if image.mime_type.starts_with("image/") {
            if let Some(data) = &image.data {
                parts.push(json!({
                    "type": "image_data", "name": image.name, "mime": image.mime_type, "data": data
                }));
                continue;
            }
        } else if let Some(part) = super::attachments::capture(image) {
            parts.push(part);
            continue;
        } else if let Some(path) = save_attachment_to_temp(image) {
            parts.push(json!({ "type": "local_image", "path": path }));
            continue;
        }
        if let Some(uri) = &image.uri {
            let path = file_uri_to_local_path(uri).unwrap_or_else(|| uri.clone());
            parts.push(json!({ "type": "local_image", "path": path }));
        } else {
            parts.push(json!({"type":"text","text":format!(
                "Attachment unavailable: {} (original data or local file URI missing; reattach before using its contents).", image.name)}));
        }
    }
    parts
}

async fn write_control(
    control: &tokio::sync::mpsc::UnboundedSender<String>,
    line: &Value,
) -> Result<(), String> {
    control
        .send(line.to_string())
        .map_err(|_| "会话控制通道已关闭".to_string())
}

pub(crate) fn display_working_directory(path: &std::path::Path) -> String {
    let value = path.to_string_lossy();
    if let Some(rest) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = value.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        value.into_owned()
    }
}

fn normalize_title(output: &str, fallback: &str) -> String {
    let title = output
        .trim()
        .trim_matches(['"', '\'', '`'])
        .trim_end_matches(['。', '.', '！', '!', '？', '?'])
        .trim();
    if title.is_empty() {
        fallback.to_string()
    } else {
        title.chars().take(60).collect()
    }
}

fn derive_title(text: &str, has_images: bool) -> String {
    let title: String = text
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(40)
        .collect();
    if !title.is_empty() {
        title
    } else if has_images {
        "[图片]".into()
    } else {
        "新会话".into()
    }
}

fn set_tool_duration(call: &mut ToolCall, duration_ms: u64) {
    let output = call.raw_output.get_or_insert_with(|| json!({}));
    if let Some(object) = output.as_object_mut() {
        object.insert("durationMs".into(), json!(duration_ms));
    }
}

fn complete_pending_tools(thread: &mut crate::threads::Thread) -> Vec<(usize,Item)> {
    let mut changed = Vec::new();
    let finished_at = now_ms();
    for (idx,item) in thread.items.iter_mut().enumerate() {
        let Item::Tool { ts, call, .. } = item else {
            continue;
        };
        if call.status == "pending" || call.status == "in_progress" {
            call.status = "completed".to_string();
            set_tool_duration(call, finished_at.saturating_sub(*ts) as u64);
            changed.push((idx,item.clone()));
        }
    }
    changed
}

#[derive(Debug, PartialEq, Eq)]
enum TextSnapshotChange<'a> {
    Delta(&'a str),
    Unchanged,
    Replace,
}

/// Lyra 事件流输出累计文本快照。把纯追加部分转换成前端 delta，
/// 同文快照不重复刷新；若服务端改写了既有文本，则回退到整条 upsert。
// A typed presentation event is NOT a new text snapshot. It must never
// create a row, replace an expanding stream, or rewrite an existing timestamp.
pub(crate) fn assistant_snapshot(id: u64, text: &str, value: &Value, previous: Option<&Item>) -> Option<Item> {
    if let Some(meta) = value.get("printedTool") {
        let marker=serde_json::from_value::<PrintedToolPresentation>(meta.clone()).ok()?;
        if !marker.matches_source(text){return None;}
        let atomic=marker.version==2&&value["protocolTextVerified"]==true;
        // Only the typed local provider boundary may publish a leading
        // envelope atomically. The old suffix event may never create a row.
        if marker.version==2&&!atomic{return None;}
        if atomic&&previous.is_none(){
            return Some(Item::Assistant{id,text:text.into(),ts:now_ms(),printed_tool:Some(marker)});
        }
        let Item::Assistant { id: old_id, text: old_text, ts, printed_tool } = previous? else {
            return None;
        };
        if *old_id!=id{return None;}
        if atomic&&value["protocolTextReplacesVisible"]==true&&printed_tool.is_none(){
            // The host already streamed a natural suffix, and the exact
            // canonical wrapper has now been attested. No unrelated or
            // expanding plain row can be overwritten.
            if marker.visible_suffix(text)==Some(old_text.as_str()){
                return Some(Item::Assistant{id,text:text.into(),ts:*ts,printed_tool:Some(marker)});
            }
            return None;
        }
        if old_text.as_str()!=text{return None;}
        // Repeat is idempotent. Only an exact v2 false->true recovery flag
        // upgrade is allowed; neither raw source nor timestamp can change.
        if let Some(first) = printed_tool {
            if first==&marker{return previous.cloned();}
            if atomic&&first.version==2&&!first.recovery_requested&&marker.recovery_requested{
                let mut upgraded=first.clone();upgraded.recovery_requested=true;
                if upgraded==marker{return Some(Item::Assistant{id,text:old_text.clone(),ts:*ts,printed_tool:Some(marker)});}
            }
            return None;
        }
        if atomic{return None;} // v2 cannot overwrite a prior unmarked row
        return Some(Item::Assistant { id, text: old_text.clone(), ts: *ts, printed_tool: Some(marker) });
    }
    if let Some(Item::Assistant { id: old_id, text: old_text, printed_tool: Some(marker), .. }) = previous {
        if *old_id == id && old_text.as_str() == text && marker.matches_source(text) {
            // Identical ordinary snapshots must not erase a verified marker
            // or rewrite its original message timestamp. Real text changes
            // below remain ordinary stream updates without a stale marker.
            return previous.cloned();
        }
    }
    Some(Item::Assistant { id, text: text.into(), ts: now_ms(), printed_tool: None })
}

fn text_snapshot_change<'a>(previous: &Item, next: &'a Item) -> TextSnapshotChange<'a> {
    if let (Item::Assistant { printed_tool: before, .. }, Item::Assistant { printed_tool: after, .. }) = (previous, next) {
        if before != after { return TextSnapshotChange::Replace; }
    }
    let texts = match (previous, next) {
        (Item::Assistant { text: previous, .. }, Item::Assistant { text: next, .. })
        | (Item::Thought { text: previous, .. }, Item::Thought { text: next, .. }) => {
            Some((previous.as_str(), next.as_str()))
        }
        _ => None,
    };
    let Some((previous, next)) = texts else {
        return TextSnapshotChange::Replace;
    };
    if previous == next {
        return TextSnapshotChange::Unchanged;
    }
    next.strip_prefix(previous)
        .map(TextSnapshotChange::Delta)
        .unwrap_or(TextSnapshotChange::Replace)
}

#[cfg(test)]
mod tests {
    use super::{
        assistant_snapshot, complete_pending_tools, derive_title, display_working_directory, normalize_title,
        text_snapshot_change, write_control, TextSnapshotChange,
    };
    use super::{map_tool_call, normalize_usage, prompt_parts};
    use crate::threads::{now_ms, AgentKind, Item, Thread, ToolCall};
    use serde_json::json;

    #[test]
    fn maps_tool_items() {
        let tool = map_tool_call(&json!({
            "id": "call-1", "type": "mcp_tool_call", "server": "Lyra", "tool": "read",
            "arguments": { "path": "src/main.rs" }, "status": "completed", "parallel": true,
            "result": { "content": [{ "type": "text", "text": "ok" }] }
        }));
        assert!(tool.parallel);
        let serialized = serde_json::to_value(&tool).unwrap();
        assert_eq!(serialized["parallel"], true);
        assert!(serde_json::from_value::<ToolCall>(serialized).unwrap().parallel);
        assert_eq!(tool.kind, "read");
        assert!(tool.title.starts_with("Lyra / read"));
        let bash = map_tool_call(&json!({
            "id": "call-2", "type": "command_execution", "status": "completed",
            "command": "ls", "aggregated_output": "a.rs"
        }));
        assert_eq!(bash.kind, "execute");
        assert!(!bash.parallel);
        let legacy = serde_json::to_value(&bash).unwrap();
        assert!(legacy.get("parallel").is_none());
        assert!(!serde_json::from_value::<ToolCall>(legacy).unwrap().parallel);
        assert_eq!(bash.raw_input.as_ref().unwrap()["command"], "ls");
        assert_eq!(bash.content[0]["content"]["text"], "a.rs");
        let background = map_tool_call(&json!({
            "id": "call-bg", "type": "command_execution", "status": "completed",
            "command": "sleep", "aggregated_output": "background", "details": { "jobId": 9 }
        }));
        assert_eq!(background.raw_output.as_ref().unwrap()["jobId"], 9);
        let edit = map_tool_call(&json!({
            "id": "call-3", "type": "file_change", "status": "completed",
            "changes": [{"path": "src/main.rs"}]
        }));
        assert_eq!(edit.kind, "edit");
        assert_eq!(edit.locations, vec![json!({"path": "src/main.rs"})]);

        // Visual tools must NOT duplicate bulky 32KB JSON into both `content` and `raw_output`.
        let big_payload = json!({
            "url": "https://example.com/dashboard",
            "title": "Dashboard",
            "images": [{"imagePath": "/tmp/shot.jpg"}],
            "elements": "x".repeat(20_000),
        });
        let visual = map_tool_call(&json!({
            "id": "call-vis", "type": "mcp_tool_call", "server": "Lyra", "tool": "browser_view",
            "status": "completed",
            "result": {
                "content": [{ "type": "text", "text": big_payload.to_string() }],
                "details": { "url": "https://example.com/dashboard", "images": [{"imagePath": "/tmp/shot.jpg"}] }
            }
        }));
        let content_text = visual.content[0]["content"]["text"].as_str().unwrap();
        assert!(content_text.len() < 2400, "UI preview content must be bounded: {}", content_text.len());
        let raw_out = visual.raw_output.as_ref().unwrap();
        assert!(raw_out.get("content").is_none(), "raw_output must not duplicate raw text content");
        assert_eq!(raw_out["url"], "https://example.com/dashboard");
        assert_eq!(raw_out["images"][0]["imagePath"], "/tmp/shot.jpg");
    }

    #[test]
    fn protocol_envelope_rg_empty_query_keeps_original_failure_receipt() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::sync::{Arc, Mutex};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        let mut sink = turn_event_sink(&emit, "rg-receipt-fixture", &usage);
        let command = "rg --files -uu docs/reference -g '20261211.md'";
        for (code, text) in [(0, "docs/reference/present.md"), (1, "Command exited with code 1"),
                             (2, "rg: docs/reference: path not found\nCommand exited with code 2")] {
            let id = format!("rg-{code}");
            sink(TurnEvent::ToolStart { id: id.clone(), name: "bash".into(), args: json!({"command":command}) });
            sink(TurnEvent::ToolEnd { id, outcome: json!({
                "isError":code != 0, "content":[{"type":"text","text":text}],
                "details":{"exitCode":code,"executionStartedAt":1000,"executionEndedAt":1001}
            }) });
        }
        drop(sink);
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 6);
        for (code, pair) in events.chunks_exact(2).enumerate() {
            let ended = &pair[1]["item"];
            assert_eq!(ended["status"], "completed");
            let call = map_tool_call(ended);
            assert_eq!(call.status, if code == 0 { "completed" } else { "failed" });
            assert_eq!(call.kind, "execute");
            assert_eq!(call.title, command);
            assert_eq!(call.raw_input.as_ref().unwrap()["command"], command);
            let output = call.raw_output.as_ref().unwrap();
            assert_eq!(output["exitCode"], code);
            assert_eq!(output["executionStartedAt"], 1000);
            assert_eq!(output["executionEndedAt"], 1001);
            if code != 0 { assert_eq!(output["isError"], true); }
            if code == 1 {
                assert_eq!(call.content[0]["content"]["text"], "Command exited with code 1");
            }
            let restored: ToolCall = serde_json::from_value(serde_json::to_value(&call).unwrap()).unwrap();
            assert_eq!(restored.raw_output, call.raw_output);
            assert_eq!(restored.status, call.status);
        }
    }

    #[test]
    fn lyra_bridge_error_receipts_are_terminal_failures_not_successes() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::sync::{Arc, Mutex};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        let mut sink = turn_event_sink(&emit, "failure-fixture", &usage);
        // Synthetic mix with the reported 33/29 proportions. No real user
        // files, commands, model calls or external effects are needed.
        for i in 0..33 {
            let id = format!("fixture-{i}");
            let path = format!("{i}.txt");
            let failed = i < 29;
            sink(TurnEvent::ToolStart { id: id.clone(), name: "read".into(), args: json!({"path":path}) });
            sink(TurnEvent::ToolEnd { id: id.clone(), outcome: json!({
                "isError":failed, "content":[{"type":"text","text":if failed { "missing path" } else { "read complete" }}],
                "details":{"reason":if failed { "synthetic missing path" } else { "success" },"fixture":i}
            }) });
            // Deliberately out of order, after completion, not a new invocation.
            sink(TurnEvent::ToolProgress { id: id.clone(), output: "late progress".into() });
            sink(TurnEvent::ToolParallel { ids: vec![id.clone()] });
            sink(TurnEvent::ToolEnd { id, outcome: json!({"isError":false,"content":[]}) });
        }
        drop(sink);
        let items = captured.lock().unwrap();
        assert_eq!(items.len(), 66, "each invocation produces exactly a start and an end");
        let mut calls = Vec::new();
        for (i, pair) in items.chunks_exact(2).enumerate() {
            let started = &pair[0]["item"];
            let ended = &pair[1]["item"];
            assert_eq!(started["status"], "in_progress");
            assert_eq!(ended["status"], "completed", "bridge lifecycle remains unchanged");
            assert_eq!(started["id"], ended["id"]);
            assert_eq!(super::event_item_key(started), super::event_item_key(ended));
            let call = map_tool_call(ended);
            assert_eq!(call.tool_call_id, format!("fixture-{i}"));
            assert_eq!(call.kind, "read");
            assert_eq!(call.status, if i < 29 { "failed" } else { "completed" });
            assert!(super::stale_tool_snapshot(&call, &map_tool_call(started), true));
            assert!(super::stale_tool_snapshot(&call, &map_tool_call(ended), true), "duplicate terminal cannot rewrite duration");
            if i < 29 {
                assert_eq!(call.raw_output.as_ref().unwrap()["isError"], true);
                assert_eq!(call.raw_output.as_ref().unwrap()["details"]["fixture"], i);
                assert!(call.content[0]["content"]["text"].as_str().unwrap().contains("missing path"));
                let mut stale_success = ended.clone();
                stale_success["isError"] = json!(false);
                assert!(super::stale_tool_snapshot(&call, &map_tool_call(&stale_success), true));
            }
            let serialized = serde_json::to_value(&call).unwrap();
            assert_eq!(serialized["toolCallId"], format!("fixture-{i}"));
            assert_eq!(serialized["status"], call.status);
            let restored = serde_json::from_value::<ToolCall>(serialized).unwrap();
            assert_eq!(restored.status, call.status);
            assert_eq!(restored.raw_output, call.raw_output);
            calls.push(call);
        }
        assert_eq!(calls.iter().filter(|call| call.status == "failed").count(), 29);
        assert_eq!(calls.iter().filter(|call| call.status == "completed").count(), 4);
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        for (i, call) in calls.into_iter().enumerate() {
            thread.items.push(Item::Tool { id: i as u64 + 1, ts: now_ms(), call });
        }
        assert!(complete_pending_tools(&mut thread).is_empty(), "turn closure must not rewrite terminal failures");
    }

    #[test]
    fn lyra_explicit_error_projection_keeps_command_edit_visual_metadata() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::sync::{Arc, Mutex};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        let mut sink = turn_event_sink(&emit, "failure-kind-fixture", &usage);
        for (name, args) in [("bash", json!({"command":"synthetic only"})),
            ("edit", json!({"path":"fixture.txt"})), ("browser_view", json!({"screenshot":false}))] {
            sink(TurnEvent::ToolStart { id: name.into(), name: name.into(), args });
            sink(TurnEvent::ToolEnd { id: name.into(), outcome: json!({"isError":true,
                "content":[{"type":"text","text":"synthetic error detail"}],
                "details":{"code":"TEST_ERROR","message":"synthetic explanation"}}) });
        }
        drop(sink);
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 6);
        for (i, pair) in events.chunks_exact(2).enumerate() {
            let call = map_tool_call(&pair[1]["item"]);
            assert_eq!(call.tool_call_id, ["bash", "edit", "browser_view"][i]);
            assert_eq!(call.status, "failed");
            let output = call.raw_output.as_ref().unwrap();
            assert_eq!(output["isError"], true);
            let details = output.get("details").unwrap_or(output);
            assert_eq!(details["code"], "TEST_ERROR");
            assert_eq!(details["message"], "synthetic explanation");
            assert!(call.content.iter().any(|c| c.to_string().contains("synthetic error detail"))
                || output.to_string().contains("synthetic error detail"));
        }
        // No string guessing: a successful reader can legitimately read words
        // like missing path or error, and legacy calls may omit the flag.
        for flag in [None, Some(json!(false))] {
            let mut value = json!({"id":"valid","type":"mcp_tool_call","status":"completed","tool":"read",
                "result":{"content":[{"type":"text","text":"documentation: missing path is an error"}]}});
            if let Some(flag) = flag { value["isError"] = flag; }
            assert_eq!(map_tool_call(&value).status, "completed");
        }
        let explicit_failed = map_tool_call(&json!({"id":"valid","type":"mcp_tool_call","status":"failed","tool":"read"}));
        assert_eq!(explicit_failed.status, "failed");
        let unrelated = map_tool_call(&json!({"id":"next","type":"mcp_tool_call","status":"in_progress","tool":"read"}));
        assert!(!super::stale_tool_snapshot(&explicit_failed, &unrelated, false));
    }

    #[test]
    fn lyra_reused_provider_id_has_distinct_invocations_and_original_receipts() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::{collections::HashMap, sync::{Arc, Mutex}};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        let mut sink = turn_event_sink(&emit, "reused-id-fixture", &usage);
        for (failed, path) in [(true, "first.txt"), (false, "next.txt")] {
            sink(TurnEvent::ToolStart { id:"reused".into(), name:"read".into(), args:json!({"path":path}) });
            sink(TurnEvent::ToolEnd { id:"reused".into(), outcome:json!({"isError":failed,
                "content":[{"type":"text","text":path}], "details":{"path":path}}) });
        }
        drop(sink);
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 4);
        let a_start = &events[0]["item"];
        let a_end = &events[1]["item"];
        let b_start = &events[2]["item"];
        let b_end = &events[3]["item"];
        let key = |value: &serde_json::Value| super::event_item_key(value).unwrap();
        assert_eq!(key(a_start), key(a_end));
        assert_eq!(key(b_start), key(b_end));
        assert_ne!(key(a_end), key(b_end));
        assert_eq!(a_end["id"], b_end["id"]);
        // Use the actual runtime key and terminal-snapshot guard with the
        // original events, including delayed old start/failure snapshots.
        let mut rows: HashMap<_, ToolCall> = HashMap::new();
        for event in [a_start, a_end, b_start, b_end, a_start, a_end] {
            let mapped = map_tool_call(event);
            let k = key(event);
            if rows.get(&k).is_some_and(|prev| super::stale_tool_snapshot(prev, &mapped, k.1.is_some())) { continue; }
            rows.insert(k, mapped);
        }
        assert_eq!(rows.len(), 2);
        let failed = &rows[&key(a_end)];
        let succeeded = &rows[&key(b_end)];
        assert_eq!(failed.tool_call_id, "reused");
        assert_eq!(succeeded.tool_call_id, "reused");
        assert_eq!(failed.status, "failed");
        assert_eq!(succeeded.status, "completed");
        assert_eq!(failed.raw_input.as_ref().unwrap()["path"], "first.txt");
        assert_eq!(succeeded.raw_input.as_ref().unwrap()["path"], "next.txt");
        let old = json!({"id":"reused","type":"mcp_tool_call","tool":"read","status":"completed","isError":true});
        assert_eq!(key(&old), ("reused".into(), None), "old bridge records retain their original identity");
        assert_eq!(map_tool_call(&old).status, "failed");
        // The event key is never serialized into persisted ToolCall rows.
        for call in [failed, succeeded] {
            let persisted = serde_json::to_value(call).unwrap();
            assert_eq!(persisted["toolCallId"], "reused");
            assert!(persisted.get("toolInvocation").is_none());
            let restored: ToolCall = serde_json::from_value(persisted).unwrap();
            assert_eq!(restored.status, call.status);
        }
    }

    #[test]
    fn lyra_reused_stage_emitter_distinguishes_two_native_turn_sinks() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::{collections::HashMap, sync::{Arc, Mutex}};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        // Like a Stage's emitter, this survives two genuine native sinks.
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        for (failed, path) in [(true, "first.txt"), (false, "repair.txt")] {
            let mut sink = turn_event_sink(&emit, "same-stage", &usage);
            sink(TurnEvent::ToolStart { id:"provider-reused".into(), name:"read".into(), args:json!({"path":path}) });
            sink(TurnEvent::ToolEnd { id:"provider-reused".into(), outcome:json!({"isError":failed,
                "content":[{"type":"text","text":path}]}) });
        }
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 4);
        let input = [&events[0]["item"], &events[1]["item"], &events[2]["item"], &events[3]["item"]];
        let key = |v: &serde_json::Value| super::event_item_key(v).unwrap();
        assert_eq!(key(input[0]), key(input[1]));
        assert_eq!(key(input[2]), key(input[3]));
        assert_ne!(key(input[1]), key(input[3]));
        let mut rows: HashMap<_, ToolCall> = HashMap::new();
        for event in input.into_iter().chain([input[0], input[1]]) {
            let next = map_tool_call(event);
            let k = key(event);
            if rows.get(&k).is_some_and(|prev| super::stale_tool_snapshot(prev, &next, k.1.is_some())) { continue; }
            rows.insert(k, next);
        }
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[&key(input[1])].status, "failed");
        assert_eq!(rows[&key(input[3])].status, "completed");
        assert_eq!(rows[&key(input[3])].tool_call_id, "provider-reused");
        assert_eq!(rows[&key(input[3])].raw_input.as_ref().unwrap()["path"], "repair.txt");
    }

    #[test]
    fn lyra_end_without_start_keeps_structured_tool_and_explicit_error() {
        use crate::lyra::{bridge::{turn_event_sink, Emit}, turn::TurnEvent};
        use std::sync::{Arc, Mutex};
        let captured = Arc::new(Mutex::new(Vec::new()));
        let events = captured.clone();
        let emit: Emit = Arc::new(move |event| events.lock().unwrap().push(event.clone()));
        let usage = Mutex::new(json!({}));
        let mut sink = turn_event_sink(&emit, "missing-start-fixture", &usage);
        sink(TurnEvent::ToolEnd { id:"read-no-start".into(), outcome:json!({"toolName":"read","isError":true,
            "content":[{"type":"text","text":"synthetic failure"}],"details":{"code":"fixture"}}) });
        sink(TurnEvent::ToolEnd { id:"unknown-no-start".into(), outcome:json!({"isError":true,
            "content":[{"type":"text","text":"read synthetic failure"}]}) });
        drop(sink);
        let events = captured.lock().unwrap();
        assert_eq!(events.len(), 2);
        let read = map_tool_call(&events[0]["item"]);
        let unknown = map_tool_call(&events[1]["item"]);
        assert_eq!(read.tool_call_id, "read-no-start");
        assert_eq!(read.kind, "read");
        assert_eq!(read.status, "failed");
        assert_eq!(read.raw_output.as_ref().unwrap()["details"]["code"], "fixture");
        assert_eq!(unknown.kind, "other", "do not infer tool type from result prose");
        assert_eq!(unknown.status, "failed");
    }

    #[test]
    fn prompt_keeps_inline_images_and_file_uris() {
        let images: Vec<crate::threads::PromptImage> = serde_json::from_value(json!([
            {"name":"screen.png", "mimeType":"image/png", "data":"cG5n"},
            {"name":"photo.jpg", "mimeType":"image/jpeg", "uri":"file:///tmp/photo.jpg"}
        ])).unwrap();
        let expected_path = crate::threads::file_uri_to_local_path("file:///tmp/photo.jpg").unwrap();
        assert_eq!(prompt_parts("read these", &images), vec![
            json!({"type":"text", "text":"read these"}),
            json!({"type":"image_data", "name":"screen.png", "mime":"image/png", "data":"cG5n"}),
            json!({"type":"local_image", "path": expected_path})
        ]);
    }

    #[test]
    fn title_fallback_uses_first_prompt_line_or_image() {
        assert_eq!(
            derive_title("  修复标题生成\n更多内容", false),
            "修复标题生成"
        );
        assert_eq!(derive_title("", true), "[图片]");
        assert_eq!(derive_title("", false), "新会话");
    }

    #[test]
    fn lyra_usage_includes_pi_cached_input() {
        let raw = json!({
            "input": 100,
            "output": 20,
            "cacheRead": 300,
            "cacheWrite": 40,
            "contextTokens": 50
        });
        let usage = normalize_usage(Some(&raw));

        assert_eq!(
            usage,
            Some(json!({
                "inputTokens": 440,
                "outputTokens": 20,
                "totalTokens": 460,
                "cacheReadTokens": 300,
                "cacheWriteTokens": 40,
                "contextTokens": 50
            }))
        );
        for raw in [serde_json::Value::Null, json!({"input": 1}), json!({"input": -1, "output": 2})] {
            assert!(normalize_usage(Some(&raw)).is_none());
        }
        assert!(normalize_usage(None).is_none());
        // 两种口径都带进 Turn；旧轮次没有完整前缀字段，不能混算。
        let with_memory = normalize_usage(Some(&json!({ "input": 10, "output": 1, "memoryTokens": 900,
            "memoryCacheRead": 700, "memoryPrefixTokens": 1000, "memoryPrefixCacheRead": 800 }))).unwrap();
        assert_eq!(with_memory["memoryTokens"], json!(900));
        assert_eq!(with_memory["memoryCacheRead"], json!(700));
        assert_eq!(with_memory["memoryPrefixTokens"], json!(1000));
        assert_eq!(with_memory["memoryPrefixCacheRead"], json!(800));
    }

    #[test]
    fn retired_experiment_usage_is_ignored_without_losing_real_token_history() {
        let stats = json!({"resumes": 1, "hits": 2, "predictions": 3});
        assert!(normalize_usage(Some(&json!({"interleaved": stats}))).is_none());
        let end = normalize_usage(Some(&json!({
            "input": 15, "cacheRead": 5, "output": 3, "interleaved": stats
        }))).unwrap();
        assert_eq!(end["inputTokens"], 20);
        assert_eq!(end["outputTokens"], 3);
        assert_eq!(end["totalTokens"], 23);
        assert!(end.get("interleaved").is_none());
        let mut thread = Thread::new("project".into(), AgentKind::Lyra, None, None, None, false);
        let item = thread.push_turn(1500, Some(&end), "end_turn", true);
        let saved = serde_json::to_value(&item).unwrap();
        assert_eq!(saved["inputTokens"], 20);
        assert!(saved.get("interleaved").is_none());
        let mut old = saved.clone();
        old["interleaved"] = stats;
        let historical: Item = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(historical).unwrap(), old);
    }

    #[test]
    fn working_directory_hides_windows_verbatim_prefix() {
        assert_eq!(
            display_working_directory(std::path::Path::new(r"\\?\D:\code\nova-client")),
            r"D:\code\nova-client"
        );
        assert_eq!(
            display_working_directory(std::path::Path::new(r"\\?\UNC\server\share\repo")),
            r"\\server\share\repo"
        );
    }

    #[tokio::test]
    async fn native_control_forwards_messages_and_reports_closed_channel() {
        let (control, mut events) = tokio::sync::mpsc::unbounded_channel();
        for request in [json!({"action":"cancel"}), json!({"action":"steer","parts":[]})] {
            write_control(&control, &request).await.unwrap();
            assert_eq!(events.recv().await.unwrap(), request.to_string());
        }
        drop(events);
        assert!(write_control(&control, &json!({"action":"cancel"})).await.is_err());
    }

    #[test]
    fn normalizes_title_response() {
        assert_eq!(
            normalize_title("`修复标题路由。`", "fallback"),
            "修复标题路由"
        );
        assert_eq!(normalize_title("  ", "fallback"), "fallback");
    }

    #[test]
    fn turn_completion_finishes_pending_sdk_tools() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        thread.items.push(Item::Tool {
            id: 1,
            ts: now_ms(),
            call: ToolCall {
                tool_call_id: "tool".into(),
                parallel: false,
                title: "glob".into(),
                kind: "other".into(),
                status: "in_progress".into(),
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: None,
                raw_output: None,
            },
        });

        let changed = complete_pending_tools(&mut thread);
        assert_eq!(changed.len(), 1);
        let Item::Tool { call, .. } = &thread.items[0] else {
            panic!("expected tool item");
        };
        assert_eq!(call.status, "completed");
    }

    #[test]
    fn lyra_text_snapshots_become_deltas_when_they_only_append() {
        let previous = Item::Assistant {
            printed_tool: None,
            id: 1,
            text: "你好".into(),
            ts: 1,
        };
        let appended = Item::Assistant {
            printed_tool: None,
            id: 1,
            text: "你好，世界".into(),
            ts: 2,
        };
        let unchanged = appended.clone();
        let rewritten = Item::Assistant {
            printed_tool: None,
            id: 1,
            text: "您好，世界".into(),
            ts: 3,
        };

        assert_eq!(
            text_snapshot_change(&previous, &appended),
            TextSnapshotChange::Delta("，世界")
        );
        assert_eq!(
            text_snapshot_change(&appended, &unchanged),
            TextSnapshotChange::Unchanged
        );
        assert_eq!(
            text_snapshot_change(&appended, &rewritten),
            TextSnapshotChange::Replace
        );
    }

    #[test]
    fn host_printed_tool_metadata_upserts_only_the_exact_existing_assistant() {
        let text = "真实 A 已核实。😀\n接下来读取 B：\n[Called tool read with {\"path\":\"b.txt\"}]\n";
        let display = crate::threads::PrintedToolPresentation::verified_suffix(text, true).unwrap();
        let before = Item::Assistant { id:17, ts:123456, text:text.into(), printed_tool:None };
        let update = json!({"id":"agent_message-2","type":"agent_message","text":text,"printedTool":display});
        let after = super::assistant_snapshot(17, text, &update, Some(&before)).unwrap();
        let serialized = serde_json::to_value(&after).unwrap();
        assert_eq!(serialized["id"], 17);
        assert_eq!(serialized["text"], text);
        assert_eq!(serialized["ts"], 123456, "display metadata is never a new timestamp");
        assert_eq!(serialized["printedTool"], update["printedTool"]);
        assert_eq!(text_snapshot_change(&before, &after), TextSnapshotChange::Replace);
        let duplicate = super::assistant_snapshot(17, text, &update, Some(&after)).unwrap();
        let identical = super::assistant_snapshot(17, text, &json!({}), Some(&after)).unwrap();
        assert_eq!(text_snapshot_change(&after, &identical), TextSnapshotChange::Unchanged);
        assert_eq!(serde_json::to_value(duplicate).unwrap(), serialized);
        assert_eq!(serde_json::to_value(identical).unwrap(), serialized);
        // New actual text evolves through the ordinary stream. It invalidates
        // this annotation, and a late annotation for the old source is ignored.
        let late = format!("{text}later text");
        let changed = super::assistant_snapshot(17, &late, &json!({}), Some(&after)).unwrap();
        assert_eq!(text_snapshot_change(&after, &changed), TextSnapshotChange::Replace);
        let new_source = serde_json::to_value(&changed).unwrap();
        assert_eq!(new_source["text"], late);
        assert!(new_source.get("printedTool").is_none());
        assert!(super::assistant_snapshot(17, text, &update, Some(&changed)).is_none());
        assert!(super::assistant_snapshot(17, &late, &update, Some(&after)).is_none());
        // A marker before the row exists (or carrying false identity/hash /
        // UTF-16 range) cannot create or overwrite any canonical content.
        let mut invalid_hash = update.clone();
        invalid_hash["printedTool"]["sourceSha256"] = json!("0".repeat(64));
        let mut invalid_range = update.clone();
        invalid_range["printedTool"]["suffixStartUtf16"] = json!(1);
        let mut invalid_length = update.clone();
        invalid_length["printedTool"]["sourceUtf16Len"] = json!(1);
        let mut contradictory = update.clone();
        contradictory["printedTool"]["recoveryRequested"] = json!(false);
        for refused in [
            super::assistant_snapshot(17, text, &invalid_hash, Some(&before)),
            super::assistant_snapshot(17, text, &invalid_range, Some(&before)),
            super::assistant_snapshot(17, text, &invalid_length, Some(&before)),
            super::assistant_snapshot(17, text, &contradictory, Some(&after)),
            super::assistant_snapshot(18, text, &update, Some(&before)),
            super::assistant_snapshot(17, text, &update, None),
            super::assistant_snapshot(17, text, &json!({"printedTool":null}), Some(&before)),
        ] {
            assert!(refused.is_none());
        }
        let first_plain = super::assistant_snapshot(19, text, &json!({}), None).unwrap();
        assert_eq!(serde_json::to_value(first_plain).unwrap()["text"], text);
    }

    #[test]
    fn protocol_envelope_atomic_snapshot_is_exact_and_recovery_upgrade_monotonic(){
        let text="[Called tool read with {\"path\":\"a.txt\"}]\n[Called tool read with {\"path\":\"b.txt\"}]";
        let display=crate::threads::PrintedToolPresentation::verified_envelope(text,0,text.len(),2,false,false).unwrap();
        let update=json!({"type":"agent_message","text":text,"printedTool":display,"protocolTextVerified":true});
        let first=assistant_snapshot(17,text,&update,None).unwrap();
        let original=serde_json::to_value(&first).unwrap();assert_eq!(original["text"],text);
        let mut untrusted=update.clone();untrusted["protocolTextVerified"]=json!(false);
        assert!(assistant_snapshot(17,text,&untrusted,None).is_none());
        let mut invalid=update.clone();invalid["printedTool"]["endUtf16"]=json!(2);
        assert!(assistant_snapshot(17,text,&invalid,None).is_none());
        let plain=assistant_snapshot(17,text,&json!({}),None).unwrap();
        assert!(assistant_snapshot(17,text,&update,Some(&plain)).is_none());
        let mut upgraded=update.clone();upgraded["printedTool"]["recoveryRequested"]=json!(true);
        let second=assistant_snapshot(17,text,&upgraded,Some(&first)).unwrap();
        let value=serde_json::to_value(&second).unwrap();assert_eq!(value["ts"],original["ts"]);
        assert_eq!(value["text"],text);assert_eq!(value["printedTool"]["recoveryRequested"],true);
        assert!(assistant_snapshot(17,text,&update,Some(&second)).is_none());
        let replay:Item=serde_json::from_value(value.clone()).unwrap();assert_eq!(serde_json::to_value(replay).unwrap(),value);
        let later=format!("{text} ordinary");
        let changed=assistant_snapshot(17,&later,&json!({}),Some(&second)).unwrap();
        assert!(serde_json::to_value(&changed).unwrap().get("printedTool").is_none());
        assert!(assistant_snapshot(17,text,&upgraded,Some(&changed)).is_none());
    }

    #[test]
    fn protocol_wrapper_replaces_only_exact_provisional_suffix_without_rewriting_timestamp(){
        let prefix="<thinking>raw fixture</thinking>";
        let visible="\nNatural response";
        let source=format!("{prefix}{visible}");
        let marker=crate::threads::PrintedToolPresentation::verified_envelope(&source,0,prefix.len(),0,true,false).unwrap();
        let previous=Item::Assistant{id:21,ts:123456,text:visible.into(),printed_tool:None};
        let value=json!({"type":"agent_message","text":source,"printedTool":marker,"protocolTextVerified":true,"protocolTextReplacesVisible":true});
        let result=assistant_snapshot(21,&source,&value,Some(&previous)).unwrap();
        let row=serde_json::to_value(&result).unwrap();
        assert_eq!(row["ts"],123456);assert_eq!(row["text"],source);
        let wrong=Item::Assistant{id:21,ts:123456,text:"changed answer".into(),printed_tool:None};
        assert!(assistant_snapshot(21,&source,&value,Some(&wrong)).is_none());
        let mut untrusted=value.clone();untrusted["protocolTextReplacesVisible"]=json!(false);
        assert!(assistant_snapshot(21,&source,&untrusted,Some(&previous)).is_none());
        assert_eq!(serde_json::to_value(assistant_snapshot(21,&source,&value,Some(&result)).unwrap()).unwrap(),row);
    }

    #[test]
    fn ui_tool_details_summarize_browser_and_jianlai_actions() {
        assert_eq!(
            super::tool_detail("browser_view", Some(&json!({"tab": "t2", "screenshot": false}))).as_deref(),
            Some("t2")
        );
        assert_eq!(
            super::tool_detail("browser_view", Some(&json!({"screenshot": false}))).as_deref(),
            Some("DOM only")
        );
        assert_eq!(
            super::tool_detail(
                "browser_act",
                Some(&json!({"steps": [{"op": "click"}, {"op": "type"}, {"op": "press"}]}))
            )
            .as_deref(),
            Some("click → type → press")
        );
        assert_eq!(
            super::tool_detail("browser_tabs", Some(&json!({"action": "open", "url": "https://example.com"}))).as_deref(),
            Some("open https://example.com")
        );
        assert_eq!(
            super::tool_detail("browser_debug", Some(&json!({"kind": "console"}))).as_deref(),
            Some("console")
        );
        assert_eq!(
            super::tool_detail("get_window_state", Some(&json!({"pid": 12, "window_id": 42, "query": "Save"}))).as_deref(),
            Some("pid=12 #42 query=Save")
        );
        assert_eq!(
            super::tool_detail(
                "run_steps",
                Some(&json!({"steps": [{"tool": "click"}, {"tool": "type"}]}))
            )
            .as_deref(),
            Some("click → type")
        );
        assert_eq!(
            super::tool_detail("list_windows", Some(&json!({"pid": 42}))).as_deref(),
            Some("pid=42")
        );
        assert_eq!(
            super::tool_detail("cua_driver", Some(&json!({"tool": "zoom"}))).as_deref(),
            Some("zoom")
        );
    }

}
