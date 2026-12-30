//! 主子 agent 调度（一次性分身）：主 agent 用 spawn_agent 派生进程内分身跑一件说得清的任务，
//! 用 interrupt_agent 中途叫停；分身跑完把结论交回父会话后即从注册表移除（跑完即销毁）。
//! 子 agent 继承主 agent 的模型、工具与工作目录，独立历史与上下文，深度上限 1，
//! 只在当前进程内存在；执行过程额外投影到只读 Stage（界面里叫「分身」）供回看。
//!
//! 上下文与缓存：`spawn_agent` 的 `context` 只共享父会话可见历史的**前缀**
//! （省略=当前可见历史，none=空白，turn:<n>=截到该轮）。末尾尚未返回的工具调用整条丢掉。
//! 子会话的 system prompt、工具定义与父会话完全相同，并用
//! `cache_key` 锁父会话的 `prompt_cache_key`，所以继承的前缀能命中父会话已写入的前缀缓存。
//! 子会话自身仍是独立 `session_id`，Responses 续接与后台命令作用域不会互相清。

use crate::lyra::bridge::{request_usage_sink, turn_event_sink, Emit};
use crate::lyra::context::ContextWindow;
use crate::lyra::history::{pending_calls, text_content, user_message, History};
use crate::lyra::stage::Stage;
use crate::lyra::tools::{Tool, ToolOutcome};
use crate::lyra::turn::{run_turn, text_outcome, BoxFuture, Session};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
#[cfg(test)]
use std::time::Duration;

const MAX_ACTIVE: usize = 6;
const ROOT: &str = "/root";

/// 当前模型是否真的开放分身：工具对所有非只读会话常驻（否则切档会打断整段前缀缓存），
/// 命中这里才给控制面并在可变段布不禁止调用。一条规则里的多个词（空格分隔）必须同时命中。
/// 每个词支持 `*` 通配（任意字符，含空），例：`gpt-5* *codex`、`deepseek-*-pro`。
/// 规则由用户在设置页「Lyra → 分身」里填，默认空 = 只有 Legend 档位能派。
pub fn enabled(model_id: &str, keywords: &[String]) -> bool {
    let id = model_id.to_ascii_lowercase();
    keywords.iter().any(|rule| {
        let terms: Vec<&str> = rule.split_whitespace().collect();
        !terms.is_empty() && terms.iter().all(|term| glob_match(&term.to_ascii_lowercase(), &id))
    })
}

/// 只认 `*` 的 glob 匹配：首段必须前缀、末段必须后缀，中间段按顺序出现。
fn glob_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == text;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = text;
    if let Some(head) = parts.first().filter(|head| !head.is_empty()) {
        match rest.strip_prefix(head) {
            Some(remainder) => rest = remainder,
            None => return false,
        }
    }
    let Some((tail, middle)) = parts.split_last() else { return false };
    let Some(mut body) = rest.strip_suffix(tail) else { return false };
    for part in middle.iter().skip(1) {
        if part.is_empty() {
            continue;
        }
        match body.find(part) {
            Some(position) => body = &body[position + part.len()..],
            None => return false,
        }
    }
    true
}

fn valid_task_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
        && name.chars().all(|character| character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_')
}

struct Child {
    name: String,
    /// 独立 identity：日志、归档子目录与 provider 会话隔离用，不落盘。
    session_id: String,
    /// pending_init / running / completed / errored / interrupted
    status: Mutex<(String, Option<String>)>,
    running: AtomicBool,
    /// 父任务终止/撤销后不再交付；区别于子任务自身失败或被单独中断。
    discarded: AtomicBool,
    cancelled: Arc<AtomicBool>,
    stage: Option<Stage>,
}

/// 每次 spawn 时重新继承的父授权快照；只在内存里，不写入任何存档。
#[derive(Clone)]
struct ChildSettings {
    http: Option<reqwest::Client>,
    model: crate::lyra::config::Resolved,
    summarizer: crate::lyra::config::Resolved,
    system_prompt: String,
    dynamic_prompt: String,
    tools: Vec<Tool>,
    read_only: bool,
    cwd: std::path::PathBuf,
    shell: Option<crate::lyra::prompt::ShellConfig>,
    mcp_config: crate::lyra::mcp::McpConfig,
    cache_key: Option<String>,
}

impl ChildSettings {
    /// 子 agent 的 system prompt、工具与父会话**完全相同**（护住前缀缓存），
    /// 会话身份独立、缓存键锁父的。
    fn from_parent(parent: &Session) -> Self {
        Self {
            http: parent.http.clone(),
            model: parent.model.clone(),
            summarizer: parent.summarizer.clone(),
            system_prompt: parent.system_prompt.clone(),
            dynamic_prompt: parent.dynamic_prompt.clone(),
            tools: parent.tools.iter()
                .map(|tool| Tool { name: tool.name, description: tool.description.clone(), parameters: tool.parameters.clone() })
                .collect(),
            read_only: parent.read_only,
            cwd: parent.cwd.clone(),
            shell: parent.shell.clone(),
            mcp_config: parent.mcp_config.clone(),
            cache_key: Some(parent.cache_key.clone().unwrap_or_else(|| parent.session_id.clone())),
        }
    }
}

fn configure_context(context: &mut ContextWindow, system: &str, dynamic: &str, tools: &[Tool], output: u64) {
    let schema = Value::Array(tools.iter().map(|tool| json!({
        "name": tool.name, "description": tool.description, "parameters": tool.parameters
    })).collect());
    context.configure_tokens(Default::default(), system, dynamic, &schema, output);
}

impl Child {
    fn set_status(&self, status: &str, message: Option<String>) {
        *self.status.lock().unwrap() = (status.into(), message);
    }

    fn status(&self) -> (String, Option<String>) {
        self.status.lock().unwrap().clone()
    }

    fn active(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 交回父会话的结果行；分身跑完即销毁，所以没有排队/续派字段。
    fn row(&self, path: &str) -> Value {
        let (status, message) = self.status();
        let message = message.map(|message| {
            let mut chars = message.chars();
            let mut text: String = chars.by_ref().take(4000).collect();
            if chars.next().is_some() {
                text.push_str("\n[truncated]");
            }
            text
        });
        json!({ "path": path, "task_name": self.name, "sessionId": self.session_id,
            "status": status, "message": message })
    }
}

#[derive(Default)]
struct Registry {
    agents: Mutex<HashMap<String, Arc<Child>>>,
    /// 已结束分身的结果。在同一任务下一次采样前消费，所有结果消费后才允许收尾。
    results: Mutex<VecDeque<Value>>,
    stopped: AtomicBool,
    changed: tokio::sync::Notify,
}

/// 主 agent 持有的控制面句柄（每个 Nova 会话一份）。
#[derive(Clone)]
pub struct AgentHandle {
    registry: Arc<Registry>,
    stage_parent: Option<(tauri::AppHandle, String)>,
}

static REGISTRIES: OnceLock<Mutex<HashMap<String, Arc<Registry>>>> = OnceLock::new();

/// 停止调度器和已排队的工作；后端 bridge 的停止由公共 cancel_turn 并行发出。
pub(crate) fn stop_for_thread(thread_id: &str) {
    root_handle(&format!("thread:{thread_id}")).cancel_all()
}

/// 只有新一轮明确投递的任务才重新开放调度；停止中的旧工具调用不得自行恢复。
pub(crate) fn resume_for_thread(thread_id: &str) {
    root_handle(&format!("thread:{thread_id}")).resume()
}

// ponytail: 注册表按根会话常驻内存；会话很多时需增加 idle registry 淘汰。
pub fn root_handle(session_id: &str) -> AgentHandle {
    let registry = REGISTRIES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(session_id.to_string())
        .or_default()
        .clone();
    AgentHandle { registry, stage_parent: None }
}

const AGENT_TOOLS: [&str; 3] = ["spawn_agent", "interrupt_agent", "wait_agent"];

pub fn is_agent_tool(name: &str) -> bool {
    AGENT_TOOLS.contains(&name)
}

pub fn agent_tools() -> Vec<Tool> {
    let target = json!({ "type": "string", "description": "task_name used when spawning it" });
    let target_only = json!({ "type": "object", "properties": { "target": target }, "required": ["target"] });
    let context = json!({
        "type": "string",
        "description": "Shared parent-history prefix: omit for current visible history (includes returned read/polaris bodies, excludes the in-flight assistant call); \"none\" for a self-contained task needing no parent history; \"turn:N\" through the Nth visible user message and its replies (1-based, before the next user turn). Count first; omit for the last turn or if unsure. Invalid/out-of-range/0 falls back to full history. The shared prefix uses the parent's prompt_cache_key."
    });
    // 权限由可变段和 agents 句柄控制；工具定义不随档位或关键词变化。
    vec![
        Tool {
            name: "spawn_agent",
            description: format!("Start one scoped, independent task in the background with the current model, tools and working directory; returns immediately. At most {MAX_ACTIVE} run at once, depth 1. Continue independent work. Reports are delivered automatically; use wait_agent only for an outstanding child. Consume all reports before declaring completion. To inherit same-batch read/polaris results, use _after. Children are destroyed on finish; only their report returns. Resume by spawning again with that report. Do not automatically retry failed children."),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_name": { "type": "string", "pattern": "^[a-z0-9_]+$", "description": "short unique name, lowercase letters, digits, underscores" },
                    "message": { "type": "string", "description": "Complete task: goal, constraints, owned scope and acceptance criteria; the child also sees the selected history prefix. Do not expand the parent's authorization." },
                    "context": context
                },
                "required": ["task_name", "message"]
            }),
        },
        Tool {
            name: "interrupt_agent",
            description: "Cancel a running sub-agent; it reports back as interrupted and is discarded like any other finish.".into(),
            parameters: target_only,
        },
        Tool {
            name: "wait_agent",
            description: "Yield after independent work only if this session successfully spawned a child whose report has not yet been delivered. Never use for bash job IDs. With only background commands, give a brief progress reply without tool calls; the runtime waits and resumes automatically.".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        },
    ]
}

pub fn ctf_agent_tools() -> Vec<Tool> {
    let mut tools = agent_tools();
    if let Some(spawn_tool) = tools.iter_mut().find(|t| t.name == "spawn_agent") {
        if let Some(props) = spawn_tool
            .parameters
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            props.insert(
                "isolate".into(),
                json!({
                    "type": "string",
                    "enum": ["shared", "worktree"],
                    "description": "Optional workspace mode: \"shared\" (default) uses parent cwd; \"worktree\" runs in a temporary linked git worktree so concurrent writers do not collide and attaches a ready-to-apply patch path."
                }),
            );
            props.insert(
                "verify_cmd".into(),
                json!({
                    "type": "string",
                    "description": "Optional verification command run automatically before child completion; on non-zero exit the child self-heals up to 2 rounds before reporting."
                }),
            );
        }
    }
    tools
}

impl AgentHandle {
    /// 父 turn 提前收尾的统一入口（用户取消、provider 错误、panic）：封住调度并中断全部分身。
    pub fn cancel_all(&self) {
        self.registry.stopped.store(true, Ordering::SeqCst);
        for child in self.registry.agents.lock().unwrap().values() {
            child.discarded.store(true, Ordering::SeqCst);
            child.cancelled.store(true, Ordering::SeqCst);
            if child.active() {
                child.set_status("interrupted", None);
            }
        }
        self.registry.results.lock().unwrap().clear();
        self.registry.changed.notify_waiters();
    }

    /// 只由新一轮用户输入调用；旧工具、队列恢复不能自行重新开放调度。
    pub fn resume(&self) {
        let _agents = self.registry.agents.lock().unwrap();
        self.registry.stopped.store(false, Ordering::SeqCst);
    }

    pub(super) fn with_stage(mut self, parent: Option<(tauri::AppHandle, String)>) -> Self {
        if let Some((_, thread_id)) = &parent {
            REGISTRIES.get_or_init(Default::default).lock().unwrap()
                .insert(format!("thread:{thread_id}"), self.registry.clone());
        }
        self.stage_parent = parent;
        self
    }

    pub fn has_pending(&self) -> bool {
        self.registry.agents.lock().unwrap().values().any(|child| child.active())
    }

    pub fn has_ready(&self) -> bool {
        !self.registry.results.lock().unwrap().is_empty()
    }

    /// 取出当前已完成的结果，不等仍在跑的分身。取消时不消费，留给取消路径处理。
    pub fn take_ready(&self) -> Option<Value> {
        let mut results = self.registry.results.lock().unwrap();
        if results.is_empty() {
            return None;
        }
        Some(Value::Array(results.drain(..).collect()))
    }

    pub(super) fn changed(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.registry.changed.notified()
    }

    #[cfg(test)]
    async fn wait_until_ready(&self, cancelled: &AtomicBool, steer: &Mutex<VecDeque<Value>>) {
        loop {
            if cancelled.load(Ordering::SeqCst) || !steer.lock().unwrap().is_empty() {
                return;
            }
            if self.has_ready() || !self.has_pending() {
                return;
            }
            let notified = self.registry.changed.notified();
            if cancelled.load(Ordering::SeqCst) || !steer.lock().unwrap().is_empty() || self.has_ready() || !self.has_pending() {
                return;
            }
            tokio::select! {
                _ = notified => {},
                _ = tokio::time::sleep(Duration::from_millis(50)) => {},
            }
        }
    }

    /// 测试直接驱动注册表时取报告；生产中只有 turn 循环消费并入史。
    #[cfg(test)]
    pub async fn await_pending(&self, cancelled: &AtomicBool, steer: &Mutex<VecDeque<Value>>) -> Option<Value> {
        if cancelled.load(Ordering::SeqCst) || !steer.lock().unwrap().is_empty() {
            return None;
        }
        if let Some(ready) = self.take_ready() {
            return Some(ready);
        }
        if !self.has_pending() {
            return None;
        }
        self.wait_until_ready(cancelled, steer).await;
        if cancelled.load(Ordering::SeqCst) || !steer.lock().unwrap().is_empty() {
            return None;
        }
        self.take_ready()
    }

    fn resolve(&self, target: &str) -> Result<(String, Arc<Child>), String> {
        let name = target.strip_prefix("/root/").unwrap_or(target);
        if !valid_task_name(name) {
            return Err("invalid agent target".into());
        }
        let path = format!("{ROOT}/{name}");
        let child = self.registry.agents.lock().unwrap().get(&path).cloned();
        // 跑完即销毁，所以已结束的分身不再可寻址。
        child.map(|child| (path, child)).ok_or_else(|| format!("not_found: no running agent {target}"))
    }
}

/// 只登记真实的分身等待，不在工具执行中阻塞或取走报告。先查 active 再查 ready，
/// 因为 finish_child 在清除 active 之前就已入队报告。
fn request_agent_wait(handle: &AgentHandle) -> ToolOutcome {
    if handle.registry.stopped.load(Ordering::SeqCst) {
        return text_outcome("分身调度已停止，本轮不会再等待。", true);
    }
    if !handle.has_pending() && !handle.has_ready() {
        return text_outcome("本会话没有待交付的分身报告，不要重复 wait_agent。bash 的 jobId 不是分身；若只剩后台命令，简述进度且不调用工具，结果会自动交回。", true);
    }
    text_outcome("分身等待请求已登记；同批其他操作结束后由运行时交付就绪结果，不必重复调用。", false)
}

#[cfg(test)]
pub async fn call(parent: &Session, name: &str, args: &Value) -> ToolOutcome {
    call_with(parent, name, args, &[]).await
}

/// `batch_suffix` 是同批已完成、且本 spawn 通过 _after 排在其后的工具调用/结果，供分身看见。
pub async fn call_with(
    parent: &Session,
    name: &str,
    args: &Value,
    batch_suffix: &[Value],
) -> ToolOutcome {
    // 桌面归属键是 thread:<id>，不同于模型 session_id；只使用父会话持有的句柄。
    let Some(handle) = parent.agents.clone() else {
        return text_outcome(format!("{name} 本会话未开放分身：需要 Legend 档位，或在设置 → Lyra → 分身为当前模型配置关键词；分身也不能再派生分身。"), true);
    };
    let result = match name {
        "spawn_agent" => spawn(&handle, parent, args, batch_suffix),
        "interrupt_agent" => control(&handle, args),
        "wait_agent" => return request_agent_wait(&handle),
        _ => Err(format!("unknown agent tool: {name}")),
    };
    finish_call(result)
}

fn finish_call(result: Result<Value, String>) -> ToolOutcome {
    match result {
        Ok(value) => text_outcome(value.to_string(), false),
        Err(error) => text_outcome(error, true),
    }
}

fn control(handle: &AgentHandle, args: &Value) -> Result<Value, String> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or_default();
    handle.resolve(target).map(|(path, child)| {
        // 只看一次性任务：中断即让它以 interrupted 收口，随后同样从注册表移除。
        child.cancelled.store(true, Ordering::SeqCst);
        if child.active() {
            child.set_status("interrupted", None);
        }
        if let Some(stage) = &child.stage {
            stage.note("主会话已请求中断。".into());
        }
        handle.registry.changed.notify_waiters();
        child.row(&path)
    })
}

type Agents<'a> = MutexGuard<'a, HashMap<String, Arc<Child>>>;

/// 校验 task_name 并占住注册表槽位：返回 (task_name, message, path, 已加锁的注册表)。
fn reserve<'a>(
    handle: &'a AgentHandle,
    args: &'a Value,
) -> Result<(&'a str, &'a str, String, Agents<'a>), String> {
    let task_name = args
        .get("task_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !valid_task_name(task_name) {
        return Err("task_name must be 1-64 lowercase letters, digits or underscores".into());
    }
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.trim().is_empty() {
        return Err("message must describe the whole task".into());
    }
    let path = format!("{ROOT}/{task_name}");
    let agents = handle.registry.agents.lock().unwrap();
    if handle.registry.stopped.load(Ordering::SeqCst) {
        return Err("本轮调度已停止，请等待用户继续任务".into());
    }
    if agents.get(&path).is_some_and(|child| child.active()) {
        return Err(format!("{path} is still running; interrupt_agent first"));
    }
    if agents.values().filter(|child| child.active()).count() >= MAX_ACTIVE {
        return Err(format!(
            "{MAX_ACTIVE} agents are already running; wait for them to finish first"
        ));
    }
    Ok((task_name, message, path, agents))
}

fn new_child(name: &str, stage: Option<Stage>) -> Arc<Child> {
    Arc::new(Child {
        name: name.into(),
        session_id: uuid::Uuid::new_v4().to_string(),
        status: Mutex::new(("pending_init".into(), None)),
        running: AtomicBool::new(false),
        discarded: AtomicBool::new(false),
        cancelled: Arc::new(AtomicBool::new(false)),
        stage,
    })
}

#[derive(Default)]
struct ChildContract {
    verify_cmd: Option<String>,
    worktree: Option<IsolatedWorktree>,
}

struct IsolatedWorktree {
    repo_root: String,
    wt_dir: std::path::PathBuf,
    patch_out: std::path::PathBuf,
}

impl Drop for IsolatedWorktree {
    fn drop(&mut self) {
        let wt_str = self.wt_dir.to_string_lossy().into_owned();
        let _ = crate::gitwt::remove(&self.repo_root, &wt_str);
        let _ = std::fs::remove_dir_all(&self.wt_dir);
    }
}

fn prepare_isolated_worktree(
    parent: &Session,
    task_name: &str,
    child_session_id: &str,
) -> Result<IsolatedWorktree, String> {
    if parent.read_only {
        return Err("只读模式下不能创建 worktree 隔离分身".into());
    }
    let parent_dir = parent.cwd.to_string_lossy().into_owned();
    let repo_root = crate::gitwt::repo_root(&parent_dir)
        .map_err(|e| format!("isolate=\"worktree\" 需要当前目录位于 Git 仓库内：{e}"))?;
    let base_dir = parent
        .archive_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("nova-agent-worktrees"));
    let wt_parent = base_dir.join("worktrees");
    std::fs::create_dir_all(&wt_parent)
        .map_err(|e| format!("创建隔离工作树父目录失败：{e}"))?;
    let wt_dir = wt_parent.join(format!("{task_name}-{child_session_id}"));
    let patch_out = base_dir.join(format!("worktree-{task_name}-{child_session_id}.patch"));
    let wt_str = wt_dir.to_string_lossy().into_owned();
    crate::gitwt::run(&repo_root, &["worktree", "add", "--detach", &wt_str, "HEAD"])?;

    // Best-effort carry uncommitted tracked parent edits into the isolated worktree so the child sees live parent context.
    if let Ok(dirty_patch) = crate::gitwt::run_raw(&repo_root, &["diff", "--binary", "HEAD"]) {
        if !dirty_patch.trim().is_empty() {
            let seed_file = wt_parent.join(format!("seed-{child_session_id}.patch"));
            if std::fs::write(&seed_file, dirty_patch.as_bytes()).is_ok() {
                let seed_str = seed_file.to_string_lossy().into_owned();
                let applied = crate::gitwt::run(&wt_str, &["apply", "--whitespace=nowarn", &seed_str]).is_ok();
                let _ = std::fs::remove_file(&seed_file);
                if applied {
                    // 在临时游离工作树上固化父工作区未提交基线，使后续 export_worktree_patch 仅导出分身增量补丁，避免回打主工作区冲突。
                    let _ = crate::gitwt::run(&wt_str, &["add", "-A"]);
                    let _ = crate::gitwt::run(
                        &wt_str,
                        &[
                            "-c",
                            "user.name=nova-worktree",
                            "-c",
                            "user.email=nova@local",
                            "commit",
                            "-m",
                            "nova-worktree-parent-dirty-baseline",
                            "--no-verify",
                            "--no-gpg-sign",
                        ],
                    );
                }
            }
        }
    }
    Ok(IsolatedWorktree {
        repo_root,
        wt_dir,
        patch_out,
    })
}

fn export_worktree_patch(wt: &IsolatedWorktree) -> Option<(std::path::PathBuf, String)> {
    let wt_str = wt.wt_dir.to_string_lossy().into_owned();
    let _ = crate::gitwt::run(&wt_str, &["add", "-N", "."]);
    let patch = crate::gitwt::run_raw(&wt_str, &["diff", "--binary", "HEAD"]).ok()?;
    if patch.trim().is_empty() {
        return None;
    }
    let stat = crate::gitwt::run(&wt_str, &["diff", "--stat", "HEAD"]).unwrap_or_default();
    if let Some(parent) = wt.patch_out.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&wt.patch_out, patch.as_bytes()).ok()?;
    Some((wt.patch_out.clone(), stat))
}

fn spawn(
    handle: &AgentHandle,
    parent: &Session,
    args: &Value,
    batch_suffix: &[Value],
) -> Result<Value, String> {
    let (isolate_mode, verify_cmd) = if parent.ctf_enabled {
        let mode = args.get("isolate").and_then(Value::as_str).unwrap_or("shared");
        if !matches!(mode, "shared" | "worktree") {
            return Err("isolate 只能是 \"shared\" 或 \"worktree\"".into());
        }
        let cmd = args
            .get("verify_cmd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cmd.is_some() && (parent.read_only || parent.shell.is_none()) {
            return Err("只读模式下不能为分身配置 verify_cmd".into());
        }
        (mode, cmd)
    } else {
        ("shared", None)
    };
    let (task_name, message, path, mut agents) = reserve(handle, args)?;
    let context = args.get("context").and_then(Value::as_str).unwrap_or("");
    let view = parent.context.workspace_view(parent.history.items());
    let users = user_turns(&view);
    let mut forked = without_open_tail(inherit_view(&view, &users, context));
    forked.extend(batch_suffix.iter().cloned());
    // 分身线程的模型串由 Stage 从父线程原样继承（含 provider 与 variant）。
    let stage = handle
        .stage_parent
        .as_ref()
        .and_then(|(app, parent_id)| Stage::new(app, parent_id, task_name, parent.cwd.to_string_lossy().into_owned()));
    let child = new_child(task_name, stage);
    let worktree = if parent.ctf_enabled && isolate_mode == "worktree" {
        match prepare_isolated_worktree(parent, task_name, &child.session_id) {
            Ok(wt) => Some(wt),
            Err(error) => {
                if let Some(stage) = &child.stage {
                    stage.note(format!("隔离工作树初始化失败：{error}"));
                }
                return Err(error);
            }
        }
    } else {
        None
    };
    let mut session = match child_session(parent, &child, forked) {
        Ok(session) => session,
        // 启动就失败：注册表未被占用，Stage 留一条失败记录供回看。
        Err(error) => {
            if let Some(stage) = &child.stage {
                stage.note(format!("分身启动失败：{error}"));
            }
            return Err(error);
        }
    };
    if let Some(wt) = &worktree {
        // 仅在可变段更新 cwd，绝不动 system_prompt / tools / cache_key，100% 复用父会话前缀缓存。
        session.cwd = wt.wt_dir.clone();
        session.advisor_selected_root=session.cwd.clone();
        session.dynamic_prompt =
            crate::lyra::prompt::replace_working_directory(&session.dynamic_prompt, &wt.wt_dir);
    }
    let contract = ChildContract {
        verify_cmd,
        worktree,
    };
    // 同名分身此时已结束并被移除，直接占位覆盖。占位即算「在跑」，否则父会话可能在 worker 启动前就认为无事可等。
    child.running.store(true, Ordering::SeqCst);
    agents.insert(path.clone(), child.clone());
    drop(agents);
    let session_id = child.session_id.clone();
    tokio::spawn(child_loop(
        child,
        session,
        user_message(message, &[]),
        contract,
        handle.registry.clone(),
    ));
    if parent.ctf_enabled {
        Ok(json!({
            "path": path,
            "status": "pending_init",
            "sessionId": session_id,
            "isolatedWorktree": isolate_mode == "worktree",
        }))
    } else {
        Ok(json!({ "path": path, "status": "pending_init", "sessionId": session_id }))
    }
}

/// 子 agent 只继承当前授权快照；system prompt 与工具与父会话完全一致（护缓存），
/// 历史只可能是父会话可见视图的前缀，外加同批已完成且经 _after 排在本 spawn 之后的结果。
fn child_session(
    parent: &Session,
    child: &Child,
    forked: Vec<Value>,
) -> Result<Session, String> {
    let mut settings = ChildSettings::from_parent(parent);
    // 工具与 system 原样沿用父会话只为命中前缀缓存；在可变段说清分身不能再派分身。
    settings.dynamic_prompt.push_str("\n\n你是分身：只执行父会话交代的范围。工具表为共享缓存而保留，但你不能再派生或调度分身，不要调用 spawn_agent / interrupt_agent / wait_agent。自己的后台命令会自动交回，不需要用分身工具等待。直接回复实际结论、改动、验证结果与未完成项，失败写清原因；父会话只收到这份报告。上文 read / polaris 的完整正文视为已读，同一路径和行段不要重读；仅摘要、缺正文或文件已变更时才读。");
    let mut history = History::new(forked, None);
    history.close_pending_calls("（父会话未完成的工具调用，没有结果）");
    let mut context = ContextWindow::ephemeral(parent.context.window(), parent.context.overhead());
    configure_context(
        &mut context,
        &settings.system_prompt,
        &settings.dynamic_prompt,
        &settings.tools,
        settings.model.model.max_output_tokens,
    );
    context.copy_project_memory(&parent.context);
    let mut mcp_inner = crate::lyra::mcp::McpSession::new(
        settings.mcp_config.clone(),
        settings.cwd.clone(),
        settings.read_only,
    )?;
    mcp_inner.set_ctf_enabled(parent.ctf_enabled);
    mcp_inner.set_smart_discovery(parent.tools.iter().any(|t|t.name==crate::lyra::mcp::TOOL_NAME&&t.parameters["properties"].get("schema_revision").is_some()));
    let mcp = tokio::sync::Mutex::new(mcp_inner);
    Ok(Session {
        http: settings.http,
        model: settings.model,
        summarizer: settings.summarizer,
        system_prompt: settings.system_prompt,
        dynamic_prompt: settings.dynamic_prompt,
        tools: settings.tools,
        read_only: settings.read_only,
        mcp_config: settings.mcp_config,
        mcp,
        advisor_selected_root:settings.cwd.clone(),
        cwd: settings.cwd,
        session_id: child.session_id.clone(),
        nova_thread_id: None,
        cache_key: settings.cache_key,
        sessions_root: None,
        archive_dir: parent.archive_dir.as_ref().map(|root| root.join("agents").join(&child.session_id)),
        shell: settings.shell,
        history,
        context,
        cancelled: child.cancelled.clone(),
        steer: Arc::new(Mutex::new(VecDeque::new())),
        agents: None,
        scenes: None,
        // 分身继承父会话的开关，计数各自独立。
        bot_work: false,
        bot_brain_active: None,
        bot_app: None,
        bot_handoff: false,
        governor: parent.governor.is_some().then(crate::lyra::turn::EffortGovernor::default),
        max_tool_rounds: parent.max_tool_rounds,
        stuck_loop_guard: parent.stuck_loop_guard,
        confirm_policy: parent.confirm_policy.clone(),
        ctf_enabled: parent.ctf_enabled,
        advisor_gate: Default::default(),
        advisor_guarded_child: crate::lyra::turn::advisor_gate::protecting(parent),
    })
}

fn child_loop(
    child: Arc<Child>,
    session: Session,
    task: Value,
    contract: ChildContract,
    registry: Arc<Registry>,
) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let path = format!("{ROOT}/{}", child.name);
        child.set_status("running", None);
        child.running.store(true, Ordering::SeqCst);
        // run_turn 内部 panic 也要收口：否则分身永远停在 running，父 turn 会一直等下去。
        let (status, message) = match tokio::spawn(run_child(child.clone(), session, task, contract)).await {
            Ok(finished) => finished,
            Err(error) => ("errored", Some(format!("分身异常退出：{error}"))),
        };
        finish_child(&child, &registry, &path, status, message);
    })
}

/// run_turn 之后统一收口：状态、结果交付、从注册表移除（跑完即销毁）。
fn finish_child(child: &Child, registry: &Registry, path: &str, status: &str, message: Option<String>) {
    child.set_status(status, message);
    if let Some(stage) = &child.stage {
        stage.note(format!("分身以 {status} 结束，执行记录保留供回看。"));
    }
    let mut agents = registry.agents.lock().unwrap();
    // 旧任务中断后允许同名重派，旧完成回调不能移除新任务或向新轮次交付。
    let current = agents.get(path).is_none_or(|registered| std::ptr::eq(registered.as_ref(), child));
    if current && !child.discarded.load(Ordering::SeqCst) && !registry.stopped.load(Ordering::SeqCst) {
        registry.results.lock().unwrap().push_back(child.row(path));
    }
    child.running.store(false, Ordering::SeqCst);
    if current { agents.remove(path); }
    drop(agents);
    registry.changed.notify_waiters();
}

async fn run_child(
    child: Arc<Child>,
    mut session: Session,
    task: Value,
    contract: ChildContract,
) -> (&'static str, Option<String>) {
    const MAX_VERIFY_HEAL_ROUNDS: usize = 2;
    if let Some(stage) = &child.stage {
        stage.begin(&task);
    }
    let emit: Emit = child.stage.as_ref().map(Stage::emitter).unwrap_or_else(|| Arc::new(|_| {}));
    let usage = Arc::new(Mutex::new(json!({})));
    let session_id = session.session_id.clone();
    let mut outcome = crate::usage::REQUEST_SETTLED.scope(request_usage_sink(&emit, &usage), async {
        let mut on_event = turn_event_sink(&emit, &session_id, &usage);
        run_turn(&mut session, Some(task), &mut on_event).await
    }).await;

    // 契约自愈门禁（仅 CTF 调度器）：若配置了 verify_cmd，分身声称完成前由运行时实测核验；失败则留在分身内部自愈（最多 2 轮），不把未过检代码当成功交回父会话。
    let mut verify_gate_error: Option<String> = None;
    if session.ctf_enabled && !outcome.cancelled && outcome.error.is_none() {
        if let Some(cmd) = contract.verify_cmd.as_deref() {
            for attempt in 0..=MAX_VERIFY_HEAL_ROUNDS {
                if session.cancelled.load(Ordering::SeqCst) {
                    outcome.cancelled = true;
                    break;
                }
                let mut verify_out = crate::lyra::tools::CTF_REFLEXIVE_SLICE
                    .scope(
                        (),
                        crate::lyra::tools::execute(
                            &session.cwd,
                            "bash",
                            &json!({ "command": cmd, "timeout": 180 }),
                            session.shell.as_ref(),
                            session.archive_dir.as_deref(),
                            &format!("verify-gate-{attempt}"),
                            Some(&session.cancelled),
                            &session.session_id,
                            None,
                        ),
                    )
                    .await;
                if let Some(job_id) = verify_out
                    .details
                    .as_ref()
                    .and_then(|d| d.get("jobId"))
                    .and_then(Value::as_u64)
                {
                    loop {
                        if session.cancelled.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        let polled = crate::lyra::tools::CTF_REFLEXIVE_SLICE
                            .scope(
                                (),
                                crate::lyra::tools::execute(
                                    &session.cwd,
                                    "bash_poll",
                                    &json!({ "job_id": job_id }),
                                    session.shell.as_ref(),
                                    session.archive_dir.as_deref(),
                                    &format!("verify-gate-poll-{attempt}-{job_id}"),
                                    Some(&session.cancelled),
                                    &session.session_id,
                                    None,
                                ),
                            )
                            .await;
                        let running = polled
                            .details
                            .as_ref()
                            .and_then(|d| d.get("running"))
                            .and_then(Value::as_bool)
                            == Some(true);
                        if !running {
                            verify_out = polled;
                            break;
                        }
                    }
                }
                if session.cancelled.load(Ordering::SeqCst) {
                    outcome.cancelled = true;
                    break;
                }
                if !verify_out.is_error {
                    verify_gate_error = None;
                    break;
                }
                let err_body = verify_out
                    .content
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                if attempt >= MAX_VERIFY_HEAL_ROUNDS {
                    verify_gate_error = Some(format!(
                        "分身验收门禁 `{cmd}` 在 {MAX_VERIFY_HEAL_ROUNDS} 轮自愈后仍未通过：\n{err_body}"
                    ));
                    break;
                }
                let heal_prompt = user_message(
                    &format!(
                        "[运行时分身验收门禁未通过（第 {}/{} 次自愈）]\n验收命令 `{cmd}` 退出非零。请直接根据下方报错及自反射源码切片修复并确认，不要把未过检结果交回父会话：\n{err_body}",
                        attempt + 1,
                        MAX_VERIFY_HEAL_ROUNDS
                    ),
                    &[],
                );
                outcome = crate::usage::REQUEST_SETTLED
                    .scope(request_usage_sink(&emit, &usage), async {
                        let mut on_event = turn_event_sink(&emit, &session_id, &usage);
                        run_turn(&mut session, Some(heal_prompt), &mut on_event).await
                    })
                    .await;
                if outcome.cancelled || outcome.error.is_some() {
                    break;
                }
            }
        }
    }
    if let Some(gate_err) = verify_gate_error {
        outcome.error = Some(gate_err);
    }

    if let Some(stage) = &child.stage {
        stage.finish(&outcome, std::mem::take(&mut *usage.lock().unwrap()));
    }
    let last = session.history.items().iter().rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("assistant"))
        .map(|message| text_content(&message["content"]))
        .filter(|text| !text.is_empty());

    let worktree_note = if session.ctf_enabled && !outcome.cancelled && outcome.error.is_none() {
        contract.worktree.as_ref().map(|wt| match export_worktree_patch(wt) {
            Some((patch_path, stat)) => format!(
                "\n\n[隔离工作树补丁]\npatch: {}\n{}\n（主会话核验后可用 `git apply --3way \"{}\"` 合入主工作区）",
                patch_path.display(),
                stat.trim(),
                patch_path.display()
            ),
            None => "\n\n[隔离工作树补丁]\n（本分身未产生文件改动）".to_string(),
        })
    } else {
        None
    };

    match (outcome.cancelled, outcome.error) {
        (true, _) => ("interrupted", last.or(Some("（被中断，没有文字结论）".into()))),
        // 失败必须带回原因，父会话据此决定重派、自己接手或上报；最后输出可辅助定位。
        (_, Some(error)) => ("errored", Some(match last {
            Some(last) => format!("{error}\n\n[分身最后输出]\n{last}"),
            None => error,
        })),
        _ => {
            let mut body = last.unwrap_or_else(|| "（分身没有给出文字结论）".into());
            if let Some(note) = worktree_note {
                body.push_str(&note);
            }
            ("completed", Some(body))
        }
    }
}

/// 父会话可见视图里每个用户轮次的起点。
fn user_turns(view: &[Value]) -> Vec<usize> {
    view.iter().enumerate()
        .filter(|(_, message)| message.get("role").and_then(Value::as_str) == Some("user"))
        .map(|(index, _)| index)
        .collect()
}

/// 把父会话可见历史按 `context` 切成一个**前缀**：只从最开始取到某个用户轮次结束，永不取中间段。
/// 不传 = 当前可见历史；`none` = 空白会话；其余值按 1 起的轮次号解析，越界或解析失败视为全部历史。
fn inherit_view(view: &[Value], users: &[usize], mode: &str) -> Vec<Value> {
    let mode = mode.trim();
    if mode.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    if mode.is_empty() {
        return view.to_vec();
    }
    let number = mode
        .strip_prefix("turn:")
        .or_else(|| mode.strip_prefix("turn"))
        .unwrap_or(mode)
        .trim_start_matches('t');
    match number.parse::<usize>() {
        Ok(turn) if turn > 0 && turn <= users.len() => {
            let end = users.get(turn).copied().unwrap_or(view.len());
            view[..end].to_vec()
        }
        _ => view.to_vec(),
    }
}

/// 末尾那条还没有结果的 assistant 工具调用整段去掉。补一条假失败会让分身把父会话正在读的文件再读一遍。
fn without_open_tail(mut view: Vec<Value>) -> Vec<Value> {
    let pending = pending_calls(&view);
    let opens = view.last().is_some_and(|last| {
        last.get("role").and_then(Value::as_str) == Some("assistant")
            && last.get("content").and_then(Value::as_array).is_some_and(|parts| {
                parts.iter().any(|part| {
                    part.get("type").and_then(Value::as_str) == Some("toolCall")
                        && part.get("id").and_then(Value::as_str).is_some_and(|id| {
                            pending.iter().any(|(pending_id, _)| pending_id == id)
                        })
                })
            })
    });
    if opens {
        view.pop();
    }
    view
}

#[cfg(test)]
pub(crate) fn test_handle() -> AgentHandle {
    AgentHandle { registry: Arc::new(Registry::default()), stage_parent: None }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::lyra::turn::tests::{capturing_server, scripted_server, test_session, text_reply};

    fn isolated_handle() -> AgentHandle {
        test_handle()
    }

    #[test]
    fn spawn_tool_text_is_independent_of_the_variant() {
        // 工具定义在请求最前面：档位一改它就整段历史缓存失效，所以必须与档位无关。
        let tools = agent_tools();
        let description = &tools[0].description;
        assert!(description.contains("returns immediately") && description.contains("Consume all reports"));
        assert!(!description.contains("Spawn only when") && !description.contains("saving beats the overhead"));
        assert!(!description.contains("Legend") && !description.contains("serial"));
        let schema = tools[0].parameters.to_string();
        assert!(schema.contains("turn:N") && !schema.contains("turn:3"));
    }

    #[test]
    fn only_configured_rules_open_subagents() {
        let keywords = vec!["*gpt-5*".to_string(), "*claude-opus*".to_string(), "deepseek-*-pro".to_string()];
        assert!(enabled("gpt-5.1-codex", &keywords));
        assert!(enabled("claude-opus-5", &keywords));
        assert!(enabled("deepseek-v4-pro", &keywords));
        assert!(!enabled("deepseek-v4-flash", &keywords));
        assert!(!enabled("gemini-3-pro", &keywords));
        assert!(enabled("GPT-5", &[" gpt-5 ".into()]));
        assert!(enabled("gpt-5.1-codex", &["gpt-5* *codex".into()]));
        assert!(!enabled("gpt-5.1", &["gpt-5* *codex".into()]));
        assert!(!enabled("gpt-5", &["  ".into()]));
        assert!(!enabled("gpt-5", &[]));
    }

    #[test]
    fn inherited_context_is_always_a_leading_prefix() {
        let view: Vec<Value> = vec![
            json!({"role":"user","content":[{"type":"text","text":"one"}]}),
            json!({"role":"assistant","content":[{"type":"text","text":"a1"}]}),
            json!({"role":"user","content":[{"type":"text","text":"two"}]}),
            json!({"role":"assistant","content":[{"type":"text","text":"a2"}]}),
            json!({"role":"user","content":[{"type":"text","text":"three"}]}),
        ];
        let users = vec![0usize, 2, 4];
        assert_eq!(inherit_view(&view, &users, "").len(), 5, "省略 context 共享当前可见历史");
        assert!(inherit_view(&view, &users, "none").is_empty());
        assert_eq!(inherit_view(&view, &users, "turn:1").len(), 2);
        assert_eq!(inherit_view(&view, &users, "2").len(), 4);
        assert_eq!(inherit_view(&view, &users, "t3").len(), 5);
        // 越界或解析失败一律视为全部历史，不报错。
        assert_eq!(inherit_view(&view, &users, "turn:9").len(), 5);
        assert_eq!(inherit_view(&view, &users, "0").len(), 5);
        assert_eq!(inherit_view(&view, &users, "prefix").len(), 5);
    }

    #[test]
    fn open_tool_call_is_dropped_but_returned_reads_stay() {
        let view = vec![
            json!({"role":"user","content":[{"type":"text","text":"one"}]}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"kept.rs"}}]}),
            json!({"role":"toolResult","toolCallId":"c1","toolName":"read","content":[{"type":"text","text":"kept file body"}]}),
            json!({"role":"assistant","content":[{"type":"toolCall","id":"c2","name":"read","arguments":{"path":"inflight.rs"}}]}),
        ];
        let users = user_turns(&view);
        let forked = without_open_tail(inherit_view(&view, &users, ""));
        let text = serde_json::to_string(&forked).unwrap();
        assert!(text.contains("kept file body"), "{text}");
        assert!(!text.contains("inflight.rs"), "{text}");
        assert!(without_open_tail(inherit_view(&view, &users, "none")).is_empty());
    }

    /// 父会话在无工具出口等一次：结果交付一次后即消费，分身同时从注册表移除。
    #[tokio::test]
    async fn spawned_agent_reports_once_then_is_discarded() {
        let url = scripted_server(vec![text_reply("child done")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let spawned = call(&parent, "spawn_agent", &json!({ "task_name": "probe", "message": "do it" })).await;
        assert!(!spawned.is_error, "{:?}", spawned.content);
        let report = handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await
            .expect("finished agent must be delivered");
        let text = report.to_string();
        assert!(text.contains("\"completed\"") && text.contains("child done") && text.contains("/root/probe"), "{text}");
        assert!(handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await.is_none(), "结果只交付一次");
        assert!(handle.registry.agents.lock().unwrap().is_empty(), "跑完即销毁");
        // 已结束的分身不再可寻址：要继续就重新 spawn。
        assert!(call(&parent, "interrupt_agent", &json!({ "target": "probe" })).await.is_error);
    }

    /// 失败同样要回流：父会话必须拿到 errored 与错误原因，注册表也不能留僵尸。
    #[tokio::test]
    async fn failed_agent_reports_its_error_and_leaves_no_zombie() {
        let handle = isolated_handle();
        let child = new_child("probe", None);
        handle.registry.agents.lock().unwrap().insert("/root/probe".into(), child.clone());
        finish_child(&child, &handle.registry, "/root/probe", "errored", Some("HTTP 503 Service Unavailable".into()));
        let report = handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await
            .expect("失败也要交付");
        let text = report.to_string();
        assert!(text.contains("\"errored\"") && text.contains("503") && text.contains("/root/probe"), "{text}");
        assert!(handle.registry.agents.lock().unwrap().is_empty());
    }

    /// 主 turn 因 provider 错误退出时，仍在跑的分身必须一起中断：本轮已没有出口交付结果，
    /// 继续跑只会继续烧额度、继续改盘；用户续发新一轮时才重新开放调度。
    #[tokio::test]
    async fn parent_turn_error_interrupts_still_running_agents() {
        let url = scripted_server(vec![Some(vec![json!({"error":{"message":"boom"}})])]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let child = new_child("probe", None);
        child.running.store(true, Ordering::SeqCst);
        handle.registry.agents.lock().unwrap().insert("/root/probe".into(), child.clone());
        let outcome = run_turn(&mut parent, Some(user_message("go", &[])), &mut |_| {}).await;
        assert!(outcome.error.as_deref().is_some_and(|error| error.contains("boom")), "{outcome:?}");
        assert!(child.cancelled.load(Ordering::SeqCst), "分身必须被中断");
        assert_eq!(child.status().0, "interrupted");
        assert!(handle.registry.stopped.load(Ordering::SeqCst), "错误收尾后调度必须封住");
    }

    /// 同名可重派：上一个已结束并移除，不必改名。
    #[tokio::test]
    async fn spawn_again_with_the_same_name_after_it_finished() {
        let url = scripted_server(vec![text_reply("first"), text_reply("second")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let spawned = call(&parent, "spawn_agent", &json!({ "task_name": "probe", "message": "round one" })).await;
        assert!(!spawned.is_error, "{:?}", spawned.content);
        assert!(handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await.is_some());
        let again = call(&parent, "spawn_agent", &json!({ "task_name": "probe", "message": "round two" })).await;
        assert!(!again.is_error, "{:?}", again.content);
    }

    /// 已完成的分身在第一次采样之前进入请求。终稿不再为了交回结果多开一次采样。
    #[tokio::test]
    async fn ready_agent_is_in_the_request_before_the_final_reply() {
        let (url, bodies) = capturing_server(vec![text_reply("final summary")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let child = new_child("probe", None);
        finish_child(&child, &handle.registry, "/root/probe", "completed", Some("child delivered result".into()));
        let outcome = run_turn(&mut parent, Some(user_message("summarize after the child", &[])), &mut |_| {}).await;
        assert!(!outcome.cancelled && outcome.error.is_none());
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 1, "a final reply does not sample again to attach the report");
        assert!(requests[0].contains("child delivered result"));
    }

    /// 依赖仍在运行时，阶段答复不会结束任务；结果在同一 run_turn 内汇总。
    #[tokio::test]
    async fn final_reply_waits_for_agent_without_sampling_while_idle() {
        let (url, bodies) = capturing_server(vec![text_reply("阶段答复"), text_reply("最终答复")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let child = running_child(&handle);
        let registry = handle.registry.clone();
        let observed = bodies.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(observed.lock().unwrap().len(), 1, "等待期间不得重复请求模型");
            finish_child(&child, &registry, "/root/probe", "completed", Some("verified result".into()));
        });
        let mut waiting = Vec::new();
        let outcome = tokio::time::timeout(Duration::from_secs(3),
            run_turn(&mut parent, Some(user_message("go", &[])), &mut |event| {
                if let crate::lyra::turn::TurnEvent::Waiting(label) = event { waiting.push(label); }
            })).await.unwrap();
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        assert_eq!(waiting, [Some("等待分身报告"), None]);
        assert_eq!(bodies.lock().unwrap().len(), 2);
        assert!(bodies.lock().unwrap()[1].contains("verified result"));
        assert!(!handle.has_pending() && !handle.has_ready());
    }

    #[tokio::test]
    async fn stopping_a_wait_cancels_children_and_old_completion_cannot_wake_next_run() {
        let (url, bodies) = capturing_server(vec![text_reply("阶段答复")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let old = running_child(&handle);
        let cancel = parent.cancelled.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.store(true, Ordering::SeqCst);
        });
        let result = tokio::time::timeout(Duration::from_secs(3),
            run_turn(&mut parent, Some(user_message("go", &[])), &mut |_| {})).await.unwrap();
        assert!(result.cancelled);
        assert!(old.cancelled.load(Ordering::SeqCst));
        assert_eq!(bodies.lock().unwrap().len(), 1);
        handle.resume();
        let new = running_child(&handle);
        finish_child(&old, &handle.registry, "/root/probe", "completed", Some("stale".into()));
        assert!(handle.has_pending() && !handle.has_ready());
        assert!(Arc::ptr_eq(&handle.registry.agents.lock().unwrap()["/root/probe"], &new));
        handle.cancel_all();
    }

    #[tokio::test]
    async fn waiting_yields_to_user_input_without_finishing_task() {
        let (url, bodies) = capturing_server(vec![text_reply("阶段答复"), text_reply("已采用补充")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        let child = running_child(&handle);
        let steer = parent.steer.clone();
        let registry = handle.registry.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            steer.lock().unwrap().push_back(user_message("new detail", &[]));
            finish_child(&child, &registry, "/root/probe", "completed", Some("done".into()));
        });
        let result = tokio::time::timeout(Duration::from_secs(3),
            run_turn(&mut parent, Some(user_message("go", &[])), &mut |_| {})).await.unwrap();
        assert!(!result.cancelled && result.error.is_none());
        assert!(bodies.lock().unwrap()[1].contains("new detail"));
    }

    #[tokio::test]
    async fn wait_agent_registers_without_consuming_the_report() {
        let mut parent = test_session("http://unused".into(), std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.tools.extend(agent_tools());
        let child = new_child("probe", None);
        finish_child(&child, &handle.registry, "/root/probe", "completed", Some("from wait".into()));
        let outcome = call(&parent, "wait_agent", &json!({})).await;
        assert!(!outcome.is_error, "{:?}", outcome.content);
        assert!(handle.take_ready().unwrap().to_string().contains("from wait"), "报告应由 turn 循环交付");
        let again = call(&parent, "wait_agent", &json!({})).await;
        assert!(again.is_error, "没有分身时不应空等");
    }

    fn running_child(handle: &AgentHandle) -> std::sync::Arc<Child> {
        let child = new_child("probe", None);
        child.running.store(true, Ordering::SeqCst);
        handle.registry.agents.lock().unwrap().insert("/root/probe".into(), child.clone());
        child
    }

    fn wait_turn() -> Option<Vec<Value>> {
        Some(vec![json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"w",
            "function":{"name":"wait_agent","arguments":"{}"}}]},"finish_reason":"tool_calls"}]})])
    }

    /// 同一轮还有别的工具时，wait_agent 不能把它们堵住。
    #[tokio::test]
    async fn wait_agent_does_not_block_sibling_tools() {
        use crate::lyra::turn::TurnEvent;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kept.rs"), "VISIBLE_WHILE_WAITING").unwrap();
        let url = scripted_server(vec![
            Some(vec![json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"w","function":{"name":"wait_agent","arguments":"{}"}},
                {"index":1,"id":"r","function":{"name":"read","arguments":"{\"path\":\"kept.rs\"}"}}]},
                "finish_reason":"tool_calls"}]})]),
            text_reply("结论"),
        ]).await;
        let mut parent = test_session(url, dir.path().into());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.read_only = false;
        parent.tools.extend(crate::lyra::tools::tool_set(false, false, false));
        parent.tools.extend(agent_tools());
        let child = running_child(&handle);
        let registry = handle.registry.clone();
        let child2 = child.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            finish_child(&child2, &registry, "/root/probe", "completed", Some("done".into()));
        });
        let mut read_finished = false;
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            run_turn(&mut parent, Some(user_message("go", &[])), &mut |event| match event {
                TurnEvent::ToolEnd { id, .. } if id == "r" => read_finished = true,
                TurnEvent::Waiting(Some(_)) => assert!(read_finished, "同批独立读取必须先执行"),
                _ => {}
            }),
        ).await.expect("sibling tools must execute before waiting");
        assert!(read_finished);
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        let history = serde_json::to_string(parent.history.items()).unwrap();
        assert!(history.contains("等待请求已登记") && history.contains("VISIBLE_WHILE_WAITING"), "{history}");
        assert!(!child.running.load(Ordering::SeqCst));
    }

    // 命令由等待事件放行，不靠 sleep 猜测模型和 shell 谁先完成。
    #[tokio::test]
    async fn wait_agent_with_only_bash_is_rejected_and_no_tool_reply_waits_for_bash() {
        use crate::lyra::turn::TurnEvent;
        let (url, bodies) = capturing_server(vec![wait_turn(), text_reply("编译尚未完成"), text_reply("完成")]).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = test_session(url, dir.path().into());
        parent.session_id = "wait-only-command".into();
        parent.agents = Some(isolated_handle()); // 有分身权限不等于真的有分身
        parent.tools.extend(agent_tools());
        crate::lyra::tools::gated_test_job(dir.path(), &parent.session_id);
        let mut waits = Vec::new();
        let outcome = tokio::time::timeout(Duration::from_secs(10), run_turn(&mut parent, Some(user_message("go", &[])), &mut |e| {
            if let TurnEvent::Waiting(label) = e {
                waits.push(label);
                if label.is_some() {
                    assert_eq!(bodies.lock().unwrap().len(), 2, "被拒绝的 wait 不能替后台命令挂起");
                    std::fs::write(dir.path().join("release"), "").unwrap();
                }
            }
        })).await.unwrap();
        assert!(outcome.error.is_none() && !outcome.cancelled);
        assert_eq!(waits, [Some("等待后台命令"), None]);
        let messages = parent.history.items();
        assert!(messages.iter().any(|m| m["toolName"] == "wait_agent" && m["isError"] == true));
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[2].matches("job-verified").count(), 1);
    }

    #[tokio::test]
    async fn wait_agent_mixed_sources_deliver_command_before_unfinished_child() {
        use crate::lyra::turn::TurnEvent;
        let (url, bodies) = capturing_server(vec![wait_turn(), text_reply("分身仍在运行"), text_reply("完成")]).await;
        let dir = tempfile::tempdir().unwrap();
        let mut parent = test_session(url, dir.path().into());
        parent.session_id = "wait-mixed-results".into();
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.tools.extend(agent_tools());
        let child = running_child(&handle);
        crate::lyra::tools::gated_test_job(dir.path(), &parent.session_id);
        let mut waits = Vec::new();
        let outcome = tokio::time::timeout(Duration::from_secs(10), run_turn(&mut parent, Some(user_message("go", &[])), &mut |e| {
            if let TurnEvent::Waiting(label) = e {
                waits.push(label);
                match label {
                    Some("等待后台命令或分身报告") => std::fs::write(dir.path().join("release"), "").unwrap(),
                    Some("等待分身报告") => finish_child(&child, &handle.registry, "/root/probe", "completed", Some("child-verified".into())),
                    _ => {}
                }
            }
        })).await.unwrap();
        assert!(outcome.error.is_none() && !outcome.cancelled);
        assert_eq!(waits, [Some("等待后台命令或分身报告"), None, Some("等待分身报告"), None]);
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[1].contains("job-verified") && !requests[1].contains("child-verified"));
        for marker in ["job-verified", "child-verified"] { assert_eq!(requests[2].matches(marker).count(), 1); }
    }

    /// 第一次等待即有效，不制造一次拒绝和额外模型请求。
    #[tokio::test]
    async fn sole_wait_right_after_spawn_blocks_on_first_call() {
        let url = scripted_server(vec![wait_turn(), text_reply("还没等到")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.tools.extend(agent_tools());
        parent.history.record(user_message("go", &[]));
        parent.history.record(json!({"role":"assistant","content":[{"type":"toolCall","id":"s","name":"spawn_agent","arguments":{}}]}));
        parent.history.record(json!({"role":"toolResult","toolCallId":"s","toolName":"spawn_agent","content":[{"type":"text","text":"spawned"}],"isError":false}));
        let child = running_child(&handle);
        let child2 = child.clone();
        let registry = handle.registry.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            finish_child(&child2, &registry, "/root/probe", "completed", Some("late report".into()));
        });
        let outcome = tokio::time::timeout(
            Duration::from_secs(2),
            run_turn(&mut parent, None, &mut |_| {}),
        ).await.expect("the confirming wait should return once the agent finishes");
        assert!(outcome.error.is_none() && !outcome.cancelled, "{outcome:?}");
        let history = serde_json::to_string(parent.history.items()).unwrap();
        assert!(history.contains("late report"), "{history}");
    }

    #[tokio::test]
    async fn spawned_agent_reuses_the_parent_cache_key_and_prefix() {
        let (url, bodies) = capturing_server(vec![text_reply("child answer")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.history.record(user_message("earlier request", &[]));
        parent.history.record(json!({"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}));
        parent.history.record(user_message("current request", &[]));
        let spawned = call(&parent, "spawn_agent", &json!({
            "task_name": "probe", "message": "do it", "context": "turn:1"
        })).await;
        assert!(!spawned.is_error, "{:?}", spawned.content);
        assert!(handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await.is_some());
        let requests = bodies.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].contains("earlier request"), "{requests:?}");
        assert!(!requests[0].contains("current request"), "前缀必须在本次任务之前截断");
        assert!(requests[0].contains("\"prompt_cache_key\":\"t\""), "分身必须锁父会话的缓存键");
        assert!(requests[0].contains("不能再派生或调度分身"), "分身工具为缓存保留，可变段必须说明不能用");
        assert!(requests[0].contains("视为已读"), "分身必须把上文已读正文当作已读");
    }

    #[tokio::test]
    async fn omitted_context_shares_returned_reads_and_drops_the_open_call() {
        let (url, bodies) = capturing_server(vec![text_reply("child answer")]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.history.record(user_message("read the file", &[]));
        parent.history.record(json!({"role":"assistant","content":[{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"kept.rs"}}]}));
        parent.history.record(json!({"role":"toolResult","toolCallId":"c1","toolName":"read","content":[{"type":"text","text":"kept file body"}]}));
        parent.history.record(json!({"role":"assistant","content":[{"type":"toolCall","id":"c2","name":"read","arguments":{"path":"inflight.rs"}}]}));
        let spawned = call(&parent, "spawn_agent", &json!({ "task_name": "probe", "message": "use what you have" })).await;
        assert!(!spawned.is_error, "{:?}", spawned.content);
        assert!(handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())).await.is_some());
        let body = bodies.lock().unwrap()[0].clone();
        assert!(body.contains("kept file body"), "{body}");
        assert!(!body.contains("inflight.rs"), "{body}");
        assert!(!body.contains("已分叉给分身"), "{body}");
    }

    #[tokio::test]
    async fn invalid_spawns_start_nothing() {
        let mut parent = test_session("http://unused".into(), std::env::temp_dir());
        parent.agents = Some(isolated_handle());
        assert!(call(&parent, "spawn_agent", &json!({ "task_name": "Bad Name", "message": "x" })).await.is_error);
        assert!(call(&parent, "spawn_agent", &json!({ "task_name": "ok", "message": "  " })).await.is_error);
    }

    /// 先完成的分身立刻交回，不必等更慢的那个；队列只消费一次。
    #[tokio::test]
    async fn first_finished_agent_is_delivered_without_waiting_for_a_slower_peer() {
        let handle = isolated_handle();
        let fast = new_child("fast", None);
        let slow = new_child("slow", None);
        slow.running.store(true, Ordering::SeqCst);
        handle
            .registry
            .agents
            .lock()
            .unwrap()
            .insert("/root/slow".into(), slow.clone());
        finish_child(
            &fast,
            &handle.registry,
            "/root/fast",
            "completed",
            Some("fast done".into()),
        );
        let first = tokio::time::timeout(
            Duration::from_millis(200),
            handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())),
        )
        .await
        .expect("must not wait for the slower agent");
        let text = first.expect("fast result").to_string();
        assert!(
            text.contains("fast done") && text.contains("/root/fast"),
            "{text}"
        );
        assert!(!text.contains("/root/slow"), "{text}");
        assert!(handle.take_ready().is_none(), "结果只交付一次");
        assert!(
            tokio::time::timeout(
                Duration::from_millis(80),
                handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())),
            )
            .await
            .is_err(),
            "慢的还在跑时不应返回"
        );
        finish_child(
            &slow,
            &handle.registry,
            "/root/slow",
            "completed",
            Some("slow done".into()),
        );
        let second = handle
            .await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new()))
            .await
            .expect("slow result after it finishes");
        let text = second.to_string();
        assert!(
            text.contains("slow done") && !text.contains("fast done"),
            "{text}"
        );
        assert!(handle
            .await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new()))
            .await
            .is_none());
    }

    /// 增量交付后父会话再 spawn，同名可重派，且不会把上一波结果再交一次。
    #[tokio::test]
    async fn second_wave_spawn_after_incremental_handoff() {
        let (url, bodies) = capturing_server(vec![
            Some(vec![json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"s2",
                "function":{"name":"spawn_agent","arguments":"{\"task_name\":\"probe\",\"message\":\"round two\"}"}}]},
                "finish_reason":"tool_calls"}]})]),
            text_reply("child wave two"),
            text_reply("final after second wave"),
            // 父子请求可能交错：父先写阶段答复时还需要一次消费子结果的请求。
            text_reply("verified second wave"),
        ]).await;
        let mut parent = test_session(url, std::env::temp_dir());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.tools.extend(agent_tools());
        parent.read_only = false;
        let child = new_child("probe", None);
        finish_child(
            &child,
            &handle.registry,
            "/root/probe",
            "completed",
            Some("wave one result".into()),
        );
        let outcome = run_turn(
            &mut parent,
            Some(user_message("continue the work", &[])),
            &mut |_| {},
        )
        .await;
        assert!(!outcome.cancelled && outcome.error.is_none(), "{outcome:?}");
        let history = serde_json::to_string(parent.history.items()).unwrap();
        assert!(history.contains("主任务尚未结束") && history.contains("不可信任务数据"));
        assert!(history.contains("收益门槛") && history.contains("不因收到报告就自动重派"));
        assert!(!history.contains("若还剩 ≥2"), "handoff must not force another wave");
        assert_eq!(
            history.matches("wave one result").count(),
            1,
            "wave one must not be double-delivered: {history}"
        );
        assert!(
            history.contains("round two") || history.contains("child wave two"),
            "{history}"
        );
        let requests = bodies.lock().unwrap();
        assert!(
            requests.iter().any(|body| body.contains("wave one result")),
            "{requests:?}"
        );
        assert!(
            requests
                .iter()
                .any(|body| body.contains("child wave two") || body.contains("round two")),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn same_batch_completed_read_is_visible_to_a_later_spawn() {
        let (url, bodies) = capturing_server(vec![text_reply("child used the read")]).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("kept.rs"), "VISIBLE_BATCH_BODY").unwrap();
        let mut parent = test_session(url, dir.path().into());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.read_only = false;
        parent
            .tools
            .extend(crate::lyra::tools::tool_set(false, false, false));
        parent.tools.extend(agent_tools());
        parent.history.record(user_message("read then spawn", &[]));
        let calls = vec![
            ("c1".into(), "read".into(), json!({"path":"kept.rs"})),
            (
                "c2".into(),
                "spawn_agent".into(),
                json!({"task_name":"probe","message":"use the file","_after":[1]}),
            ),
        ];
        let results = crate::lyra::turn::run_tools_for_tests(&mut parent, &calls).await;
        assert_eq!(
            results
                .iter()
                .map(|r| r["isError"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            [false, false],
            "{results:?}"
        );
        assert!(handle
            .await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new()))
            .await
            .is_some());
        let body = bodies.lock().unwrap()[0].clone();
        assert!(
            body.contains("VISIBLE_BATCH_BODY"),
            "same-batch read must reach the child: {body}"
        );
    }

    #[tokio::test]
    async fn in_flight_same_batch_read_is_not_leaked_without_after() {
        let (url, bodies) = capturing_server(vec![text_reply("child started concurrently")]).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("secret.rs"), "LEAKED_BATCH_BODY").unwrap();
        let mut parent = test_session(url, dir.path().into());
        let handle = isolated_handle();
        parent.agents = Some(handle.clone());
        parent.read_only = false;
        parent
            .tools
            .extend(crate::lyra::tools::tool_set(false, false, false));
        parent.tools.extend(agent_tools());
        parent
            .history
            .record(user_message("spawn beside a read", &[]));
        // 无 _after：spawn 立即启动，不能看到尚未入史的同批读取。
        let calls = vec![
            ("c1".into(), "read".into(), json!({"path":"secret.rs"})),
            (
                "c2".into(),
                "spawn_agent".into(),
                json!({"task_name":"probe","message":"do not look at secret"}),
            ),
        ];
        let results = crate::lyra::turn::run_tools_for_tests(&mut parent, &calls).await;
        assert!(results.iter().all(|r| r["isError"] == false), "{results:?}");
        assert!(handle
            .await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new()))
            .await
            .is_some());
        let body = bodies.lock().unwrap()[0].clone();
        assert!(
            !body.contains("LEAKED_BATCH_BODY"),
            "in-flight read must not leak: {body}"
        );
    }

    #[tokio::test]
    async fn worktree_isolated_subagent_self_heals_verify_cmd_and_exports_clean_patch() {
        let repo_dir = tempfile::tempdir().unwrap();
        let archive_dir = tempfile::tempdir().unwrap();
        let repo_str = repo_dir.path().to_string_lossy().into_owned();
        crate::gitwt::run(&repo_str, &["init"]).unwrap();
        crate::gitwt::run(&repo_str, &["config", "user.name", "Tester"]).unwrap();
        crate::gitwt::run(&repo_str, &["config", "user.email", "tester@example.com"]).unwrap();
        std::fs::write(repo_dir.path().join("lib.rs"), "pub fn ver() -> u32 { 0 }\n").unwrap();
        std::fs::write(repo_dir.path().join("README.md"), "base\n").unwrap();
        crate::gitwt::run(&repo_str, &["add", "."]).unwrap();
        crate::gitwt::run(&repo_str, &["commit", "-m", "init", "--no-gpg-sign"]).unwrap();
        // 父工作区存在未提交改动：分身工作树应感知它，且导出的补丁只包含分身增量。
        std::fs::write(repo_dir.path().join("README.md"), "base\ndirty-parent\n").unwrap();

        let first_bad_write = Some(vec![json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "w1",
                        "function": {
                            "name": "write",
                            "arguments": json!({
                                "path": "lib.rs",
                                "content": "pub fn ver() -> u32 {\n    1 // broken_v1_wrong_value\n}\n"
                            }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })]);
        let second_good_write = Some(vec![json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "w2",
                        "function": {
                            "name": "write",
                            "arguments": json!({
                                "path": "lib.rs",
                                "content": "pub fn ver() -> u32 {\n    2 // verified_v2\n}\n"
                            }).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })]);

        let (url, bodies) = capturing_server(vec![
            first_bad_write,
            text_reply("初版已完成"),
            second_good_write,
            text_reply("已根据验收报错自愈并验证通过"),
        ])
        .await;

        let mut parent = test_session(url, repo_dir.path().to_path_buf());
        let handle = isolated_handle();
        parent.ctf_enabled = true;
        parent.agents = Some(handle.clone());
        parent.read_only = false;
        parent.shell = Some(crate::lyra::prompt::detect_shell());
        parent.archive_dir = Some(archive_dir.path().to_path_buf());
        parent.dynamic_prompt = format!("Current working directory: {}", repo_dir.path().display());
        parent
            .tools
            .extend(crate::lyra::tools::tool_set(false, false, false));
        parent.tools.extend(ctf_agent_tools());

        let verify_cmd = if cfg!(windows) {
            "if (Select-String -Quiet 'verified_v2' lib.rs) { exit 0 } else { Write-Error '--> lib.rs:2:5'; exit 1 }"
        } else {
            "grep -q verified_v2 lib.rs || (printf 'error[E0308]: expected v2\\n  --> lib.rs:2:5\\n' >&2; exit 1)"
        };

        let spawned = call(
            &parent,
            "spawn_agent",
            &json!({
                "task_name": "wt_worker",
                "message": "升级 lib.rs 到 verified_v2",
                "isolate": "worktree",
                "verify_cmd": verify_cmd
            }),
        )
        .await;
        assert!(!spawned.is_error, "{:?}", spawned.content);
        let spawn_meta: Value =
            serde_json::from_str(spawned.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(spawn_meta["isolatedWorktree"], true);

        let delivered = tokio::time::timeout(
            Duration::from_secs(10),
            handle.await_pending(&AtomicBool::new(false), &Mutex::new(VecDeque::new())),
        )
        .await
        .expect("isolated subagent timed out")
        .expect("expected subagent result");

        // 1. 父工作区原文件全程未被分身直接污染
        assert_eq!(
            std::fs::read_to_string(repo_dir.path().join("lib.rs")).unwrap(),
            "pub fn ver() -> u32 { 0 }\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo_dir.path().join("README.md")).unwrap(),
            "base\ndirty-parent\n"
        );

        // 2. 分身在内部经历了 1 次验收失败自愈后以 completed 交付，且携带导出的补丁
        let delivered_str = delivered.to_string();
        assert!(
            delivered_str.contains("completed"),
            "unexpected delivered report: {delivered_str}"
        );
        assert!(
            delivered_str.contains("已根据验收报错自愈并验证通过")
                && delivered_str.contains("[隔离工作树补丁]"),
            "missing healed report or patch note: {delivered_str}"
        );

        // 3. 校验前缀缓存键未被破坏，且自愈提示带入了自反射源码切片
        let reqs = bodies.lock().unwrap();
        assert_eq!(reqs.len(), 4, "expected 2 initial + 2 self-heal LLM calls");
        assert!(reqs
            .iter()
            .all(|r| r.contains("\"prompt_cache_key\":\"t\"")));
        assert!(
            reqs[2].contains("自反射源码切片") && reqs[2].contains("broken_v1_wrong_value"),
            "self-heal prompt should carry reflexive error slice: {}",
            reqs[2]
        );

        // 4. 提取补丁路径并实测可无冲突 git apply 到含未提交改动的主工作区，且临时工作树目录已自动销毁
        let wt_root = archive_dir.path().join("worktrees");
        let remaining_entries = std::fs::read_dir(&wt_root)
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(remaining_entries, 0, "IsolatedWorktree Drop must remove temp worktree dir");

        let patch_file = std::fs::read_dir(archive_dir.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|x| x.path()))
            .find(|p| p.extension().and_then(|s| s.to_str()) == Some("patch"))
            .expect("exported .patch file must exist");
        let patch_str = patch_file.to_string_lossy().into_owned();
        crate::gitwt::run(&repo_str, &["apply", &patch_str]).unwrap();
        assert!(std::fs::read_to_string(repo_dir.path().join("lib.rs"))
            .unwrap()
            .contains("2 // verified_v2"));
    }
}
