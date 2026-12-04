//! 基础工具：read / bash / edit / write + polaris。
//! polaris 始终进程内 Rust 直连，无 Node 依赖；学习增强
//! 是锦上添花：edit 反馈/settle 发往全局 context service（不在则静默丢弃），
//! 反馈响应顺带回全局模型快照注入本地，使本地检索的 blend 排序与全局模型一致。

use crate::lyra::prompt::{
    clamp_tool_output_text, govern_tool_text, POLARIS_OUTPUT_MAX_BYTES,
    TOOL_OUTPUT_CONTEXT_MAX_BYTES,
};
use crate::lyra::{edit as native_edit, read as native_read};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static POLARIS_TOOL: std::sync::LazyLock<Value> = std::sync::LazyLock::new(||
    serde_json::from_str(include_str!("../../../scripts/polaris-tool.json")).expect("bundled Polaris definition"));

const READ_DESCRIPTION: &str = "读取文件内容。支持 offset（起始行，1 起始）与 limit（行数）分段读取；返回 `行号|内容` 格式的带行号文本与 hasMore/nextOffset 等分段信息。图片文件（png/jpg/gif/webp/bmp）直接返回图像：看本地图片用本工具，不要打开后截屏。";
const BASH_DESCRIPTION: &str = "在 shell 中执行命令并返回 stdout/stderr。命令在会话工作目录下运行；长任务请设置 timeout（秒，默认 120，最大 600）。超过 10 秒仍未结束的命令会转到后台并返回 jobId，且不阻塞：发出那一轮就同轮带上不依赖它的短活，拿到 jobId 后先做别的。jobId 是命令不是分身，不要为它调用 wait_agent 或用 bash_poll 空等。没有其它工作时简述进度，不调用工具；运行时会在原任务内等结果、再续做。detach=true 表示长驻服务，不等待也不交付。（后台仍受 timeout 总时长限制，会话取消时一并终止）。编译/测试/安装等长命令不要接 Select-String/grep/findstr 等过滤管道：会吞掉进度和“等待文件锁”等提示，运行中界面只能看到空白；先用 cargo check 等快速检查确认能编译，测试按模块名过滤（如 cargo test --lib 模块名）。SSE/流式端点禁止用 Invoke-WebRequest(...).Content 等缓冲完整响应的方式探测，须有界读取流。列文件优先 `rg --files`、搜内容优先 `rg`（Windows/PowerShell 下同样在 PATH 上），比 `grep -r` / `Get-ChildItem -Recurse` 对仓库根递归快得多。";
const BASH_POLL_DESCRIPTION: &str = "立即查看后台任务是否已结束，不会等待。可交付任务仍在跑就不要再调：本轮若只有 bash_poll 且任务仍运行，运行时在同一任务内静默等待，不产生模型请求；结果到达后继续本任务，不另开一轮。已结束则返回输出与退出码。detach 的长驻任务只返回当前输出，不会自动交回。记录在 timeout 后再保留 60 秒。";
const EDIT_DESCRIPTION: &str = "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. If two changes affect the same block or nearby lines, merge them into one edit instead of emitting overlapping edits. Do not include large unchanged regions just to connect distant changes.";
const WRITE_DESCRIPTION: &str =
    "创建或覆盖文件（自动创建父目录）。仅用于新文件或整体重写；局部修改用 edit。";

#[derive(Clone)]
pub struct Tool {
    pub name: &'static str,
    pub description: String,
    pub parameters: Value,
}

fn schema(value: Value) -> Value {
    value
}

pub fn tool_set(
    read_only: bool,
    polaris: bool,
    auto_change_project: bool,
) -> Vec<Tool> {
    let mut tools = Vec::new();
    if auto_change_project {
        tools.push(Tool {
            name: "change_working_directory",
            description: "改变本会话后续工具调用的工作目录，并通知 Nova 切换到已有项目或自动创建项目。相对路径基于当前工作目录解析；目录必须已存在。请单独调用，不要与依赖新目录的工具并行调用。".into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "新的工作目录（相对当前工作目录或绝对路径）" }
                },
                "required": ["path"]
            })),
        });
    }
    if polaris {
        tools.push(Tool {
            name: "polaris",
            description: POLARIS_TOOL["description"].as_str().unwrap().into(),
            parameters: POLARIS_TOOL["inputSchema"].clone(),
        });
    }
    tools.push(Tool {
        name: "read",
        description: READ_DESCRIPTION.into(),
        parameters: schema(json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "文件路径（相对会话工作目录或绝对路径）" },
                "offset": { "type": "integer", "minimum": 1, "description": "起始行（1 起始），默认 1" },
                "limit": { "type": "integer", "minimum": 1, "description": "读取行数，默认 2000" }
            },
            "required": ["path"]
        })),
    });
    if !read_only {
        for desktop in crate::jianlai_tools::definitions() {
            tools.push(Tool { name: desktop["name"].as_str().unwrap(), description: desktop["description"].as_str().unwrap().into(), parameters: schema(desktop["parameters"].clone()) });
        }
        let employee = crate::employee::tool_definition();
        tools.push(Tool { name: "employee", description: employee["description"].as_str().unwrap().into(), parameters: schema(employee["inputSchema"].clone()) });
        let vault = crate::vault::tool_definition();
        tools.push(Tool { name: "vault", description: vault["description"].as_str().unwrap().into(), parameters: schema(vault["inputSchema"].clone()) });
        for browser in crate::browser::tools::definitions() {
            tools.push(Tool { name: browser["name"].as_str().unwrap(), description: browser["description"].as_str().unwrap().into(), parameters: schema(browser["parameters"].clone()) });
        }
        for definition in crate::image_generation::tool_definitions() {
            tools.push(Tool {
                name: if definition["name"] == "edit_image" { "edit_image" } else { "generate_image" },
                description: definition["description"].as_str().unwrap().into(),
                parameters: schema(definition["inputSchema"].clone()),
            });
        }
        tools.push(Tool {
            name: "bash",
            description: BASH_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "要执行的 shell 命令" },
                    "timeout": { "type": "integer", "description": "超时秒数，默认 120，最大 600" },
                    "detach": { "type": "boolean", "description": "true = 转后台后不自动交付结果（长驻服务）；默认在任务结束后自动交回，无需 bash_poll" }
                },
                "required": ["command"]
            })),
        });
        tools.push(Tool {
            name: "bash_poll",
            description: BASH_POLL_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "job_id": { "type": "integer", "description": "bash 返回的 jobId" },
                    "wait": { "type": "integer", "description": "已忽略：poll 立即返回，不会等待。任务结束后运行时会自动交回结果" }
                },
                "required": ["job_id"]
            })),
        });
        tools.push(Tool {
            name: "edit",
            description: EDIT_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to edit (relative or absolute)" },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "description": "One or more targeted replacements. Each edit is matched against the original file, not incrementally. Do not include overlapping or nested edits. If two changes touch the same block or nearby lines, merge them into one edit instead.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": { "type": "string", "description": "Exact text for one targeted replacement. It must be unique in the original file and must not overlap with any other edits[].oldText in the same call." },
                                "newText": { "type": "string", "description": "Replacement text for this targeted edit." }
                            },
                            "required": ["oldText", "newText"]
                        }
                    }
                },
                "required": ["path", "edits"]
            })),
        });
        tools.push(Tool {
            name: "write",
            description: WRITE_DESCRIPTION.into(),
            parameters: schema(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            })),
        });
    }

    tools
}

/// 工具执行结果：内容块列表 + details（归档信息等）。
pub struct ToolOutcome {
    pub content: Vec<Value>,
    pub details: Option<Value>,
    pub is_error: bool,
}

impl ToolOutcome {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        ToolOutcome {
            content: if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![json!({ "type": "text", "text": text })]
            },
            details: None,
            is_error: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        ToolOutcome {
            content: vec![json!({ "type": "text", "text": message.into() })],
            details: None,
            is_error: true,
        }
    }

    fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

fn resolve_path(root: &Path, input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn text_of(value: &Value) -> String {
    value
        .get("content")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// 应用 Reasonix 工具结果治理：超限归档 + 首尾截断 + OpenAI 硬上限。
// Keep browser JSON parseable; shed repeated DOM detail before IDs and decisions.
pub(crate) fn compact_browser_result(value: &Value, max_bytes: usize) -> String {
    fn bounded(value: &Value, limit: usize, key: &str) -> Value {
        match value {
            Value::Object(map) => {
                let mut out: serde_json::Map<String, Value> = map.iter().map(|(k,v)| (k.clone(), bounded(v,limit,k))).collect();
                if let Some(rows) = out.get("rows").and_then(Value::as_array) {
                    let count = rows.len();
                    if map.get("rows").and_then(Value::as_array).is_some_and(|r| r.len() > count) {
                        out.insert("returnedRows".into(), json!(count));
                        out.insert("previewTruncated".into(), json!(true));
                    }
                }
                if ["items","text","headings","elements"].iter().any(|key| out.get(*key) != map.get(*key)) {
                    out.insert("inlineTruncated".into(), json!(true));
                }
                Value::Object(out)
            }
            Value::Array(values) => {
                let count = match key {
                    "items" | "headings" | "canvases" => limit / 100,
                    "rows" => (limit / 400).max(1),
                    _ => values.len(),
                };
                Value::Array(values.iter().take(count).map(|v| bounded(v,limit,if key == "rows" { "cells" } else { key })).collect())
            }
            Value::String(text) if key == "elements" && text.chars().count() > limit => {
                let mut kept = String::new();
                for line in text.lines() {
                    if !kept.is_empty() && kept.chars().count() + line.chars().count() + 1 > limit {
                        break;
                    }
                    if !kept.is_empty() { kept.push('\n'); }
                    kept.push_str(line);
                    if kept.chars().count() >= limit { break; }
                }
                json!(format!("{kept}\n…[compacted]"))
            }
            Value::String(text) if matches!(key,"text" | "name" | "region" | "action" | "evidence") && text.chars().count() > limit =>
                json!(format!("{}…[compacted]",text.chars().take(limit).collect::<String>())),
            _ => value.clone(),
        }
    }
    let mut limit = 4000;
    loop {
        let mut compact = bounded(value,limit,"");
        compact["contextCompacted"] = json!(true);
        compact["nextRead"] = json!("Bounded preview: missing targets or rows are not absent. Use browser_view(query=...), jianlai_view(filter=...), documentPath or archivedToolOutput for exact evidence. Verify date, region and table sort independently; chart metric selection is not table sorting.");
        let text = compact.to_string();
        if text.len() <= max_bytes { return text; }
        if limit <= 125 {
            // ponytail: exceptionally large metadata falls back to identifiers and run decisions;
            // full evidence is archived, never represented as a complete observation.
            let mut fallback = json!({"contextCompacted":true,"evidenceOmitted":true,
                "nextRead":"Read archivedToolOutput/documentPath before judging task completion."});
            for key in ["status","ok","tab","url","title","snapshotId","basedOnSnapshotId","documentPath","archivedToolOutput",
                "images","coordinateSpace","tabTag","browserId","completed","completedActions","actions","verification","vision","steps","altairRun",
                "overlay","scrollHint","reason","inputAttempted","error","nextCall","nextArguments","nextTool"] {
                if let Some(value) = compact.get(key) { fallback[key] = value.clone(); }
            }
            return fallback.to_string();
        }
        limit /= 2;
    }
}

/// Slim visual tool `details` down to compact structured metadata so large DOM/eval payloads
/// are never duplicated into History RAM, `rollout.jsonl`, or frontend IPC events.
fn slim_visual_details(details: Value) -> Value {
    let Some(map) = details.as_object() else { return details };
    const KEEP_KEYS: &[&str] = &[
        "images",
        "imagePath",
        "snapshotId",
        "basedOnSnapshotId",
        "coordinateSpace",
        "archivedToolOutput",
        "originalBytes",
        "status",
        "ok",
        "unchanged",
        "delta",
        "url",
        "title",
        "windowId",
        "tab",
        "tabTag",
        "browserId",
        "completed",
        "completedActions",
        "inputAttempted",
        "verification",
        "error",
        "nextCall",
        "nextArguments",
        "nextTool",
    ];
    let mut out = serde_json::Map::new();
    for key in KEEP_KEYS {
        if let Some(v) = map.get(*key) {
            out.insert((*key).into(), v.clone());
        }
    }
    Value::Object(out)
}

pub(crate) fn govern(
    mut outcome: ToolOutcome,
    name: &str,
    call_id: &str,
    archive_dir: Option<&Path>,
) -> ToolOutcome {
    let is_visual = crate::browser::tools::is_tool(name) || crate::jianlai_tools::is_tool(name);
    let text = text_of(&json!({ "content": outcome.content }));
    let max_bytes = if name == "polaris" {
        POLARIS_OUTPUT_MAX_BYTES
    } else {
        TOOL_OUTPUT_CONTEXT_MAX_BYTES
    };
    if text.len() <= max_bytes {
        if is_visual {
            outcome.details = outcome.details.map(slim_visual_details);
        }
        return outcome;
    }
    let (mut governed, archive_path, original_bytes) =
        govern_tool_text(&text, max_bytes, archive_dir, call_id, name);
    if is_visual {
        if let Ok(mut value) = serde_json::from_str::<Value>(&text) {
            if value.is_object() {
                value["archivedToolOutput"] = json!(archive_path);
                governed = compact_browser_result(&value, max_bytes);
            }
        }
    }
    let mut details = outcome.details.unwrap_or_else(|| json!({}));
    if is_visual {
        details = slim_visual_details(details);
    }
    if let Some(path) = archive_path {
        details["archivedToolOutput"] = json!(path);
    }
    details["originalBytes"] = json!(original_bytes);
    let mut content: Vec<Value> = vec![json!({ "type": "text", "text": governed })];
    content.extend(
        outcome
            .content
            .into_iter()
            .filter(|part| part.get("type").and_then(Value::as_str) != Some("text")),
    );
    ToolOutcome {
        content,
        details: Some(details),
        is_error: outcome.is_error,
    }
}

/// 进程树守卫：bash future 被取消（abort）丢弃时，同步强杀整棵进程树，
/// 避免进程内模式下孤儿 shell 及其孙进程泄漏（等价于子进程模式的 kill 语义）。
struct PidGuard(Option<u32>);

impl PidGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            crate::acp::kill_process_tree(pid);
        }
    }
}

// 高级设置「PowerShell UTF-8 输出」开启时，为 PowerShell 命令加一次性前缀，把该子进程
// 控制台输出切到 UTF-8，避免 GBK(cp936) 与 UTF-8 解码错配乱码。赋值给 $null，不污染 stdout。
const POWERSHELL_UTF8_PREFIX: &str =
    "$null = ([Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)); ";

fn apply_powershell_utf8(command: String, shell: &crate::lyra::prompt::ShellConfig) -> String {
    use crate::lyra::prompt::ShellKind;
    if shell.kind != ShellKind::PowerShell || command.trim().is_empty() {
        return command;
    }
    let settings = crate::settings::Settings::load(&crate::lyra::config::nova_root());
    if !settings.powershell_utf8_enabled {
        return command;
    }
    format!("{POWERSHELL_UTF8_PREFIX}{command}")
}

fn capture_bash_pipe<R>(
    mut pipe: Option<R>,
) -> (Arc<std::sync::Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let output = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = output.clone();
    let task = tokio::spawn(async move {
        let Some(mut pipe) = pipe.take() else {
            return;
        };
        let mut chunk = [0u8; 8192];
        loop {
            use tokio::io::AsyncReadExt;
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => captured.lock().unwrap().extend_from_slice(&chunk[..read]),
            }
        }
    });
    (output, task)
}

// 子孙进程可能逃出进程树清理并继续持有 stdout/stderr。只给正常输出一个短暂排空窗口，
// 随后关闭本进程的读取端，不能让工具收尾无限等待 EOF。
async fn drain_bash_pipes(
    read_out: &mut tokio::task::JoinHandle<()>,
    read_err: &mut tokio::task::JoinHandle<()>,
) {
    const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(1);
    if tokio::time::timeout(DRAIN_GRACE, async {
        let _ = tokio::join!(&mut *read_out, &mut *read_err);
    })
    .await
    .is_err()
    {
        read_out.abort();
        read_err.abort();
    }
}

// 运行中只回传各管道输出尾部，避免长命令在界面上像卡死；最终结果仍走完整输出。
fn bash_progress_tail(outputs: [&Arc<std::sync::Mutex<Vec<u8>>>; 2]) -> (usize, String) {
    const TAIL_BYTES: usize = 4096;
    const TAIL_LINES: usize = 20;
    let mut total = 0;
    let mut text = String::new();
    for output in outputs {
        let output = output.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        total += output.len();
        let chunk = String::from_utf8_lossy(&output[output.len().saturating_sub(TAIL_BYTES)..]);
        let lines: Vec<&str> = chunk.lines().collect();
        for line in &lines[lines.len().saturating_sub(TAIL_LINES)..] {
            text.push_str(line);
            text.push('\n');
        }
    }
    (total, text)
}

fn captured_bash_output(output: &Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<u8> {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 前台等待多久后把命令交给后台（等价 Codex 的 yield_time_ms）。
const BASH_YIELD_SECS: u64 = 10;
/// 过了 timeout 之后后台记录再留一会儿，供最后一次 poll 取回输出。
const BASH_JOB_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

/// 后台 bash 任务：前台等待到期后不 drop 子进程，把整棵进程树连同输出缓冲留在表里。
/// 可交付任务由回合结束后的 watch 交回；poll 只用来看一眼。读管道的 task 本来就独立 spawn，主函数返回后仍在写缓冲。
/// 已到 deadline 或会话取消时停止整个 job 的两个原因；poll 时据此选收尾文案。
struct BashFlags {
    /// 已到 timeout 被强杀，poll 时按超时收尾而不是当正常退出。
    expired: AtomicBool,
    /// 所在会话已取消，poll 时按取消收尾。
    cancelled: AtomicBool,
    /// 用户只停止了这个后台任务；结果仍须交回模型。
    manually_stopped: AtomicBool,
    /// job 已收尾/移除；watchdog 不得再按 pid 强杀（pid 可能已被复用）。
    dropped: AtomicBool,
}

struct BashRun {
    child: tokio::process::Child,
    guard: PidGuard,
    stdout: Arc<std::sync::Mutex<Vec<u8>>>,
    stderr: Arc<std::sync::Mutex<Vec<u8>>>,
    read_out: tokio::task::JoinHandle<()>,
    read_err: tokio::task::JoinHandle<()>,
    started_at: u64,
    timeout_secs: u64,
    /// 原 timeout 的终点：转后台后仍然有效，后台任务不延长 timeout。
    deadline: std::time::Instant,
    session: String,
    /// false = 模型显式 detach 的长驻服务：收尾时不自动等待交付。
    waitable: bool,
    flags: Arc<BashFlags>,
}

impl Drop for BashRun {
    fn drop(&mut self) {
        self.flags.dropped.store(true, Ordering::SeqCst);
    }
}

enum Wait {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    Yielded,
    TimedOut,
}

enum Completion {
    Exited(std::io::Result<std::process::ExitStatus>),
    Cancelled,
    TimedOut,
}

impl BashRun {
    fn remaining(&self) -> std::time::Duration {
        self.deadline
            .saturating_duration_since(std::time::Instant::now())
    }

    /// 进程已退出就回收并解除守卫，避免 drop 时对可能被复用的 pid 再发 kill。
    fn reap_if_exited(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            self.guard.disarm();
        }
    }

    fn kill(&mut self) {
        if let Some(pid) = self.guard.0.take() {
            crate::acp::kill_process_tree(pid);
        }
        let _ = self.child.start_kill();
    }

    /// 轮询等待：到 yield_at 交还控制权（进程继续跑），到 hard_at 判超时。
    async fn wait_until(
        &mut self,
        yield_at: std::time::Duration,
        hard_at: std::time::Duration,
        cancelled: Option<&Arc<AtomicBool>>,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Wait {
        let started = std::time::Instant::now();
        let (mut ticks, mut last_total, mut last_text) = (0u32, 0usize, String::new());
        let mut quiet_since = std::time::Instant::now();
        loop {
            tokio::select! {
                result = self.child.wait() => return Wait::Exited(result),
                _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {
                    if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                        return Wait::Cancelled;
                    }
                    ticks += 1;
                    // 约每秒回传一次输出尾部；长时间无输出时附提示，便于区分编译中/等锁/卡死。
                    if let Some(progress) = progress.filter(|_| ticks % 20 == 0) {
                        let (total, mut text) = bash_progress_tail([&self.stdout, &self.stderr]);
                        if total != last_total {
                            (last_total, quiet_since) = (total, std::time::Instant::now());
                        }
                        let quiet = quiet_since.elapsed().as_secs();
                        if quiet >= 15 {
                            text.push_str(&format!("（{quiet} 秒无新输出）"));
                        }
                        if text != last_text {
                            progress(text.clone());
                            last_text = text;
                        }
                    }
                    let elapsed = started.elapsed();
                    if elapsed >= hard_at {
                        return Wait::TimedOut;
                    }
                    if elapsed >= yield_at {
                        return Wait::Yielded;
                    }
                }
            }
        }
    }

    /// 收尾：结束/取消/超时后清理进程树、排空管道并组装结果文本。
    async fn finish(mut self, wait: Wait) -> Result<(String, i32, u64, u64), String> {
        let ended_at = crate::lyra::history::now_ms();
        let completion = match wait {
            Wait::Exited(result) => {
                self.guard.disarm();
                Completion::Exited(result)
            }
            Wait::Cancelled => {
                self.kill();
                Completion::Cancelled
            }
            // Yielded 走转后台路径，不会进 finish。
            Wait::TimedOut | Wait::Yielded => {
                self.kill();
                Completion::TimedOut
            }
        };
        if matches!(&completion, Completion::Cancelled | Completion::TimedOut) {
            // kill/reap 也必须有界；遗漏的后代进程可能仍持有管道句柄。
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), self.child.wait()).await;
        }
        drain_bash_pipes(&mut self.read_out, &mut self.read_err).await;
        let output_stdout = captured_bash_output(&self.stdout);
        let output_stderr = captured_bash_output(&self.stderr);
        let status = match completion {
            Completion::Exited(result) => result.map_err(|e| format!("执行命令失败：{e}"))?,
            Completion::Cancelled => return Err(cancel_message(&output_stdout, &output_stderr)),
            Completion::TimedOut => {
                return Err(timeout_message(
                    self.timeout_secs,
                    &output_stdout,
                    &output_stderr,
                ));
            }
        };
        let mut text = String::new();
        text.push_str(&String::from_utf8_lossy(&output_stdout));
        if !output_stderr.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&String::from_utf8_lossy(&output_stderr));
        }
        let code = status.code().unwrap_or(-1);
        if code != 0 {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("Command exited with code {code}"));
        }
        Ok((
            if text.trim().is_empty() {
                "(no output)".into()
            } else {
                text
            },
            code,
            self.started_at,
            ended_at,
        ))
    }
}

fn bash_jobs() -> &'static std::sync::Mutex<std::collections::HashMap<u64, BashRun>> {
    static JOBS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, BashRun>>> =
        std::sync::OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn spawn_bash(
    root: &Path,
    shell: &crate::lyra::prompt::ShellConfig,
    command: &str,
    timeout_secs: u64,
    session: &str,
) -> Result<BashRun, String> {
    use crate::lyra::prompt::ShellKind;
    let timeout_secs = timeout_secs.clamp(1, 600);
    let command = apply_powershell_utf8(command.to_string(), shell);
    let mut process = match shell.kind {
        ShellKind::PowerShell => {
            let mut p = tokio::process::Command::new(&shell.program);
            p.arg("-c").arg(&command);
            p
        }
        ShellKind::Bash => {
            let mut p = tokio::process::Command::new(&shell.program);
            p.arg("-c").arg(&command);
            p
        }
    };
    process
        .current_dir(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null())
        // future 被 drop 时至少强杀直接子进程并交由运行时回收；整棵树由 PidGuard 兜底。
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        // 独立进程组：超时/取消时整组 SIGKILL，孙进程一并清理（kill_process_tree 依赖此约定）。
        process.process_group(0);
    }
    #[cfg(windows)]
    {
        // 避免 Windows 下弹出控制台窗口
        process.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = process
        .spawn()
        .map_err(|e| format!("启动 shell 失败：{e}"))?;
    let started_at = crate::lyra::history::now_ms();
    let guard = PidGuard(child.id());
    let (output_stdout, read_out) = capture_bash_pipe(child.stdout.take());
    let (output_stderr, read_err) = capture_bash_pipe(child.stderr.take());
    Ok(BashRun {
        child,
        guard,
        stdout: output_stdout,
        stderr: output_stderr,
        read_out,
        read_err,
        started_at,
        timeout_secs,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs),
        session: session.to_string(),
        waitable: true,
        flags: Arc::new(BashFlags {
            expired: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            manually_stopped: AtomicBool::new(false),
            dropped: AtomicBool::new(false),
        }),
    })
}

enum BashDone {
    Finished {
        text: String,
        code: i32,
        started_at: u64,
        ended_at: u64,
    },
    Background {
        id: u64,
        text: String,
    },
}

/// 转后台：不 disarm、不 drain，读管道的 task 继续往缓冲里写；剩余 timeout 到点或所在会话被取消时
/// 由 watchdog 强杀整棵树，避开模型起了长任务却再也不 poll 时留孤儿进程。
// shortcut: watchdog 按 pid 强杀，与收尾存在微秒级竞态（pid 可能已被复用），与 PidGuard 同类。
fn detach_bash(mut run: BashRun, cancelled: Option<Arc<AtomicBool>>, waitable: bool) -> u64 {
    run.waitable = waitable;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    let flags = run.flags.clone();
    let pid = run.guard.0;
    let remaining = run.remaining();
    tokio::spawn(async move {
        match cancelled {
            Some(cancel) => {
                tokio::select! {
                    _ = tokio::time::sleep(remaining) => flags.expired.store(true, Ordering::SeqCst),
                    _ = crate::lyra::provider::wait_cancelled(&cancel) => {
                        flags.cancelled.store(true, Ordering::SeqCst)
                    }
                }
            }
            None => {
                tokio::time::sleep(remaining).await;
                flags.expired.store(true, Ordering::SeqCst);
            }
        }
        if flags.dropped.load(Ordering::SeqCst) {
            return;
        }
        if let Some(pid) = pid {
            crate::acp::kill_process_tree(pid);
        }
    });
    let mut jobs = bash_jobs()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = std::time::Instant::now();
    // 惰性清理过期记录；进程已退出的先 reap 再 drop，避免对可能复用的 pid 再发 kill。
    jobs.retain(|_, job| {
        if now < job.deadline + BASH_JOB_KEEP {
            return true;
        }
        job.reap_if_exited();
        false
    });
    jobs.insert(id, run);
    id
}

#[cfg(test)]
pub(super) fn gated_test_job(cwd: &Path, session: &str) -> u64 {
    let shell = crate::lyra::prompt::detect_shell();
    let command = match shell.kind {
        crate::lyra::prompt::ShellKind::Bash => "while [ ! -f release ]; do sleep 0.05; done; echo job-verified",
        crate::lyra::prompt::ShellKind::PowerShell => "while (!(Test-Path release)) { Start-Sleep -Milliseconds 50 }; Write-Output job-verified",
    };
    detach_bash(spawn_bash(cwd, &shell, command, 20, session).unwrap(), None, true)
}

async fn bash_or_background(
    root: &Path,
    shell: &crate::lyra::prompt::ShellConfig,
    command: &str,
    timeout_secs: u64,
    session: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
    detach: bool,
) -> Result<BashDone, String> {
    let mut run = spawn_bash(root, shell, command, timeout_secs, session)?;
    let hard = std::time::Duration::from_secs(run.timeout_secs);
    let yield_at = hard.min(std::time::Duration::from_secs(BASH_YIELD_SECS));
    match run.wait_until(yield_at, hard, cancelled, progress).await {
        Wait::Yielded => {
            let timeout_secs = run.timeout_secs;
            let (_, tail) = bash_progress_tail([&run.stdout, &run.stderr]);
            let id = detach_bash(run, cancelled.cloned(), !detach);
            let mut text = format!(
                "命令超过 {BASH_YIELD_SECS}s 仍未结束，已转到后台：job_id={id}。{}后台仍受 timeout={timeout_secs}s 限制，到点强杀，会话被取消时同样被杀。",
                if detach {
                    "这是 detach 的长驻任务，本轮不会等它，也不会自动交付结果。"
                } else {
                    "这是后台命令，不是分身，不要为它调用 wait_agent 或轮询 bash_poll。先做独立工作；若只差命令结果，简述进度且不调用工具，运行时会静默等待并在本任务内交付。"
                }
            );
            if !tail.trim().is_empty() {
                text.push_str("\n--- 已有输出尾部 ---\n");
                text.push_str(&tail);
            }
            Ok(BashDone::Background { id, text })
        }
        wait => run.finish(wait).await.map(|(text, code, started_at, ended_at)| {
            BashDone::Finished {
                text,
                code,
                started_at,
                ended_at,
            }
        }),
    }
}

enum BashPoll {
    Running(String),
    Finished(Result<(String, i32, u64, u64), String>),
}

async fn poll_bash(session: &str, id: u64, wait_secs: u64, cancelled: Option<&Arc<AtomicBool>>) -> Result<BashPoll, String> {
    let mut run = {
        let mut jobs = bash_jobs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match jobs.get(&id) {
            None => return Err(format!("没有后台任务 {id}：可能已结束并被清理，或不属于本会话")),
            Some(job) if job.session != session => {
                return Err(format!("后台任务 {id} 不属于本会话"))
            }
            Some(_) => jobs.remove(&id).expect("job just looked up"),
        }
    };
    if run.flags.cancelled.load(Ordering::SeqCst) {
        let manual = run.flags.manually_stopped.load(Ordering::SeqCst);
        let result = run.finish(Wait::Cancelled).await.map_err(|error| {
            if manual { format!("{error}\n该任务由用户主动停止，不要自行重启。") } else { error }
        });
        return Ok(BashPoll::Finished(result));
    }
    if run.flags.expired.load(Ordering::SeqCst) {
        return Ok(BashPoll::Finished(run.finish(Wait::TimedOut).await));
    }
    // wait=0 只窥探，立即返回；带等待的调用仍不超过剩余 timeout。
    if wait_secs == 0 {
        match run.child.try_wait() {
            Ok(Some(status)) => return Ok(BashPoll::Finished(run.finish(Wait::Exited(Ok(status))).await)),
            Err(error) => return Ok(BashPoll::Finished(run.finish(Wait::Exited(Err(error))).await)),
            Ok(None) => {}
        }
        let (_, tail) = bash_progress_tail([&run.stdout, &run.stderr]);
        let notice = if run.waitable { "结果会自动交回，无需再 poll 或调用 wait_agent。" }
            else { "这是 detach 的长驻任务，不会自动等待或交付。" };
        let mut text = format!("后台任务 {id} 仍在运行。{notice}");
        if !tail.trim().is_empty() {
            text.push_str("\n--- 输出尾部 ---\n");
            text.push_str(&tail);
        }
        bash_jobs()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, run);
        return Ok(BashPoll::Running(text));
    }
    let wait = std::time::Duration::from_secs(wait_secs.clamp(1, 600)).min(run.remaining());
    let waited = run.wait_until(wait, wait, cancelled, None).await;
    // 等待期间可能被 watchdog 按超时/取消杀捧：此时退出码无意义，按原因收尾。
    let reason = if run.flags.cancelled.load(Ordering::SeqCst) {
        Some(Wait::Cancelled)
    } else if run.flags.expired.load(Ordering::SeqCst) {
        Some(Wait::TimedOut)
    } else if matches!(waited, Wait::TimedOut) {
        None
    } else {
        Some(waited)
    };
    match reason {
        Some(wait) => Ok(BashPoll::Finished(run.finish(wait).await)),
        None => {
            let (_, tail) = bash_progress_tail([&run.stdout, &run.stderr]);
            let mut text = format!("后台任务 {id} 仍在运行。它自己会跑完——现在去做别的事，别连续 poll；需要结果时再 poll 一次。");
            if !tail.trim().is_empty() {
                text.push_str("\n--- 输出尾部 ---\n");
                text.push_str(&tail);
            }
            bash_jobs()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(id, run);
            Ok(BashPoll::Running(text))
        }
    }
}

/// 仅停止所属会话的一个任务，保留结果供运行时向模型交付。
pub fn cancel_bash_job(session: &str, id: u64) -> Result<(), String> {
    let mut jobs = bash_jobs().lock().unwrap_or_else(|e| e.into_inner());
    let job = jobs.get_mut(&id).ok_or_else(|| format!("后台任务 {id} 已结束或不存在"))?;
    if job.session != session { return Err(format!("后台任务 {id} 不属于本会话")); }
    if job.flags.cancelled.load(Ordering::SeqCst) || job.flags.expired.load(Ordering::SeqCst) {
        return Err(format!("后台任务 {id} 已在停止或已超时"));
    }
    match job.child.try_wait() {
        Ok(Some(_)) => {
            job.guard.disarm();
            return Err(format!("后台任务 {id} 已结束"));
        }
        Err(error) => return Err(format!("检查后台任务 {id} 失败：{error}")),
        Ok(None) => {}
    }
    job.flags.manually_stopped.store(true, Ordering::SeqCst);
    job.flags.cancelled.store(true, Ordering::SeqCst);
    job.flags.dropped.store(true, Ordering::SeqCst);
    job.waitable = true;
    job.kill();
    Ok(())
}

/// 停止/错误/强杀统一终止所属命令；保留输出供显式查看，禁止恢复时自动交付旧结果。
pub fn cancel_bash(session: &str) {
    let mut jobs = bash_jobs().lock().unwrap_or_else(|e| e.into_inner());
    for job in jobs.values_mut().filter(|job| job.session == session) {
        job.flags.cancelled.store(true, Ordering::SeqCst);
        job.waitable = false;
        job.flags.dropped.store(true, Ordering::SeqCst);
        job.reap_if_exited();
        job.kill();
    }
}

/// 本会话所有「该等」的后台任务（id 升序 = 起命令的顺序）：detach 的长驻服务不在其列。
pub fn pending_bash_all(session: &str) -> Vec<u64> {
    let jobs = bash_jobs().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut ids: Vec<u64> = jobs
        .iter()
        .filter(|(_, job)| job.session == session && job.waitable)
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    ids
}

/// 本会话最早一个「该等」的后台任务。
pub fn pending_bash(session: &str) -> Option<u64> {
    pending_bash_all(session).first().copied()
}

/// 收尾时由运行时接手等待：模型不必用 bash_poll 空等往返。
/// 与 session::Agents::await_pending 同构：模型停止调用工具后交付后台结果。
/// 每秒一片地等：取消与 `interrupted`（用户插话）都能随时叫停，`progress` 把输出尾部推给界面。
// shortcut: 一次只交付最早的一个任务，多个并发时下一轮再取，避免一轮灌入多份大输出。
#[cfg(test)]
pub async fn await_pending_bash(
    session: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    interrupted: Option<&(dyn Fn() -> bool + Send + Sync)>,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Option<String> {
    let id = pending_bash(session)?;
    let others = pending_bash_all(session).len().saturating_sub(1);
    let note = if others == 0 {
        String::new()
    } else {
        format!("（还有 {others} 个后台任务在跑，收尾时继续交付）")
    };
    let mut last = String::new();
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst))
            || interrupted.is_some_and(|check| check())
        {
            return None;
        }
        let done = poll_bash(session, id, 1, cancelled).await;
        // 等待期间被取消：不交付，交给 turn 的取消路径。
        if cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return None;
        }
        match done {
            Ok(BashPoll::Running(text)) => {
                if text != last && !text.trim().is_empty() {
                    last = text.clone();
                    if let Some(progress) = progress {
                        progress(text);
                    }
                }
            }
            Ok(BashPoll::Finished(Ok((text, code, ..)))) => {
                return Some(format!("[后台任务 {id} 已完成] exit={code}{note}\n{text}"));
            }
            Ok(BashPoll::Finished(Err(error))) => {
                return Some(format!("[后台任务 {id} 未能取回结果] {error}"));
            }
            Err(error) => return Some(format!("[后台任务 {id} 已结束] {error}")),
        }
    }
}

fn format_bash_delivery(id: u64, others: usize, body: String) -> String {
    let note = if others == 0 {
        String::new()
    } else {
        format!("（还有 {others} 个后台任务在跑，结束后会继续交回）")
    };
    format!("[后台任务 {id} 已完成] {body}{note}")
}

/// 取走已经结束的后台任务结果，不等待仍在跑的任务。
/// 与 poll 并发时若任务已被取走，返回 None，避免重复交付。
pub async fn take_finished_bash(session: &str) -> Option<String> {
    let ids = pending_bash_all(session);
    let id = {
        let mut jobs = bash_jobs().lock().unwrap_or_else(|e| e.into_inner());
        ids.iter().copied().find(|id| jobs.get_mut(id).is_some_and(|job| {
            job.flags.cancelled.load(Ordering::SeqCst) || job.flags.expired.load(Ordering::SeqCst)
                || !matches!(job.child.try_wait(), Ok(None))
        }))?
    };
    let others = ids.len().saturating_sub(1);
    match poll_bash(session, id, 0, None).await {
        Ok(BashPoll::Finished(Ok((text, code, ..)))) => {
            Some(format_bash_delivery(id, others, format!("exit={code}\n{text}")))
        }
        Ok(BashPoll::Finished(Err(error))) => {
            Some(format!("[后台任务 {id} 未能取回结果] {error}"))
        }
        Ok(BashPoll::Running(_)) => None,
        Err(error) if error.contains("没有后台任务") => None,
        Err(error) => Some(format!("[后台任务 {id} 已结束] {error}")),
    }
}

/// 取出本会话所有已结束的可交付任务（仍按开始顺序）。
pub async fn take_finished_bash_all(session: &str) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(text) = take_finished_bash(session).await {
        out.push(text);
    }
    out
}

/// 超时错误：附带已产生的部分输出，便于模型判断现场。
fn timeout_message(timeout_secs: u64, stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(stdout));
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(stderr));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("命令超过 {timeout_secs}s 未结束，已终止"));
    text
}

/// 取消错误：附带已产生的部分输出，便于模型判断现场（与超时一致）。
fn cancel_message(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(stdout));
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(stderr));
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("命令已被取消，已终止");
    text
}

/// session_id is the independent main/child agent owner; other tools use the
/// archive-path owner (experience finish matching) unless they opt out.
pub async fn execute(
    root: &Path,
    name: &str,
    args: &Value,
    shell: Option<&crate::lyra::prompt::ShellConfig>,
    archive_dir: Option<&Path>,
    call_id: &str,
    cancelled: Option<&Arc<AtomicBool>>,
    session_id: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> ToolOutcome {
    let owner = archive_dir.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    let outcome = execute_inner(root, name, args, shell, cancelled, &owner, session_id, progress).await;
    govern(outcome, name, call_id, archive_dir)
}

/// 检索范围独立于会话 cwd；绝对文件路径须属于显式指定的项目，不能串到另一仓库。
pub(crate) async fn local_polaris(cwd: &Path, args: &Value) -> Result<(PathBuf, String), String> {
    if !args.is_object() { return Err("polaris 参数必须是对象".into()); }
    let target = match args.get("root") {
        None => cwd.to_path_buf(),
        Some(Value::String(path)) if !path.trim().is_empty() => cwd.join(path.trim()),
        _ => return Err("polaris.root 必须是非空目录路径".into()),
    };
    let root = dunce::canonicalize(&target).map_err(|e| format!("无法访问检索目录 {}：{e}", target.display()))?;
    if !root.is_dir() { return Err("polaris.root 不是目录".into()); }
    let mut args = args.clone();
    if let Some(keyword) = args["keywords"].as_str() { args["keywords"] = json!([keyword]); }
    if let Some(files) = args["files"].as_array_mut() {
        for file in files {
            let path = file.as_str().ok_or("polaris.files 必须是路径数组")?;
            let resolved = root.join(path);
            let resolved = dunce::canonicalize(&resolved).map_err(|e| format!("无法访问检索文件 {path}：{e}"))?;
            let relative = resolved.strip_prefix(&root).map_err(|_| format!("检索文件不属于 {}，请明确指定正确的 root", root.display()))?;
            *file = json!(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    args["_fullBodies"] = json!(true);
    args["_structured"] = json!(true);
    let code_root = root.clone();
    let cwd = cwd.to_path_buf();
    let text = tokio::task::spawn_blocking(move || {
        if args["_catalog"] == true {
            // Only include the calling worktree, never discover arbitrary sibling repositories.
            let cwd = dunce::canonicalize(cwd).ok();
            let nested = cwd.as_deref().into_iter().flat_map(Path::ancestors)
                .take_while(|p| p.starts_with(&code_root) && *p != code_root)
                .find(|p| p.join(".git").exists());
            crate::nova_tools_native::context::polaris_catalog(&code_root, &args, nested)
        } else {
            crate::nova_tools_native::context::polaris(&code_root, args)
        }
    }).await
        .map_err(|e| format!("polaris 执行失败：{e}"))??;
    Ok((root, text))
}

const VISUAL_TOOL_BASE_TIMEOUT_SECS: u64 = 60;
const VISUAL_TOOL_MAX_TIMEOUT_SECS: u64 = 120;

/// Compute hard timeout for a browser/desktop tool call, accounting for explicit `wait` steps.
pub(crate) fn visual_tool_timeout(args: &Value) -> std::time::Duration {
    let extra_ms: u64 = args
        .get("steps")
        .or_else(|| args.get("actions"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let kind = item.get("op").or_else(|| item.get("action")).and_then(Value::as_str);
                    (kind == Some("wait")).then(|| item.get("ms").and_then(Value::as_u64).unwrap_or(0))
                })
                .sum()
        })
        .unwrap_or(0);
    let secs = VISUAL_TOOL_BASE_TIMEOUT_SECS
        .saturating_add(extra_ms.div_ceil(1000))
        .min(VISUAL_TOOL_MAX_TIMEOUT_SECS);
    std::time::Duration::from_secs(secs)
}

/// RAII guard: sets `call_cancel = true` if the visual tool future times out, is cancelled,
/// or is dropped early — preventing background mouse/keyboard threads from executing ghost inputs
/// after the timeout returns and the physical desktop lock is released.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// High-risk irreversible visual action metadata used for layered confirmation (UI / MCP).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighRiskAction {
    pub tool: String,
    pub reason: String,
    pub summary: String,
    pub confirm_token: String,
}

fn stable_confirm_token(tool: &str, args: &Value) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in tool.as_bytes().iter().chain(b":").chain(args.to_string().as_bytes()) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("hr-{hash:016x}")
}

fn contains_high_risk_cue(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    const PATTERNS: &[(&str, &str)] = &[
        ("确认支付", "支付/资金操作"),
        ("立即支付", "支付/资金操作"),
        ("提交订单", "支付/下单操作"),
        ("确认付款", "支付/资金操作"),
        ("确认转账", "转账/资金操作"),
        ("发起转账", "转账/资金操作"),
        ("立即转账", "转账/资金操作"),
        ("确认提现", "提现/资金操作"),
        ("confirm payment", "支付/资金操作"),
        ("pay now", "支付/资金操作"),
        ("place order", "支付/下单操作"),
        ("wire transfer", "转账/资金操作"),
        ("send money", "转账/资金操作"),
        ("永久删除", "不可逆删除操作"),
        ("彻底删除", "不可逆删除操作"),
        ("删除账号", "不可逆账号操作"),
        ("注销账号", "不可逆账号操作"),
        ("删除仓库", "不可逆删除操作"),
        ("delete account", "不可逆账号操作"),
        ("delete repository", "不可逆删除操作"),
        ("permanently delete", "不可逆删除操作"),
        ("drop database", "不可逆删除操作"),
        ("确认发送", "对外不可逆发送操作"),
        ("立即发布", "对外公开发布操作"),
        ("公开发布", "对外公开发布操作"),
        ("publish now", "对外公开发布操作"),
        ("send email", "对外不可逆发送操作"),
    ];
    for (needle, reason) in PATTERNS {
        if lower.contains(needle) {
            return Some(*reason);
        }
    }
    None
}

/// Inspect a visual tool call for explicit `confirm: true` or irreversible destructive/financial
/// actions. Normal clicks/typing/scrolling without high-risk cues return `None`.
pub(crate) fn detect_high_risk_action(name: &str, args: &Value) -> Option<HighRiskAction> {
    if !matches!(name, "browser_act" | "jianlai_act" | "jianlai") {
        return None;
    }
    let items = args
        .get("steps")
        .or_else(|| args.get("actions"))
        .and_then(Value::as_array);
    let explicit_confirm = args.get("confirm").and_then(Value::as_bool) == Some(true)
        || items.is_some_and(|list| {
            list.iter()
                .any(|item| item.get("confirm").and_then(Value::as_bool) == Some(true))
        });

    let mut has_commit_step = false;
    let mut destructive_hotkey = false;
    if let Some(list) = items {
        for item in list {
            let kind = item
                .get("op")
                .or_else(|| item.get("action"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            match kind {
                "click" | "double_click" => has_commit_step = true,
                "dialog" if item.get("accept").and_then(Value::as_bool) != Some(false) => {
                    has_commit_step = true;
                }
                "type" if item.get("submit").and_then(Value::as_bool) == Some(true) => {
                    has_commit_step = true;
                }
                "press" => {
                    let key = item
                        .get("key")
                        .or_else(|| item.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    if key == "enter" || key == "return" || key.ends_with("+enter") {
                        has_commit_step = true;
                    }
                    if key == "shift+delete" || key == "shift+del" {
                        destructive_hotkey = true;
                    }
                }
                _ => {}
            }
        }
    }

    let notes = args
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let reason = if explicit_confirm {
        Some("动作已标记为需要人工确认（confirm=true）")
    } else if destructive_hotkey {
        Some("快捷键 Shift+Delete 将永久删除目标且无法从回收站恢复")
    } else if has_commit_step {
        contains_high_risk_cue(notes)
    } else {
        None
    }?;

    let summary = if notes.is_empty() {
        format!("{name}: {reason}")
    } else {
        let preview: String = notes.chars().take(120).collect();
        format!("{name}（{reason}）：{preview}")
    };
    Some(HighRiskAction {
        tool: name.to_string(),
        reason: reason.to_string(),
        summary,
        confirm_token: stable_confirm_token(name, args),
    })
}

/// Lenient cross-tool argument alias normalization between `browser_act` and `jianlai_act`.
/// Remaps ONLY well-known cross-tool aliases (`actions`↔`steps`, `action`↔`op`, `double_click`↔`click+clicks:2`,
/// `hover`↔`move`, `screenshot`↔`feedback`, `press.text`→`press.key`, drag/scroll axis aliases)
/// and strips the orchestrator-only `confirm` flag. Unknown/bogus fields are NEVER dropped so strict
/// schema validation continues to reject invalid arguments.
pub(crate) fn normalize_visual_args(name: &str, args: &Value) -> Value {
    let mut out = args.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    obj.remove("confirm");
    if name == "browser_act" {
        if !obj.contains_key("steps") {
            if let Some(actions) = obj.remove("actions") {
                obj.insert("steps".into(), actions);
            }
        }
        if !obj.contains_key("screenshot") {
            match obj.get("feedback").and_then(Value::as_str) {
                Some("none") => {
                    obj.remove("feedback");
                    obj.insert("screenshot".into(), json!(false));
                }
                Some("screenshot") => {
                    obj.remove("feedback");
                    obj.insert("screenshot".into(), json!(true));
                }
                _ => {}
            }
        }
        if let Some(steps) = obj.get_mut("steps").and_then(Value::as_array_mut) {
            for step in steps {
                let Some(map) = step.as_object_mut() else { continue };
                map.remove("confirm");
                if !map.contains_key("op") {
                    if let Some(action) = map.remove("action") {
                        map.insert("op".into(), action);
                    }
                }
                let op = map.get("op").and_then(Value::as_str).map(str::to_string);
                match op.as_deref() {
                    Some("double_click") => {
                        map.insert("op".into(), json!("click"));
                        map.entry("clicks").or_insert_with(|| json!(2));
                    }
                    Some("move") => {
                        map.insert("op".into(), json!("hover"));
                    }
                    Some("press") => {
                        if !map.contains_key("key") {
                            if let Some(text) = map.remove("text") {
                                map.insert("key".into(), text);
                            }
                        }
                    }
                    Some("drag") => {
                        if !map.contains_key("x1") && map.contains_key("x") && map.contains_key("toX") {
                            if let Some(v) = map.remove("x") { map.insert("x1".into(), v); }
                            if let Some(v) = map.remove("y") { map.insert("y1".into(), v); }
                            if let Some(v) = map.remove("toX") { map.insert("x2".into(), v); }
                            if let Some(v) = map.remove("toY") { map.insert("y2".into(), v); }
                        }
                    }
                    Some("scroll") => {
                        if !map.contains_key("dy") && !map.contains_key("dx") {
                            if let Some(delta) = map.remove("delta").and_then(|v| v.as_i64()) {
                                let pixels = delta.saturating_mul(100).clamp(-2400, 2400);
                                let horizontal = map.remove("axis").and_then(|v| v.as_str().map(|s| s == "horizontal")).unwrap_or(false);
                                map.insert(if horizontal { "dx" } else { "dy" }.into(), json!(pixels));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    } else if name == "jianlai_act" {
        if !obj.contains_key("actions") {
            if let Some(steps) = obj.remove("steps") {
                obj.insert("actions".into(), steps);
            }
        }
        if !obj.contains_key("feedback") {
            if let Some(screenshot) = obj.get("screenshot").and_then(Value::as_bool) {
                obj.remove("screenshot");
                obj.insert("feedback".into(), json!(if screenshot { "screenshot" } else { "none" }));
            }
        }
        if let Some(actions) = obj.get_mut("actions").and_then(Value::as_array_mut) {
            for item in actions {
                let Some(map) = item.as_object_mut() else { continue };
                map.remove("confirm");
                if !map.contains_key("action") {
                    if let Some(op) = map.remove("op") {
                        map.insert("action".into(), op);
                    }
                }
                let action = map.get("action").and_then(Value::as_str).map(str::to_string);
                match action.as_deref() {
                    Some("click") => {
                        if let Some(clicks) = map.remove("clicks").and_then(|v| v.as_u64()) {
                            if clicks >= 2 {
                                map.insert("action".into(), json!("double_click"));
                            }
                        }
                    }
                    Some("hover") => {
                        map.insert("action".into(), json!("move"));
                    }
                    Some("press") => {
                        if !map.contains_key("key") {
                            if let Some(text) = map.remove("text") {
                                map.insert("key".into(), text);
                            }
                        }
                    }
                    Some("drag") => {
                        if !map.contains_key("x") && map.contains_key("x1") && map.contains_key("x2") {
                            for (from, to) in [("x1", "x"), ("y1", "y"), ("x2", "toX"), ("y2", "toY")] {
                                if let Some(v) = map.remove(from).and_then(|v| v.as_f64()) {
                                    map.insert(to.into(), json!(v.round() as i64));
                                }
                            }
                        }
                    }
                    Some("scroll") => {
                        if !map.contains_key("delta") {
                            if let Some(dy) = map.remove("dy").and_then(|v| v.as_i64()) {
                                let steps = if dy == 0 { 0 } else { (dy / 100).clamp(-100, 100) };
                                let steps = if dy != 0 && steps == 0 { dy.signum() } else { steps };
                                map.insert("delta".into(), json!(steps));
                                map.entry("axis").or_insert_with(|| json!("vertical"));
                            } else if let Some(dx) = map.remove("dx").and_then(|v| v.as_i64()) {
                                let steps = if dx == 0 { 0 } else { (dx / 100).clamp(-100, 100) };
                                let steps = if dx != 0 && steps == 0 { dx.signum() } else { steps };
                                map.insert("delta".into(), json!(steps));
                                map.insert("axis".into(), json!("horizontal"));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

async fn run_visual_with_guard<F, Fut>(
    name: &str,
    timeout: std::time::Duration,
    cancelled: Option<&Arc<AtomicBool>>,
    build_fut: F,
) -> Result<Value, String>
where
    F: FnOnce(Arc<AtomicBool>) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    if cancelled.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err("已取消".into());
    }
    let call_cancel = Arc::new(AtomicBool::new(false));
    let _drop_guard = CancelOnDrop(call_cancel.clone());
    let fut = build_fut(call_cancel.clone());
    match cancelled {
        Some(cancel) => tokio::select! {
            res = tokio::time::timeout(timeout, fut) => match res {
                Ok(inner) => inner,
                Err(_) => {
                    call_cancel.store(true, Ordering::SeqCst);
                    Err(format!("自动化工具 {name} 执行超过 {}s 超时，已中止等待；请先观察当前状态再决定下一步（切勿盲目重放不可逆操作）。", timeout.as_secs()))
                }
            },
            _ = crate::lyra::provider::wait_cancelled(cancel) => {
                call_cancel.store(true, Ordering::SeqCst);
                Err("已取消".into())
            }
        },
        None => match tokio::time::timeout(timeout, fut).await {
            Ok(inner) => inner,
            Err(_) => {
                call_cancel.store(true, Ordering::SeqCst);
                Err(format!("自动化工具 {name} 执行超过 {}s 超时，已中止等待；请先观察当前状态再决定下一步（切勿盲目重放不可逆操作）。", timeout.as_secs()))
            }
        },
    }
}

/// Leaf visual tool executor: invokes `browser::execute_tool_cancellable` or
/// `jianlai::execute_cancellable` directly under alias normalization, dynamic hard timeout,
/// and derived per-call cancellation.
async fn execute_visual_leaf(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<Value, String> {
    let normalized = normalize_visual_args(name, args);
    let timeout = visual_tool_timeout(&normalized);
    if crate::browser::tools::is_tool(name) {
        run_visual_with_guard(name, timeout, cancelled, |call_cancel| {
            crate::browser::execute_tool_cancellable(root, name, &normalized, owner, Some(call_cancel))
        })
        .await
    } else {
        let mapped = crate::jianlai_tools::arguments(name, &normalized)?;
        run_visual_with_guard(name, timeout, cancelled, |call_cancel| async move {
            crate::jianlai::execute_cancellable(root, &mapped, owner, Some(call_cancel))
                .await
                .map(|value| {
                    if name == "jianlai" {
                        value
                    } else {
                        crate::jianlai_tools::result(value, &mapped)
                    }
                })
        })
        .await
    }
}

/// Parse compact element listings (`[12] button "导出" ... @(x,y)`) produced by both
/// `browser_view` and `jianlai_view` to dynamically resolve a semantic `StepLocator` into a live `[id]`.
pub(crate) fn parse_element_id_by_locator(
    elements_text: &str,
    locator: &crate::tool_experience::StepLocator,
) -> Option<u32> {
    let want_role = locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    let want_name = locator.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    let want_aid = locator.automation_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    if want_name.is_none() && want_aid.is_none() && want_role.is_none() {
        return None;
    }

    let mut partial_match: Option<u32> = None;
    for raw_line in elements_text.lines() {
        let line = raw_line.trim().trim_start_matches(&['+', '~', ' '][..]);
        let Some(rest) = line.strip_prefix('[') else { continue };
        let Some((id_str, after_id)) = rest.split_once(']') else { continue };
        let Ok(id) = id_str.trim().parse::<u32>() else { continue };
        let after_id = after_id.trim();
        let mut parts = after_id.splitn(2, char::is_whitespace);
        let role = parts.next().unwrap_or_default().to_ascii_lowercase();
        let remainder = parts.next().unwrap_or_default().trim();

        let role_ok = want_role.as_ref().is_none_or(|wr| {
            role == *wr
                || (wr == "textbox" && matches!(role.as_str(), "input" | "edit" | "textarea" | "searchbox"))
                || (wr == "input" && matches!(role.as_str(), "textbox" | "edit" | "textarea" | "searchbox"))
                || (wr == "button" && matches!(role.as_str(), "btn" | "menuitem" | "tab" | "hyperlink"))
        });
        if !role_ok {
            continue;
        }

        // Extract quoted display name `"..."` if present.
        let extracted_name = if let Some(after_q) = remainder.strip_prefix('"') {
            let mut buf = String::new();
            let mut escaped = false;
            for ch in after_q.chars() {
                if escaped {
                    buf.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    break;
                } else {
                    buf.push(ch);
                }
            }
            buf.to_ascii_lowercase()
        } else {
            remainder.to_ascii_lowercase()
        };

        let line_lower = after_id.to_ascii_lowercase();
        if let Some(ref aid) = want_aid {
            if line_lower.contains(aid.as_str()) {
                return Some(id);
            }
        }
        if let Some(ref wn) = want_name {
            if extracted_name == *wn {
                return Some(id);
            }
            if partial_match.is_none() && (extracted_name.contains(wn.as_str()) || line_lower.contains(wn.as_str())) {
                partial_match = Some(id);
            }
        } else if want_aid.is_none() && partial_match.is_none() {
            partial_match = Some(id);
        }
    }
    partial_match
}

fn recipe_step_needs_target(step: &crate::tool_experience::RecipeStep) -> bool {
    matches!(
        step.op.as_str(),
        "click" | "double_click" | "type" | "hover" | "move" | "toggle" | "select"
    ) && step.args.get("id").is_none()
        && step.args.get("x").is_none()
        && step.args.get("selector").is_none()
}

/// Convert a single cross-app `RecipeStep` into a concrete `(tool_name, tool_args)` call
/// targeting either `browser_*` or `jianlai_*`.
pub(crate) fn recipe_step_to_tool_call(
    step: &crate::tool_experience::RecipeStep,
    resolved_id: Option<u32>,
) -> Result<(&'static str, Value), String> {
    let domain = step.tool.trim().to_ascii_lowercase();
    let op = step.op.trim().to_ascii_lowercase();
    let args_map = step.args.as_object();

    match domain.as_str() {
        "chrome" | "browser" => match op.as_str() {
            "goto" | "open" | "switch" | "close" | "back" | "forward" | "reload" | "list" => {
                let mut obj = serde_json::Map::new();
                obj.insert("action".into(), json!(op));
                if let Some(m) = args_map {
                    for (k, v) in m {
                        obj.insert(k.clone(), v.clone());
                    }
                }
                Ok(("browser_tabs", Value::Object(obj)))
            }
            "view" => {
                let mut obj = args_map.cloned().unwrap_or_default();
                obj.entry("screenshot").or_insert_with(|| json!("auto"));
                Ok(("browser_view", Value::Object(obj)))
            }
            "eval" => Ok(("browser_eval", step.args.clone())),
            _ => {
                let mut item = serde_json::Map::new();
                if op == "double_click" {
                    item.insert("op".into(), json!("click"));
                    item.insert("clicks".into(), json!(2));
                } else {
                    item.insert("op".into(), json!(op));
                }
                let mut outer = serde_json::Map::new();
                if let Some(m) = args_map {
                    for (k, v) in m {
                        if matches!(k.as_str(), "tab" | "screenshot" | "notes") {
                            outer.insert(k.clone(), v.clone());
                        } else {
                            item.insert(k.clone(), v.clone());
                        }
                    }
                }
                if let Some(id) = resolved_id {
                    item.entry("id").or_insert_with(|| json!(id));
                }
                if !item.contains_key("id") && !item.contains_key("x") {
                    if let Some(sel) = step.locator.selector.as_deref().filter(|s| !s.is_empty()) {
                        if matches!(op.as_str(), "upload" | "wait_until" | "expect") {
                            item.entry("selector").or_insert_with(|| json!(sel));
                        } else if op == "collect_list" {
                            item.entry("itemSelector").or_insert_with(|| json!(sel));
                        }
                    }
                }
                if !item.contains_key("id") && !item.contains_key("x") && !item.contains_key("selector") {
                    if let Some((fx, fy)) = step.locator.fallback_point {
                        if matches!(op.as_str(), "click" | "double_click" | "type" | "hover" | "scroll") {
                            item.insert("x".into(), json!(fx));
                            item.insert("y".into(), json!(fy));
                        }
                    }
                }
                outer.insert("steps".into(), json!([Value::Object(item)]));
                outer.entry("screenshot").or_insert_with(|| json!("auto"));
                Ok(("browser_act", Value::Object(outer)))
            }
        },
        "jianlai" | "desktop" => match op.as_str() {
            "activate" | "windows" | "list" => {
                let mut obj = args_map.cloned().unwrap_or_default();
                let act = if op == "activate" { "activate" } else { "list" };
                obj.insert("action".into(), json!(act));
                Ok(("jianlai_windows", Value::Object(obj)))
            }
            "view" => Ok(("jianlai_view", step.args.clone())),
            _ => {
                let mut item = serde_json::Map::new();
                let mapped_op = if op == "hover" { "move" } else { op.as_str() };
                item.insert("action".into(), json!(mapped_op));
                let mut outer = serde_json::Map::new();
                if let Some(m) = args_map {
                    for (k, v) in m {
                        if matches!(
                            k.as_str(),
                            "snapshotId" | "imageId" | "windowId" | "feedback" | "notes" | "background" | "coordinateSpace" | "maxEdge"
                        ) {
                            outer.insert(k.clone(), v.clone());
                        } else {
                            item.insert(k.clone(), v.clone());
                        }
                    }
                }
                if let Some(id) = resolved_id {
                    item.entry("id").or_insert_with(|| json!(id));
                } else if !item.contains_key("id") && !item.contains_key("x") {
                    if let Some((fx, fy)) = step.locator.fallback_point {
                        if matches!(mapped_op, "click" | "double_click" | "type" | "move" | "toggle" | "select" | "scroll" | "dismiss") {
                            item.insert("x".into(), json!(fx));
                            item.insert("y".into(), json!(fy));
                            outer.entry("coordinateSpace").or_insert_with(|| json!("screen"));
                        }
                    }
                }
                outer.insert("actions".into(), json!([Value::Object(item)]));
                if outer.get("coordinateSpace").and_then(Value::as_str) != Some("screen") {
                    outer.entry("feedback").or_insert_with(|| json!("elements"));
                }
                Ok(("jianlai_act", Value::Object(outer)))
            }
        },
        other => Err(format!("不支持的配方工具域：{other}（仅支持 chrome / jianlai）")),
    }
}

/// Extract a unified `StepObservation` from either a `browser_*` or `jianlai_*` tool response.
pub(crate) fn extract_step_observation(
    tool_domain: &str,
    value: &Value,
) -> crate::tool_experience::StepObservation {
    let status = value.get("status").and_then(Value::as_str).unwrap_or_default();
    let err = value.get("error").and_then(Value::as_str).map(str::to_string);
    let is_browser = matches!(tool_domain.to_ascii_lowercase().as_str(), "chrome" | "browser");
    let ok = if is_browser {
        value.get("ok").and_then(Value::as_bool).unwrap_or(true)
            && status != "user_intervened"
            && err.is_none()
    } else {
        !matches!(status, "not_executed" | "needs_review" | "user_intervened")
            && err.is_none()
    };

    let url = value.get("url").and_then(Value::as_str).map(str::to_string);
    let active_window = {
        let mut parts: Vec<&str> = Vec::new();
        for key in ["activeWindow", "foreground", "window"] {
            if let Some(obj) = value.get(key).and_then(Value::as_object) {
                if let Some(app) = obj.get("app").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(app);
                }
                if let Some(title) = obj.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(title);
                }
            } else if let Some(s) = value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(s);
            }
        }
        if let Some(h) = value.pointer("/delta/handoff").and_then(Value::as_object) {
            if let Some(app) = h.get("app").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(app);
            }
            if let Some(title) = h.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(title);
            }
        }
        if parts.is_empty() {
            value.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
        } else {
            Some(parts.join(" - "))
        }
    };

    let mut text_parts: Vec<&str> = Vec::new();
    for key in ["title", "text", "elements", "elementsDiff"] {
        if let Some(s) = value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            text_parts.push(s);
        }
    }
    if let Some(h_title) = value.pointer("/delta/handoff/title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        text_parts.push(h_title);
    }
    let text = (!text_parts.is_empty()).then(|| text_parts.join("\n"));

    crate::tool_experience::StepObservation {
        ok,
        url,
        active_window,
        text,
        error: err,
    }
}

/// Generic cross-layer recipe replay runner (supports both `browser_*` and `jianlai_*` steps,
/// dynamic semantic `[id]` resolution via cached or Text-First read-only element views,
/// high-risk `confirm=true` pausing, assertion drift -> `NeedsRepair`, and cooperative cancellation).
pub(crate) async fn replay_recipe_steps_with<E, Fut>(
    steps: &[crate::tool_experience::RecipeStep],
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    cancelled: Option<&Arc<AtomicBool>>,
    exec_tool: E,
) -> Result<crate::tool_experience::RecipeRunOutcome, String>
where
    E: FnMut(&'static str, Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let last_browser_elements = Arc::new(std::sync::Mutex::new(None::<String>));
    let last_jianlai_elements = Arc::new(std::sync::Mutex::new(None::<String>));
    let exec_arc = Arc::new(tokio::sync::Mutex::new(exec_tool));

    crate::tool_experience::execute_recipe_async(steps, params, allow_confirmed, |_idx, step| {
        let browser_cache = last_browser_elements.clone();
        let jianlai_cache = last_jianlai_elements.clone();
        let cancel_flag = cancelled.cloned();
        let exec = exec_arc.clone();
        async move {
            if cancel_flag.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err("已取消".into());
            }
            let is_browser = matches!(step.tool.trim().to_ascii_lowercase().as_str(), "chrome" | "browser");
            let mut resolved_id: Option<u32> = None;

            if recipe_step_needs_target(&step) {
                let cache = if is_browser { &browser_cache } else { &jianlai_cache };
                resolved_id = cache
                    .lock()
                    .unwrap()
                    .as_deref()
                    .and_then(|els| parse_element_id_by_locator(els, &step.locator));

                // Cache miss: perform a fast Text-First read-only view to resolve live `[id]`.
                if resolved_id.is_none()
                    && (step.locator.name.is_some()
                        || step.locator.role.is_some()
                        || step.locator.automation_id.is_some())
                {
                    let (probe_tool, probe_args) = if is_browser {
                        let mut q = json!({ "screenshot": false });
                        if let Some(tab) = step.args.get("tab") {
                            q["tab"] = tab.clone();
                        }
                        if let Some(name) = step.locator.name.as_deref().filter(|s| !s.is_empty()) {
                            q["query"] = json!(name);
                        }
                        ("browser_view", q)
                    } else {
                        let mut q = json!({ "screenshot": false });
                        if let Some(wid) = step.args.get("windowId") {
                            q["windowId"] = wid.clone();
                        }
                        if let Some(name) = step.locator.name.as_deref().filter(|s| !s.is_empty()) {
                            q["filter"] = json!(name);
                        }
                        ("jianlai_view", q)
                    };
                    let probe_fut = {
                        let mut g = exec.lock().await;
                        g(probe_tool, probe_args)
                    };
                    if let Ok(view_val) = probe_fut.await {
                        if let Some(els) = view_val.get("elements").and_then(Value::as_str) {
                            *cache.lock().unwrap() = Some(els.to_string());
                            resolved_id = parse_element_id_by_locator(els, &step.locator);
                        }
                    }
                }
            }

            let (tool_name, tool_args) = recipe_step_to_tool_call(&step, resolved_id)?;
            let call_fut = {
                let mut g = exec.lock().await;
                g(tool_name, tool_args)
            };
            let val = call_fut.await?;
            if let Some(els) = val.get("elements").and_then(Value::as_str) {
                let cache = if is_browser { &browser_cache } else { &jianlai_cache };
                *cache.lock().unwrap() = Some(els.to_string());
            }
            Ok(extract_step_observation(&step.tool, &val))
        }
    })
    .await
}

/// Replay a persisted cross-app recipe (`route_id`) from `tool_experience` with 0 LLM turns,
/// dispatching `chrome` steps via `browser::execute_tool_cancellable` and `jianlai` steps via
/// `jianlai::execute_cancellable`.
pub(crate) async fn replay_recipe(
    root: &Path,
    dir: &Path,
    route_id: &str,
    params: &std::collections::HashMap<String, String>,
    allow_confirmed: bool,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<crate::tool_experience::RecipeRunOutcome, String> {
    let steps = crate::tool_experience::load_recipe(dir, route_id)?;
    replay_recipe_steps_with(&steps, params, allow_confirmed, cancelled, |tool_name, tool_args| async move {
        execute_visual_leaf(root, tool_name, &tool_args, owner, cancelled).await
    })
    .await
}

/// Persist a single-step LLM repair back into the recipe store and clear failure demotion.
#[allow(dead_code)]
pub(crate) fn heal_recipe_step(
    dir: &Path,
    route_id: &str,
    step_index: usize,
    repaired_step: crate::tool_experience::RecipeStep,
    reason: &str,
) -> Result<Value, String> {
    crate::tool_experience::patch_recipe_step(dir, route_id, step_index, repaired_step, reason)
}

/// Raw visual tool execution shared by Lyra turn and `context_service`.
/// Routes `browser_experience`/`jianlai_experience` `action="replay"` to the cross-app 0-LLM-Turn
/// recipe engine, and all other calls through alias normalization, dynamic hard timeout, and
/// derived per-call cancellation.
pub(crate) async fn execute_visual_raw(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> Result<Value, String> {
    if matches!(name, "browser_experience" | "jianlai_experience")
        && args.get("action").and_then(Value::as_str) == Some("replay")
    {
        if name == "browser_experience" {
            crate::browser::tools::validate(name, args)?;
        } else {
            let _ = crate::jianlai_tools::arguments(name, args)?;
        }
        let route_id = args
            .get("routeId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("action=replay 缺少 routeId")?;
        let mut params = std::collections::HashMap::new();
        if let Some(map) = args.get("params").and_then(Value::as_object) {
            for (k, v) in map {
                let s = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    other => other.to_string(),
                };
                params.insert(k.clone(), s);
            }
        }
        let allow_confirmed = args.get("allowConfirmed").and_then(Value::as_bool).unwrap_or(false);
        let outcome = replay_recipe(
            root,
            &crate::tool_experience::dir(),
            route_id,
            &params,
            allow_confirmed,
            owner,
            cancelled,
        )
        .await?;
        let mut out = serde_json::to_value(&outcome).map_err(|e| e.to_string())?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("action".into(), json!("replay"));
            obj.insert("routeId".into(), json!(route_id));
        }
        return Ok(out);
    }
    execute_visual_leaf(root, name, args, owner, cancelled).await
}

/// Shared execution after the host has authorized a desktop/browser operation.
/// Wires cooperative cancellation directly into `browser::execute_tool_cancellable` and
/// `jianlai::execute_cancellable`, bounded by a dynamic hard timeout.
pub(crate) async fn execute_visual(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<&Arc<AtomicBool>>,
) -> ToolOutcome {
    match execute_visual_raw(root, name, args, owner, cancelled).await {
        Ok(value) => ToolOutcome::text(value.to_string()).with_details(slim_visual_details(value)),
        Err(error) => ToolOutcome::error(error),
    }
}

async fn execute_inner(
    root: &Path,
    name: &str,
    args: &Value,
    shell: Option<&crate::lyra::prompt::ShellConfig>,
    cancelled: Option<&Arc<AtomicBool>>,
    owner: &str,
    session: &str,
    progress: Option<&(dyn Fn(String) + Send + Sync)>,
) -> ToolOutcome {
    match name {
        name if crate::browser::tools::is_tool(name) => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，浏览器控制不可用"); }
            execute_visual(root, name, args, owner, cancelled).await
        }
        name if crate::jianlai_tools::is_tool(name) => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，剑来不可用"); }
            execute_visual(root, name, args, owner, cancelled).await
        }
        "employee" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，员工工具不可用"); }
            match crate::employee::execute_tool(args, owner) {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "vault" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，密码本工具不可用"); }
            match crate::vault::execute_tool(args) {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "layout_submit" => match crate::layout::execute(name, args, owner) {
            Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
            Err(error) => ToolOutcome::error(error),
        },
        "generate_image" | "edit_image" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，图片工具不可用"); }
            match crate::image_generation::execute_tool(&crate::lyra::config::nova_root(), root, name, args).await {
                Ok(value) => ToolOutcome::text(value.to_string()).with_details(value),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "polaris" => match local_polaris(root, args).await {
            Ok((root, text)) => {
                let bundle = serde_json::from_str::<Value>(&text).ok();
                let text = bundle.as_ref().and_then(|b| b["text"].as_str()).unwrap_or(&text);
                ToolOutcome::text(format!("检索根目录：{}\n{text}", root.display()))
            }
            Err(error) => ToolOutcome::error(error),
        },
        "read" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("read 缺少 path");
            };
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let root = root.to_path_buf();
            let path = path.to_string();
            let numbered = true;
            match tokio::task::spawn_blocking(move || {
                native_read::read(&root, &path, offset, limit, numbered)
            })
            .await
            {
                Ok(Ok(content)) => ToolOutcome {
                    content,
                    details: None,
                    is_error: false,
                },
                Ok(Err(error)) => ToolOutcome::error(error),
                Err(e) => ToolOutcome::error(format!("read 执行失败：{e}")),
            }
        }
        "bash" => {
            let Some(command) = args.get("command").and_then(Value::as_str) else {
                return ToolOutcome::error("bash 缺少 command");
            };
            let Some(shell) = shell else {
                return ToolOutcome::error("当前为只读模式，bash 不可用");
            };
            let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(120);
            let detach = args.get("detach").and_then(Value::as_bool).unwrap_or(false);
            match bash_or_background(root, shell, command, timeout, session, cancelled, progress, detach).await {
                Ok(BashDone::Finished { text, code, started_at, ended_at }) => {
                    let mut outcome = ToolOutcome::text(clamp_tool_output_text(&text)).with_details(json!({
                        "exitCode":code, "executionStartedAt":started_at, "executionEndedAt":ended_at
                    }));
                    outcome.is_error = code != 0;
                    outcome
                }
                Ok(BashDone::Background { id, text }) => ToolOutcome::text(text)
                    .with_details(json!({ "jobId": id })),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "bash_poll" => {
            if shell.is_none() {
                return ToolOutcome::error("当前为只读模式，bash_poll 不可用");
            }
            let Some(id) = args.get("job_id").and_then(Value::as_u64) else {
                return ToolOutcome::error("bash_poll 缺少 job_id");
            };
            // 立即返回：等待由运行时在任务结束时自动交回，避免轮中穿插 poll 空等。
            match poll_bash(session, id, 0, cancelled).await {
                Ok(BashPoll::Running(text)) => ToolOutcome::text(text)
                    .with_details(json!({ "jobId": id, "running": true })),
                Ok(BashPoll::Finished(Ok((text, code, started_at, ended_at)))) => {
                    let mut outcome = ToolOutcome::text(clamp_tool_output_text(&text)).with_details(json!({
                        "exitCode":code, "executionStartedAt":started_at, "executionEndedAt":ended_at
                    }));
                    outcome.is_error = code != 0;
                    outcome
                }
                Ok(BashPoll::Finished(Err(error))) => ToolOutcome::error(error),
                Err(error) => ToolOutcome::error(error),
            }
        }
        "edit" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，edit 不可用"); }
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("edit 缺少 path");
            };
            let Some(edits) = args.get("edits").and_then(Value::as_array) else {
                return ToolOutcome::error("edit 缺少 edits");
            };
            for edit in edits {
                if edit.get("oldText").and_then(Value::as_str).is_none()
                    || edit.get("newText").and_then(Value::as_str).is_none()
                {
                    return ToolOutcome::error("edit 的每项都需要 oldText 与 newText");
                }
            }
            let root_buf = root.to_path_buf();
            let path = path.to_string();
            let edits = Value::Array(edits.clone());
            let result =
                tokio::task::spawn_blocking(move || native_edit::edit(&root_buf, &path, edits))
                    .await;
            match result {
                Ok(Ok(value)) => {
                    let message = value
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("编辑完成");
                    let mut outcome = ToolOutcome::text(message);
                    outcome.details = value.get("details").cloned();
                    outcome
                }
                Ok(Err(error)) => ToolOutcome::error(error),
                Err(e) => ToolOutcome::error(format!("edit 执行失败：{e}")),
            }
        }
        "write" => {
            if shell.is_none() { return ToolOutcome::error("当前为只读模式，write 不可用"); }
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return ToolOutcome::error("write 缺少 path");
            };
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let target = resolve_path(root, path);
            if let Some(parent) = target.parent() {
                if let Err(e) = tokio::fs::create_dir_all(parent).await {
                    return ToolOutcome::error(format!("创建目录失败：{e}"));
                }
            }
            match tokio::fs::write(&target, content).await {
                Ok(()) => ToolOutcome::text(format!("已写入 {}（{} 字节）", path, content.len())),
                Err(e) => ToolOutcome::error(format!("写入 {path} 失败：{e}")),
            }
        }
        "change_working_directory" => {
            let Some(path) = args.get("path").and_then(Value::as_str).map(str::trim) else {
                return ToolOutcome::error("change_working_directory 缺少 path");
            };
            if path.is_empty() {
                return ToolOutcome::error("change_working_directory 缺少 path");
            }
            let next = resolve_path(root, path);
            match std::fs::metadata(&next) {
                Ok(metadata) if metadata.is_dir() => ToolOutcome {
                    content: vec![
                        json!({ "type": "text", "text": format!("Current working directory: {}", next.display()) }),
                    ],
                    details: Some(json!({ "workingDirectory": next })),
                    is_error: false,
                },
                _ => ToolOutcome::error(format!("工作目录不存在或不是目录：{}", next.display())),
            }
        }
        other => ToolOutcome::error(format!("未知工具：{other}")),
    }
}

#[cfg(test)]
mod tool_tests {
    use super::{capture_bash_pipe, drain_bash_pipes, tool_set};
    use serde_json::json;

    #[tokio::test]
    async fn image_tools_work_without_polaris_and_are_blocked_in_read_only_mode() {
        for read_only in [false, true] {
            let tools = tool_set(read_only, false, false);
            for name in ["generate_image", "edit_image"] {
                assert_eq!(tools.iter().any(|tool| tool.name == name), !read_only);
            }
            assert_eq!(tools.iter().filter(|tool| crate::browser::tools::is_tool(tool.name)).count(), if read_only { 0 } else { 6 });
            assert_eq!(tools.iter().filter(|tool| crate::jianlai_tools::is_tool(tool.name)).count(), if read_only { 0 } else { 5 });
            assert!(tools.iter().all(|tool| !matches!(tool.name, "webview" | "chrome" | "jianlai")));
        }
        let root = tempfile::tempdir().unwrap();
        for tool in crate::browser::tools::definitions().iter().chain(crate::jianlai_tools::definitions()) {
            let result = super::execute_inner(root.path(),tool["name"].as_str().unwrap(),&json!({}),None,None,"test","test",None).await;
            assert!(result.is_error && result.content[0]["text"].as_str().unwrap().contains("只读"));
        }
        let invalid = super::execute_inner(root.path(),"browser_act",&json!({"steps":[{"op":"click","bogus":0}]}),Some(&crate::lyra::prompt::detect_shell()),None,"test","test",None).await;
        assert!(invalid.is_error && invalid.content[0]["text"].as_str().unwrap().contains("不接受字段 bogus"));
        let invalid = super::execute_inner(root.path(),"jianlai_act",&json!({"actions":[{"action":"wait","x":0}]}),Some(&crate::lyra::prompt::detect_shell()),None,"test","test",None).await;
        assert!(invalid.is_error && invalid.content[0]["text"].as_str().unwrap().contains("不接受字段 x"));
        let result = super::execute_inner(root.path(), "edit_image", &json!({}), None, None, "test", "test", None).await;
        assert!(result.is_error);
        assert!(result.content[0]["text"].as_str().unwrap().contains("只读"));
        let removed = super::execute_inner(root.path(), "webview", &json!({}), Some(&crate::lyra::prompt::detect_shell()), None, "test", "test", None).await;
        assert!(removed.is_error);
        assert_eq!(removed.content[0]["text"], "未知工具：webview");
    }

    #[test]
    fn jianlai_compaction_preserves_recovery_hints_and_input_receipts() {
        let value = json!({"status":"not_executed","completedActions":0,"inputAttempted":false,
            "nextTool":"jianlai_act","nextArguments":{"snapshotId":"s","imageId":"i"},
            "nextCall":{"tool":"jianlai_windows","arguments":{"action":"activate","windowId":42}},"opaque":"x".repeat(10000)});
        let compact: serde_json::Value = serde_json::from_str(&super::compact_browser_result(&value,1024)).unwrap();
        for key in ["status","completedActions","inputAttempted","nextTool","nextArguments","nextCall"] { assert_eq!(compact[key],value[key]); }
    }

    #[tokio::test]
    async fn write_and_edit_refuse_read_only_without_touching_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("existing.txt");
        std::fs::write(&path, "before").unwrap();
        for (name, args) in [
            ("write", json!({"path":"existing.txt","content":"after"})),
            ("edit", json!({"path":"existing.txt","edits":[{"oldText":"before","newText":"after"}]})),
        ] {
            let result = super::execute_inner(root.path(), name, &args, None, None, "guard-test", "guard-test", None).await;
            assert!(result.is_error);
            assert!(result.content[0]["text"].as_str().unwrap().contains("只读"));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "before");
        }
    }

    // 会话取消后，已转后台的命令也必须被杀捧。
    #[tokio::test]
    async fn background_bash_job_dies_when_session_is_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 30; echo never"
        } else {
            "Start-Sleep -Milliseconds 30000; Write-Output never"
        };
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let run = super::spawn_bash(root.path(), &shell, command, 600, "session-a").unwrap();
        let id = super::detach_bash(run, Some(cancel.clone()), true);
        assert!(
            matches!(super::poll_bash("session-a", id, 1, None).await.unwrap(), super::BashPoll::Running(_)),
            "取消前应仍在运行"
        );
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut last = None;
        for _ in 0..20 {
            last = Some(super::poll_bash("session-a", id, 2, None).await.unwrap());
            if matches!(last, Some(super::BashPoll::Finished(Err(_)))) {
                break;
            }
        }
        match last.unwrap() {
            super::BashPoll::Finished(Err(error)) => assert!(error.contains("已被取消"), "{error}"),
            _ => panic!("取消后应被终止"),
        }
    }

    #[tokio::test]
    async fn manually_stopping_one_background_job_is_scoped_and_delivered() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "sleep 30" } else { "Start-Sleep -Seconds 30" };
        let owner = "manual-stop-test";
        let first = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner).unwrap(), None, false);
        let other = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner).unwrap(), None, true);
        assert!(super::cancel_bash_job("other-session", first).is_err());
        assert_eq!(super::pending_bash_all(owner), [other]);
        super::cancel_bash_job(owner, first).unwrap();
        let delivered = super::take_finished_bash(owner).await.unwrap();
        assert!(delivered.contains(&format!("后台任务 {first}")) && delivered.contains("用户主动停止"), "{delivered}");
        assert_eq!(super::pending_bash_all(owner), [other], "不能停止同会话里的其他任务");
        assert!(matches!(super::poll_bash(owner, other, 0, None).await.unwrap(), super::BashPoll::Running(_)));
        super::cancel_bash_job(owner, other).unwrap();
        assert!(super::take_finished_bash(owner).await.is_some());
        assert!(super::cancel_bash_job(owner, first).is_err());
    }

    // 转后台后仍能取回输出，且 job 只属于起它的会话。
    #[tokio::test]
    async fn background_bash_job_polls_output_and_is_session_scoped() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let command = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 1.5; echo background-done"
        } else {
            "Start-Sleep -Milliseconds 1500; Write-Output background-done"
        };
        let run = super::spawn_bash(root.path(), &shell, command, 30, "session-a").unwrap();
        let id = super::detach_bash(run, None, true);
        assert!(super::poll_bash("session-b", id, 1, None).await.is_err(), "其它会话不能取走 job");
        match super::poll_bash("session-a", id, 1, None).await.unwrap() {
            super::BashPoll::Running(text) => assert!(text.contains("仍在运行")),
            super::BashPoll::Finished(_) => panic!("1.5s 的命令不该在 1s 内结束"),
        }
        match super::poll_bash("session-a", id, 10, None).await.unwrap() {
            super::BashPoll::Finished(Ok((text, code, ..))) => {
                assert_eq!(code, 0);
                assert!(text.contains("background-done"), "text={text}");
            }
            _ => panic!("命令应已结束"),
        }
    }

    // 收尾交付只认 waitable 任务：detach 的长驻服务不会被等，也不会卡住 turn。
    #[tokio::test]
    async fn pending_bash_skips_detached_jobs_and_delivers_earliest() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 5"
        } else {
            "Start-Sleep -Milliseconds 5000"
        };
        assert_eq!(super::pending_bash("await-test"), None, "没有任务时不该等待");
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "await-test").unwrap();
        let first = super::detach_bash(run, None, true);
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "await-test").unwrap();
        let detached = super::detach_bash(run, None, false);
        assert_eq!(super::pending_bash("await-test"), Some(first), "只挑 waitable 的最早任务");
        assert_eq!(super::pending_bash("other-session"), None, "只看本会话");

        let run = super::spawn_bash(root.path(), &shell, "Write-Output awaited-done", 30, "await-test-2").unwrap();
        super::detach_bash(run, None, true);
        let delivered = super::await_pending_bash("await-test-2", None, None, None).await.expect("应交付后台结果");
        assert!(delivered.contains("awaited-done"), "{delivered}");
        assert_eq!(super::pending_bash("await-test-2"), None, "交付后不再重复等");

        // 收尾：取走残留，避免全局 job 表在测试间残留。
        let _ = super::poll_bash("await-test", first, 20, None).await;
        let _ = super::poll_bash("await-test", detached, 20, None).await;
    }

    #[tokio::test]
    async fn ready_bash_bypasses_slow_job_and_cancel_prevents_old_delivery() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slow = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "sleep 30" } else { "Start-Sleep -Seconds 30" };
        let fast = if shell.kind == crate::lyra::prompt::ShellKind::Bash { "echo FAST_READY" } else { "Write-Output FAST_READY" };
        let owner = "ready-bypasses-slow";
        let first = super::detach_bash(super::spawn_bash(root.path(), &shell, slow, 60, owner).unwrap(), None, true);
        let second = super::detach_bash(super::spawn_bash(root.path(), &shell, fast, 60, owner).unwrap(), None, true);
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(text) = super::take_finished_bash(owner).await { break text; }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }).await.unwrap();
        assert!(result.contains(&format!("后台任务 {second}")) && result.contains("FAST_READY"));
        assert_eq!(super::pending_bash_all(owner), [first]);
        super::cancel_bash(owner);
        assert!(super::take_finished_bash_all(owner).await.is_empty());
        assert!(matches!(super::poll_bash(owner, first, 0, None).await.unwrap(), super::BashPoll::Finished(Err(_))));
    }

    #[tokio::test]
    async fn take_finished_bash_does_not_wait_for_a_running_job() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 2"
        } else {
            "Start-Sleep -Milliseconds 2000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 20, "take-test").unwrap();
        super::detach_bash(run, None, true);
        assert!(super::take_finished_bash("take-test").await.is_none(), "仍在跑时不应交付");
        let mut delivered = None;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            if let Some(text) = super::take_finished_bash("take-test").await {
                delivered = Some(text);
                break;
            }
        }
        let delivered = delivered.expect("结束后应自动可取");
        assert!(delivered.contains("已完成") || delivered.contains("exit="), "{delivered}");
        assert_eq!(super::pending_bash("take-test"), None);
        assert!(super::take_finished_bash("take-test").await.is_none(), "不应重复交付");
    }

    #[tokio::test]
    async fn bash_poll_tool_returns_immediately_while_running() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 3"
        } else {
            "Start-Sleep -Milliseconds 3000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 20, "peek-test").unwrap();
        let id = super::detach_bash(run, None, true);
        let started = std::time::Instant::now();
        let outcome = super::execute(
            root.path(),
            "bash_poll",
            &serde_json::json!({ "job_id": id, "wait": 30 }),
            Some(&shell),
            None,
            "peek",
            None,
            "peek-test",
            None,
        )
        .await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "bash_poll 不应按 wait 空等");
        assert!(!outcome.is_error, "{:?}", outcome.content);
        let text = outcome.content.iter().filter_map(|p| p.get("text").and_then(|v| v.as_str())).collect::<Vec<_>>().join("");
        assert!(text.contains("仍在运行"), "{text}");
        let _ = super::poll_bash("peek-test", id, 20, None).await;
    }

    // 用户插话（steer）时不为了后台任务继续硬等：交回控制权，任务保留给下一轮。
    #[tokio::test]
    async fn await_pending_bash_yields_to_steer() {
        let root = tempfile::tempdir().unwrap();
        let shell = crate::lyra::prompt::detect_shell();
        let slong = if shell.kind == crate::lyra::prompt::ShellKind::Bash {
            "sleep 5"
        } else {
            "Start-Sleep -Milliseconds 5000"
        };
        let run = super::spawn_bash(root.path(), &shell, slong, 30, "steer-test").unwrap();
        let id = super::detach_bash(run, None, true);
        let interrupted = || true;
        assert_eq!(
            super::await_pending_bash("steer-test", None, Some(&interrupted), None).await,
            None,
            "被插话打断时不应交付"
        );
        assert_eq!(super::pending_bash("steer-test"), Some(id), "打断后任务仍保留");
        let _ = super::poll_bash("steer-test", id, 20, None).await;
    }

    #[test]
    fn ordinary_lyra_exposes_the_read_only_vault_tool() {
        let tools = tool_set(false, false, false);
        let vault = tools.iter().find(|tool| tool.name == "vault").unwrap();
        assert_eq!(vault.parameters["properties"]["action"]["enum"], json!(["list", "get"]));
        assert!(tool_set(true, false, false).iter().all(|tool| tool.name != "vault"));
    }

    #[test]
    fn polaris_delegates_a_complete_goal_not_a_primary_agent_search_plan() {
        let tools = tool_set(true, true, false);
        let polaris = tools.iter().find(|tool| tool.name == "polaris").unwrap();
        assert_eq!(polaris.parameters["required"], json!(["task"]));
        let properties = polaris.parameters["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 2);
        assert!(properties.contains_key("task") && properties.contains_key("root"));
        assert!(polaris.description.contains("完整") && polaris.description.contains("完整正文"));
    }

    #[test]
    fn removed_memory_tools_are_not_advertised() {
        let tools = tool_set(false, true, false);
        assert!(tools.iter().all(|tool| tool.name != "load_trained_memory"));
        assert!(tools.iter().all(|tool| tool.name != "feedback_memory"));
        assert!(tools.iter().all(|tool| tool.name != "browser"));
        let polaris = tools.iter().find(|tool| tool.name == "polaris").unwrap();
        assert!(!polaris.description.contains("feedback_memory"));

        assert!(!polaris.description.contains("训练"));
    }

    #[tokio::test]
    async fn inherited_stdio_has_a_bounded_drain() {
        let (stdout, _stdout_writer) = tokio::io::duplex(64);
        let (stderr, _stderr_writer) = tokio::io::duplex(64);
        let (_, mut read_out) = capture_bash_pipe(Some(stdout));
        let (_, mut read_err) = capture_bash_pipe(Some(stderr));
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            drain_bash_pipes(&mut read_out, &mut read_err),
        )
        .await
        .expect("继承的管道句柄不能无限阻塞工具收尾");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::spawn_bash;
    use crate::lyra::prompt::{ShellConfig, ShellKind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// 前台阻塞到结束（不转后台），供超时/取消/进程树清理的语义测试使用。
    async fn run_bash(
        dir: &std::path::Path,
        shell: &ShellConfig,
        command: &str,
        timeout_secs: u64,
        cancelled: Option<Arc<AtomicBool>>,
        progress: Option<&(dyn Fn(String) + Send + Sync)>,
    ) -> Result<(String, i32, u64, u64), String> {
        let mut run = spawn_bash(dir, shell, command, timeout_secs, "test")?;
        let hard = std::time::Duration::from_secs(run.timeout_secs);
        let wait = run.wait_until(hard, hard, cancelled.as_ref(), progress).await;
        run.finish(wait).await
    }

    fn shell() -> ShellConfig {
        ShellConfig {
            program: "bash".into(),
            kind: ShellKind::Bash,
        }
    }

    fn pid_alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    fn temp_case_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nova-lyra-bash-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_pid_exit(pid: u32) -> bool {
        for _ in 0..100 {
            if !pid_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    /// 超时：整棵进程树（含孙进程）必须被强杀，不能留孤儿。
    #[tokio::test]
    async fn bash_timeout_kills_process_tree() {
        let dir = temp_case_dir("timeout");
        let err = run_bash(
            &dir,
            &shell(),
            "sleep 300 & echo $! > child.pid; wait",
            1,
            None,
            None,
        )
        .await
        .expect_err("必须超时");
        assert!(err.contains("已终止"), "err={err}");
        let grandchild: u32 = std::fs::read_to_string(dir.join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            wait_pid_exit(grandchild),
            "超时后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 即使有逃出进程组的后代继续持有 stdout，超时收尾也必须在固定窗口内返回。
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bash_timeout_does_not_wait_forever_for_inherited_stdio() {
        let dir = temp_case_dir("inherited-stdio");
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_bash(
                &dir,
                &shell(),
                "setsid sh -c 'echo $$ > detached.pid; exec sleep 300' & wait",
                1,
                None,
                None,
            ),
        )
        .await;
        if let Ok(pid) = std::fs::read_to_string(dir.join("detached.pid"))
            .unwrap_or_default()
            .trim()
            .parse::<i32>()
        {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        let err = outcome
            .expect("超时清理被继承的 stdout 阻塞")
            .expect_err("必须报告命令超时");
        assert!(err.contains("已终止"), "err={err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 取消（abort 丢弃 future）：等价于子进程模式的 kill，整组清理。
    #[tokio::test]
    async fn bash_future_drop_kills_process_tree() {
        let dir = temp_case_dir("drop");
        let work_dir = dir.clone();
        let task = tokio::spawn(async move {
            run_bash(
                &work_dir,
                &shell(),
                "sleep 300 & echo $! > child.pid; wait",
                600,
                None,
                None,
            )
            .await
        });
        // 等孙进程起来
        let mut grandchild = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(dir.join("child.pid")) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    grandchild = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let grandchild = grandchild.expect("孙进程未启动");
        assert!(pid_alive(grandchild));

        task.abort();
        let _ = task.await;

        assert!(
            wait_pid_exit(grandchild),
            "取消后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 运行中进度只取各管道最后 20 行，并报告累计字节数用于判断是否有新输出。
    #[test]
    fn bash_progress_tail_keeps_last_lines() {
        let out = Arc::new(std::sync::Mutex::new(
            (0..30).map(|i| format!("o{i}\r\n")).collect::<String>().into_bytes(),
        ));
        let err = Arc::new(std::sync::Mutex::new(b"e1\n".to_vec()));
        let (total, text) = super::bash_progress_tail([&out, &err]);
        assert_eq!(total, out.lock().unwrap().len() + 3);
        assert!(text.starts_with("o10\n") && text.ends_with("o29\ne1\n"), "{text}");
    }

    /// 取消标志：运行中置位后 bash 必须尽快退出并清理整棵进程树（PI 的 signal 语义）。
    #[tokio::test]
    async fn bash_cancel_flag_kills_process_tree() {
        let dir = temp_case_dir("cancel");
        let flag = Arc::new(AtomicBool::new(false));
        let work_dir = dir.clone();
        let cancel = flag.clone();
        let task = tokio::spawn(async move {
            run_bash(
                &work_dir,
                &shell(),
                "sleep 300 & echo $! > child.pid; wait",
                600,
                Some(cancel),
                None,
            )
            .await
        });
        // 等孙进程起来
        let mut grandchild = None;
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(dir.join("child.pid")) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    grandchild = Some(pid);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let grandchild = grandchild.expect("孙进程未启动");
        assert!(pid_alive(grandchild));

        flag.store(true, Ordering::SeqCst);
        let err = task
            .await
            .expect("任务 panic")
            .expect_err("取消后必须返回错误");
        assert!(err.contains("已被取消"), "err={err}");
        assert!(
            wait_pid_exit(grandchild),
            "取消后孙进程 {grandchild} 未被清理"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod browser_governance_tests {
    use super::*;
    #[test]
    #[ignore = "requires NOVA_BROWSER_ARCHIVE_DIR with recorded browser results"]
    fn browser_archive_replay() {
        let dir=std::env::var("NOVA_BROWSER_ARCHIVE_DIR").expect("archive directory");
        let mut count=0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path=entry.unwrap().path();
            if !path.file_name().unwrap().to_string_lossy().ends_with("-chrome.txt") {continue;}
            let value:Value=serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let text=compact_browser_result(&value,TOOL_OUTPUT_CONTEXT_MAX_BYTES);
            assert!(text.len()<=TOOL_OUTPUT_CONTEXT_MAX_BYTES,"{}: {} bytes",path.display(),text.len());
            let summary:Value=serde_json::from_str(&text).unwrap();
            for key in ["snapshotId","status","images","altairRun"] {
                assert_eq!(summary[key],value[key],"{}: {key}",path.display());
            }
            count+=1;
        }
        assert!(count>0);
        println!("Replayed {count} browser archives: valid bounded JSON and preserved status, images, Altair decisions.");
    }
    #[test]
    fn browser_governance_preserves_json_decisions_and_table_counts() {
        let value = json!({"snapshotId":"s", "status":"executed", "images":[{"imageId":"s-0","pixelWidth":1600,"pixelHeight":719}],
            "altairRun":{"requestCount":2,"executedActions":1,"decisions":[{"choice":"defer","requestAttempted":true}]},
            "pages":[{"text":"美国 Units".repeat(10000),"items":(0..200).map(|n|json!({"ref":n,"name":"目标".repeat(200)})).collect::<Vec<_>>(),
                "tables":[{"headers":["Units"],"returnedRows":10,"totalRows":100,"rows":vec![vec!["100";16];10]}]}]});
        let dir=std::env::temp_dir().join(format!("nova-govern-{}",uuid::Uuid::new_v4()));
        let result=govern(ToolOutcome::text(value.to_string()).with_details(value.clone()),"chrome","call-test",Some(&dir));
        let text=result.content[0]["text"].as_str().unwrap();
        assert!(text.len()<=TOOL_OUTPUT_CONTEXT_MAX_BYTES);
        let summary:Value=serde_json::from_str(text).unwrap();
        assert_eq!(summary["altairRun"],value["altairRun"]);
        assert_eq!(summary["images"],value["images"]);
        assert_eq!(summary["pages"][0]["tables"][0]["totalRows"],100);
        let table=&summary["pages"][0]["tables"][0];
        assert_eq!(table["returnedRows"].as_u64().unwrap() as usize,table["rows"].as_array().unwrap().len());
        assert_eq!(summary["contextCompacted"],true);
        let archive=result.details.as_ref().unwrap()["archivedToolOutput"].as_str().unwrap().to_string();
        assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(archive).unwrap()).unwrap(),value);
        // Slimmed details must drop bulky `pages` payload while preserving metadata/images/archive pointers.
        let details = result.details.unwrap();
        assert!(details.get("pages").is_none(), "details must not duplicate bulky DOM pages");
        assert_eq!(details["images"], value["images"]);
        assert_eq!(details["snapshotId"], "s");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn visual_guard_honors_cancellation_timeout_and_derived_drop_cancel() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            cancel_bg.store(true, Ordering::SeqCst);
        });
        let seen_parent_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let seen_slot = seen_parent_cancel.clone();
        let err = run_visual_with_guard(
            "browser_act",
            std::time::Duration::from_secs(5),
            Some(&cancel),
            move |call_cancel| {
                *seen_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, "已取消");
        assert!(
            seen_parent_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "parent cancel must propagate to derived call_cancel"
        );

        let seen_timeout_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let timeout_slot = seen_timeout_cancel.clone();
        let timeout_err = run_visual_with_guard(
            "jianlai_act",
            std::time::Duration::from_millis(25),
            None,
            move |call_cancel| {
                *timeout_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        )
        .await
        .unwrap_err();
        assert!(timeout_err.contains("超时"), "{timeout_err}");
        assert!(
            seen_timeout_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "timeout must flip derived call_cancel=true immediately to halt ghost input threads"
        );

        // Dropping an in-flight guard future (e.g. task abort) must also trigger CancelOnDrop.
        let seen_drop_cancel: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> = Default::default();
        let drop_slot = seen_drop_cancel.clone();
        let mut fut = Box::pin(run_visual_with_guard(
            "jianlai_act",
            std::time::Duration::from_secs(30),
            None,
            move |call_cancel| {
                *drop_slot.lock().unwrap() = Some(call_cancel);
                std::future::pending::<Result<Value, String>>()
            },
        ));
        let _ = tokio::time::timeout(std::time::Duration::from_millis(10), &mut fut).await;
        drop(fut);
        assert!(
            seen_drop_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::SeqCst),
            "dropping future must set derived call_cancel=true via CancelOnDrop"
        );

        assert_eq!(
            visual_tool_timeout(&json!({"steps":[{"op":"wait","ms":10000},{"op":"wait","ms":5000}]})),
            std::time::Duration::from_secs(75)
        );
    }

    #[test]
    fn visual_alias_normalization_and_high_risk_detection() {
        let norm_browser = normalize_visual_args(
            "browser_act",
            &json!({
                "actions": [
                    {"action": "double_click", "id": 3},
                    {"action": "press", "text": "Enter"},
                    {"action": "scroll", "delta": 5}
                ],
                "feedback": "none",
                "confirm": true
            }),
        );
        assert!(norm_browser.get("actions").is_none());
        assert!(norm_browser.get("confirm").is_none());
        assert_eq!(norm_browser["screenshot"], false);
        assert_eq!(norm_browser["steps"][0]["op"], "click");
        assert_eq!(norm_browser["steps"][0]["clicks"], 2);
        assert_eq!(norm_browser["steps"][1]["key"], "Enter");
        assert_eq!(norm_browser["steps"][2]["dy"], 500);

        let norm_jianlai = normalize_visual_args(
            "jianlai_act",
            &json!({
                "steps": [
                    {"op": "click", "id": 1, "clicks": 2},
                    {"op": "hover", "id": 2},
                    {"op": "press", "text": "Ctrl+C"},
                    {"op": "scroll", "dy": 600}
                ],
                "screenshot": false
            }),
        );
        assert!(norm_jianlai.get("steps").is_none());
        assert_eq!(norm_jianlai["feedback"], "none");
        assert_eq!(norm_jianlai["actions"][0]["action"], "double_click");
        assert_eq!(norm_jianlai["actions"][1]["action"], "move");
        assert_eq!(norm_jianlai["actions"][2]["key"], "Ctrl+C");
        assert_eq!(norm_jianlai["actions"][3]["delta"], 6);

        // Unknown fields must NOT be silently stripped.
        let keeps_bogus = normalize_visual_args("browser_act", &json!({"steps":[{"op":"click","bogus":0}]}));
        assert_eq!(keeps_bogus["steps"][0]["bogus"], 0);

        // High-risk detection catches explicit confirm, payment/delete commits, and Shift+Delete,
        // while allowing benign clicks/typing.
        assert!(detect_high_risk_action("browser_act", &json!({"steps":[{"op":"click","id":1}],"notes":"点击搜索"})).is_none());
        let pay = detect_high_risk_action(
            "browser_act",
            &json!({"steps":[{"op":"click","id":9}],"notes":"点击确认支付并提交订单"}),
        )
        .expect("payment commit should trigger high-risk confirmation");
        assert!(pay.confirm_token.starts_with("hr-"));
        assert!(detect_high_risk_action(
            "jianlai_act",
            &json!({"actions":[{"action":"press","key":"Shift+Delete"}]})
        )
        .is_some());
        assert!(detect_high_risk_action(
            "browser_act",
            &json!({"steps":[{"op":"click","id":2}],"confirm":true})
        )
        .is_some());
    }

    #[tokio::test]
    async fn cross_app_recipe_replay_bridges_browser_and_jianlai_with_locator_resolution_confirm_and_repair() {
        use crate::tool_experience::{RecipeRunOutcome, RecipeStep, StepExpect, StepLocator};
        use std::collections::HashMap;

        let dir = tempfile::tempdir().unwrap();
        let steps = vec![
            RecipeStep {
                tool: "chrome".into(),
                op: "goto".into(),
                locator: StepLocator::default(),
                args: json!({"url": "https://portal.example/orders?q={{keyword}}"}),
                expect: Some(StepExpect {
                    url_contains: Some("q={{keyword}}".into()),
                    ..Default::default()
                }),
                confirm: false,
            },
            RecipeStep {
                tool: "chrome".into(),
                op: "click".into(),
                locator: StepLocator {
                    role: Some("button".into()),
                    name: Some("导出".into()),
                    ..Default::default()
                },
                args: json!({}),
                expect: Some(StepExpect {
                    window_contains: Some("另存为".into()),
                    ..Default::default()
                }),
                confirm: false,
            },
            RecipeStep {
                tool: "jianlai".into(),
                op: "click".into(),
                locator: StepLocator {
                    role: Some("Button".into()),
                    name: Some("保存".into()),
                    automation_id: Some("btn_save".into()),
                    ..Default::default()
                },
                args: json!({}),
                expect: Some(StepExpect {
                    text_contains: Some("已保存".into()),
                    ..Default::default()
                }),
                confirm: true,
            },
        ];

        // Persist recipe via tool_experience::execute and load back via load_recipe.
        let save_args = json!({
            "operation": "experience_save",
            "snapshotId": "snap-1",
            "experience": {
                "scope": "https://portal.example",
                "task": "导出订单到桌面保存",
                "conditions": ["已登录门户"],
                "steps": ["打开订单查询页", "点击导出", "在系统保存框点保存"],
                "checks": ["文件已保存"],
                "program": steps,
                "evidence": "已导出保存",
                "outcome": "success",
                "redacted": true
            }
        });
        let saved = crate::tool_experience::execute(
            dir.path(),
            "chrome",
            "u1",
            &save_args,
            Some("https://portal.example"),
        )
        .unwrap();
        let route_id = saved["experience"]["id"].as_str().unwrap().to_string();
        let loaded = crate::tool_experience::load_recipe(dir.path(), &route_id).unwrap();
        assert_eq!(loaded.len(), 3);

        let mut params = HashMap::new();
        params.insert("keyword".into(), "Q4".into());

        // 1. Replay with allow_confirmed=false executes chrome steps (resolving [7] button "导出" from cached elements!)
        //    and pauses cleanly at step 2 (jianlai confirm=true).
        let calls: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
        let calls_ref = calls.clone();
        let paused = replay_recipe_steps_with(&loaded, &params, false, None, move |tool, args| {
            let calls_inner = calls_ref.clone();
            async move {
                calls_inner.lock().unwrap().push((tool.to_string(), args.clone()));
                match tool {
                    "browser_tabs" => Ok(json!({
                        "url": "https://portal.example/orders?q=Q4",
                        "title": "订单列表",
                        "elements": "[7] button \"导出\" @(420,120)\n[8] button \"重置\" @(520,120)"
                    })),
                    "browser_act" => {
                        assert_eq!(args["steps"][0]["op"], "click");
                        assert_eq!(args["steps"][0]["id"], 7, "must resolve live [7] from browser elements cache");
                        Ok(json!({
                            "ok": true,
                            "url": "https://portal.example/orders?q=Q4",
                            "delta": {
                                "changed": true,
                                "handoff": { "target": "jianlai", "windowId": 2001, "app": "Google Chrome", "class": "#32770", "title": "另存为" }
                            }
                        }))
                    }
                    other => panic!("unexpected tool before confirm pause: {other}"),
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(paused, RecipeRunOutcome::NeedsConfirmation { step_index: 2, .. }));
        assert_eq!(calls.lock().unwrap().len(), 2);

        // 2. Replay with allow_confirmed=true executes both chrome & jianlai domains end-to-end
        //    (performing a Text-First jianlai_view(screenshot=false) probe to dynamically resolve [4] Button "保存").
        let full_calls: Arc<std::sync::Mutex<Vec<(String, Value)>>> = Default::default();
        let full_ref = full_calls.clone();
        let completed = replay_recipe_steps_with(&loaded, &params, true, None, move |tool, args| {
            let log = full_ref.clone();
            async move {
                log.lock().unwrap().push((tool.to_string(), args.clone()));
                match tool {
                    "browser_tabs" => Ok(json!({
                        "url": "https://portal.example/orders?q=Q4",
                        "elements": "[7] button \"导出\" @(420,120)"
                    })),
                    "browser_act" => Ok(json!({
                        "ok": true,
                        "url": "https://portal.example/orders?q=Q4",
                        "delta": { "handoff": { "title": "另存为", "app": "Google Chrome" } }
                    })),
                    "jianlai_view" => {
                        assert_eq!(args["screenshot"], false);
                        assert_eq!(args["filter"], "保存");
                        Ok(json!({
                            "elements": "[4] Button \"保存\" automationId=btn_save @(880,620)"
                        }))
                    }
                    "jianlai_act" => {
                        assert_eq!(args["actions"][0]["action"], "click");
                        assert_eq!(args["actions"][0]["id"], 4, "must resolve live UIA [4] from jianlai_view");
                        assert_eq!(args["feedback"], "elements");
                        Ok(json!({
                            "status": "executed",
                            "activeWindow": { "app": "Google Chrome", "title": "订单列表" },
                            "text": "导出已保存成功"
                        }))
                    }
                    other => panic!("unexpected tool: {other}"),
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(completed, RecipeRunOutcome::Completed { executed_steps: 3, .. }));
        let names: Vec<String> = full_calls.lock().unwrap().iter().map(|(t, _)| t.clone()).collect();
        assert_eq!(names, vec!["browser_tabs", "browser_act", "jianlai_view", "jianlai_act"]);

        // 3. Cancellation flag immediately halts replay before invoking tools.
        let cancelled = Arc::new(AtomicBool::new(true));
        let aborted = replay_recipe_steps_with(&loaded, &params, true, Some(&cancelled), |_, _| async {
            panic!("cancelled replay must not execute any tool")
        })
        .await
        .unwrap();
        assert!(matches!(
            aborted,
            RecipeRunOutcome::NeedsRepair { failed_step_index: 0, ref reason, .. } if reason.contains("取消")
        ));

        // 4. Heal a drifted step via heal_recipe_step and confirm updated program reloads cleanly.
        let mut healed_step = loaded[2].clone();
        healed_step.locator.name = Some("确定保存".into());
        let patched = heal_recipe_step(dir.path(), &route_id, 2, healed_step, "系统按钮文案更新").unwrap();
        assert_eq!(patched["program"][2]["locator"]["name"], "确定保存");
    }
}
