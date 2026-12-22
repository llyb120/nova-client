//! Codex CLI 终端接入（完整对齐反重力 CLI）：
//! - 账号隔离（`CODEX_HOME` 按账号落盘 `~/.nova/terminal-codex-profiles/<id>`）；
//! - 启动参数：alt-screen（`tui.alternate_screen="always"`）、Bypass 权限模式
//!   （`--dangerously-bypass-approvals-and-sandbox` + `approval_policy="never"` + `sandbox_mode="danger-full-access"`）、
//!   当前目录预信任（`projects."<cwd>".trust_level="trusted"`）、模型覆盖、会话恢复；
//! - `nova-automation` MCP 以单行点分 TOML 覆盖挂载（不改写用户 `config.toml`）；
//! - 每 PTY 独占本地回环 WebSocket 代理连接同安装 `codex app-server`（强制 `NO_PROXY` 放行 `127.0.0.1`），
//!   实时同步阶段、模型、子代理、世界线问答、交互式提问卡片（支持左侧直接点击提交）与实时配额；
//! - 离线历史、搜索与换号接力直接读取 Codex 原生 rollout JSONL，不向 Nova `threads/*.json` 冗余写入对话正文。

pub(crate) mod accounts;
pub(crate) mod quota;
pub(crate) mod rollout;

use super::*;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader},
    net::{TcpListener, TcpStream},
    process::{Child as Server, Command},
    sync::mpsc,
    time::{timeout, Duration},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        handshake::server::{Request, Response},
        Message as Frame,
    },
    WebSocketStream,
};

const AUTH_ENV: &str = "NOVA_CODEX_TUI_TOKEN";

/// 解析本地 Codex CLI 原生可执行文件路径。
/// Windows 上跳过 npm/pnpm/bun 生成的 `.cmd`/`.ps1` 包装脚本，直接定位平台原生 `codex.exe`，
/// 避免 `cmd.exe` 对含引号/换行/空格的参数进行二次转义。
pub(crate) fn resolve_program(configured: &str) -> Result<PathBuf, String> {
    let name = configured.trim().trim_matches(['"', '\'']);
    let name = if name.is_empty() { "codex" } else { name };
    let program = crate::acp::resolve_program_on_path(name)
        .ok_or_else(|| format!("未找到 Codex CLI（{name}），请检查「模型后端」设置或 PATH"))?;

    #[cfg(windows)]
    if program
        .extension()
        .is_some_and(|ext| !ext.eq_ignore_ascii_case("exe"))
    {
        if let Some(native) = find_windows_native_codex_exe(&program) {
            return Ok(native);
        }
        return Err(
            "未找到 npm 安装的 Codex 原生程序，请在「设置 → 模型后端 → Codex CLI」中填写 codex.exe 的完整路径"
                .into(),
        );
    }

    Ok(program)
}

#[cfg(any(windows, test))]
pub(crate) fn find_windows_native_codex_exe(wrapper: &Path) -> Option<PathBuf> {
    let parent = wrapper.parent()?;
    let node_modules = parent.join("node_modules");
    let pkg_root = node_modules.join("@openai").join("codex");
    for (arch, triple) in [
        ("x64", "x86_64-pc-windows-msvc"),
        ("arm64", "aarch64-pc-windows-msvc"),
    ] {
        let candidates = [
            pkg_root
                .join("node_modules")
                .join(format!("@openai/codex-win32-{arch}")),
            node_modules.join(format!("@openai/codex-win32-{arch}")),
            pkg_root.clone(),
        ];
        for package in candidates {
            for folder in ["bin", "codex"] {
                let native = package
                    .join("vendor")
                    .join(triple)
                    .join(folder)
                    .join("codex.exe");
                if native.is_file() {
                    return Some(native);
                }
            }
        }
    }
    None
}

fn toml_quoted(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

fn toml_string_array(items: &[String]) -> String {
    let inner = items
        .iter()
        .map(|s| toml_quoted(s))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

/// 生成会话级预信任工作区的 `-c` 覆盖参数，避免新目录首次弹出 Workspace Trust 确认框吞掉首条消息。
pub(crate) fn trusted_project_config_args(cwd: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let simplified = dunce::simplified(cwd).to_string_lossy().into_owned();
    if !simplified.is_empty() {
        paths.push(simplified);
    }
    if let Ok(canon) = dunce::canonicalize(cwd) {
        let canon_str = canon.to_string_lossy().into_owned();
        if !canon_str.is_empty() && !paths.contains(&canon_str) {
            paths.push(canon_str);
        }
    }
    let mut out = Vec::with_capacity(paths.len() * 2);
    for p in paths {
        out.push("-c".into());
        out.push(format!("projects.{}.trust_level=\"trusted\"", toml_quoted(&p)));
    }
    out
}

/// 以单行点分 TOML `-c` 参数注入 `nova-automation` MCP（绝不使用多行 `toml::Value::Table::to_string()`）。
pub(crate) fn automation_mcp_config_args_for(
    exe: &Path,
    data_dir: &Path,
    tid: &str,
    pty: &str,
) -> Vec<String> {
    use crate::automation_mcp as mcp;
    let context = crate::orchestrator::delegate::terminal_context_token(tid, pty);
    let args = vec![
        mcp::MCP_AUTOMATION_CLI_FLAG.to_string(),
        "--internal".to_string(),
        "--data-dir".to_string(),
        dunce::simplified(data_dir).to_string_lossy().into_owned(),
        "--orchestrator-context".to_string(),
        context,
    ];
    vec![
        "-c".into(),
        format!(
            "mcp_servers.{}.command={}",
            mcp::SERVER_NAME,
            toml_quoted(&dunce::simplified(exe).to_string_lossy())
        ),
        "-c".into(),
        format!(
            "mcp_servers.{}.args={}",
            mcp::SERVER_NAME,
            toml_string_array(&args)
        ),
    ]
}

fn build_automation_mcp_config(
    state: &AppState,
    tid: &str,
    pty: &str,
) -> Result<(Vec<String>, crate::automation_mcp::AutomationMcpDiscovery), String> {
    let endpoint = state.automation_mcp.ensure_internal_endpoint()?;
    let exe = crate::automation_mcp::current_executable_path()?;
    let args = automation_mcp_config_args_for(&exe, &state.config_dir, tid, pty);
    Ok((args, endpoint))
}

/// 组装 Codex TUI 进程参数：启用 alt-screen、禁用启动更新提示、预信任工作区、按配置启用 Bypass 与模型/恢复。
pub(crate) fn tui_args(
    addr: std::net::SocketAddr,
    cwd: &Path,
    bypass_permissions: bool,
    model: &str,
    resume: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut args = vec![
        "--remote".into(),
        format!("ws://{addr}"),
        "--remote-auth-token-env".into(),
        AUTH_ENV.into(),
        "-c".into(),
        "tui.alternate_screen=\"always\"".into(),
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ];
    args.extend(trusted_project_config_args(cwd));
    if bypass_permissions {
        args.push("--dangerously-bypass-approvals-and-sandbox".into());
    }
    let model = model.trim();
    if !model.is_empty() {
        if model.starts_with('-') || model.chars().any(char::is_control) {
            return Err("Codex CLI 启动模型无效".into());
        }
        args.extend(["--model".into(), model.into()]);
    }
    if let Some(id) = resume {
        let id = uuid::Uuid::parse_str(id).map_err(|_| "Codex CLI 会话 ID 无效")?;
        args.extend(["resume".into(), id.to_string()]);
    }
    Ok(args)
}

/// 组装配套 `codex app-server` 进程参数。
pub(crate) fn server_args(
    cwd: &Path,
    bypass_permissions: bool,
    mcp_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "app-server".into(),
        "-c".into(),
        "check_for_update_on_startup=false".into(),
    ];
    args.extend(trusted_project_config_args(cwd));
    if bypass_permissions {
        args.push("-c".into());
        args.push("approval_policy=\"never\"".into());
        args.push("-c".into());
        args.push("sandbox_mode=\"danger-full-access\"".into());
    }
    args.extend(mcp_args.iter().cloned());
    args
}

/// 确保 `NO_PROXY` / `no_proxy` 始终包含回环地址，防止 `codex --remote ws://127.0.0.1:...` 被系统代理劫持。
pub(crate) fn merge_loopback_no_proxy(existing: Option<&str>) -> String {
    let mut rules: Vec<String> = Vec::new();
    let mut push_unique = |item: &str| {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !rules.iter().any(|r| r.eq_ignore_ascii_case(trimmed)) {
            rules.push(trimmed.to_string());
        }
    };
    if let Some(raw) = existing {
        for part in raw.split(',') {
            push_unique(part);
        }
    }
    for host in ["127.0.0.1", "localhost", "::1"] {
        push_unique(host);
    }
    rules.join(",")
}

fn ensure_loopback_no_proxy_on_builder(command: &mut CommandBuilder) {
    let existing = command
        .iter_extra_env_as_str()
        .find_map(|(k, v)| k.eq_ignore_ascii_case("NO_PROXY").then(|| v.to_string()))
        .or_else(|| std::env::var("NO_PROXY").ok())
        .or_else(|| std::env::var("no_proxy").ok());
    let merged = merge_loopback_no_proxy(existing.as_deref());
    command.env("NO_PROXY", &merged);
    command.env("no_proxy", &merged);
}

/// 为一次性 `tokio::process::Command`（如 `codex login`、配额查询、模型刷新）注入 Windows 系统代理。
pub(crate) fn apply_codex_tokio_proxy_env(command: &mut Command) {
    #[cfg(windows)]
    {
        let (enabled, server, bypass, _) = crate::path_env::windows_system_proxy();
        let env_var = |upper: &str, lower: &str| {
            std::env::var(upper)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var(lower).ok().filter(|v| !v.trim().is_empty()))
        };
        let existing_http = env_var("HTTP_PROXY", "http_proxy");
        let existing_https = env_var("HTTPS_PROXY", "https_proxy");
        let existing_all = env_var("ALL_PROXY", "all_proxy");
        let existing_no_proxy = env_var("NO_PROXY", "no_proxy");
        if enabled != 0 {
            for (key, value) in terminal_proxy_env(
                &server,
                &bypass,
                existing_http.as_deref(),
                existing_https.as_deref(),
                existing_all.as_deref(),
                existing_no_proxy.as_deref(),
            ) {
                command.env(&key, &value);
            }
        }
    }
    let existing = std::env::var("NO_PROXY")
        .ok()
        .or_else(|| std::env::var("no_proxy").ok());
    let merged = merge_loopback_no_proxy(existing.as_deref());
    command.env("NO_PROXY", &merged);
    command.env("no_proxy", &merged);
}

// ============================================================================
// 自定义 Shell 命令中的 `codex` 重写（对齐 `rewrite_agy_init_command` / `rewrite_devin_init_command`）
// ============================================================================

pub(crate) fn is_codex_executable(token: &str, configured_path: &str) -> bool {
    let unquoted = token.trim().trim_matches('"').trim_matches('\'');
    if unquoted.is_empty() {
        return false;
    }
    let name = Path::new(unquoted)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "codex" | "codex.exe" | "codex.cmd" | "codex.bat" | "codex.ps1"
    ) {
        return true;
    }
    let cfg = configured_path.trim().trim_matches('"').trim_matches('\'');
    if cfg.is_empty() {
        return false;
    }
    if cfg!(windows) {
        if unquoted.eq_ignore_ascii_case(cfg) {
            return true;
        }
        let cfg_name = Path::new(cfg)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(cfg)
            .to_ascii_lowercase();
        !cfg_name.is_empty() && name == cfg_name
    } else {
        unquoted == cfg
    }
}

pub(crate) fn is_codex_non_interactive_tail(tail: &str) -> bool {
    let tokens = split_shell_tokens(tail);
    let Some(first) = tokens.first() else {
        return false;
    };
    if matches!(
        first.as_str(),
        "exec"
            | "e"
            | "review"
            | "login"
            | "logout"
            | "mcp"
            | "plugin"
            | "app-server"
            | "remote-control"
            | "app"
            | "completion"
            | "update"
            | "doctor"
            | "sandbox"
            | "debug"
            | "queue"
            | "archive"
            | "delete"
            | "migrate-rollouts"
            | "migrate-nfs-db"
            | "unarchive"
            | "exec-server"
            | "features"
            | "help"
    ) {
        return true;
    }
    tokens
        .iter()
        .any(|tok| matches!(tok.as_str(), "-h" | "--help" | "-V" | "--version"))
}

pub(crate) fn interactive_codex_line<'a>(
    line: &'a str,
    codex_path: &str,
) -> Option<(&'a str, &'a str, &'a str, &'a str)> {
    let (indent, prefix, exe_tok, tail) = split_interactive_command(line)?;
    if !is_codex_executable(exe_tok, codex_path) || is_codex_non_interactive_tail(tail) {
        return None;
    }
    Some((indent, prefix, exe_tok, tail))
}

pub(crate) fn rewrite_codex_line(
    line: &str,
    codex_path: &str,
    resume_id: Option<&str>,
) -> Option<String> {
    let (indent, prefix, exe_tok, tail) = interactive_codex_line(line, codex_path)?;
    let tokens = split_shell_tokens(tail);
    let has_resume = tokens
        .iter()
        .any(|tok| matches!(tok.as_str(), "resume" | "fork"));
    let mut suffix = String::new();
    if let Some(sid) = resume_id.filter(|id| rollout::is_valid_codex_session_id(id) && !has_resume)
    {
        suffix.push_str(" resume ");
        suffix.push_str(sid);
    }
    Some(format!("{indent}{prefix}{exe_tok}{tail}{suffix}"))
}

pub(crate) fn rewrite_codex_init_command(
    raw: &str,
    codex_path: &str,
    resume_id: Option<&str>,
) -> Option<String> {
    let mut matched = false;
    let mut lines = Vec::new();
    for line in raw.replace("\r\n", "\n").split('\n') {
        if let Some(updated) = rewrite_codex_line(line, codex_path, resume_id) {
            matched = true;
            lines.push(updated);
        } else {
            lines.push(line.to_string());
        }
    }
    matched.then(|| lines.join("\n"))
}

// ============================================================================
// 活跃桥接注册表（实时世界线缓存 + 交互式提问直接提交）
// ============================================================================

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAskSubmissionItem {
    #[serde(default)]
    pub selected_indices: Vec<usize>,
    #[serde(default)]
    pub custom_text: String,
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Clone, Debug)]
struct PendingCodexAsk {
    ask_id: String,
    rpc_id: Value,
    question_ids: Vec<String>,
    questions: Vec<AgyAskQuestion>,
}

struct LiveCodexBridge {
    session_id: String,
    inject_tx: mpsc::UnboundedSender<String>,
    live_turns: Arc<Mutex<Vec<AgyTurn>>>,
    pending_asks: Arc<Mutex<Vec<PendingCodexAsk>>>,
}

fn live_bridges() -> &'static Mutex<HashMap<String, LiveCodexBridge>> {
    static BRIDGES: OnceLock<Mutex<HashMap<String, LiveCodexBridge>>> = OnceLock::new();
    BRIDGES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 若目标线程当前存在运行中的 Codex 桥接会话，返回其实时世界线（包含尚未落盘的待回答提问）。
pub(crate) fn live_turns_for_thread(thread_id: &str) -> Option<Vec<AgyTurn>> {
    let guard = live_bridges().lock().unwrap_or_else(|e| e.into_inner());
    let bridge = guard.get(thread_id)?;
    let turns = bridge
        .live_turns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    (!turns.is_empty()).then_some(turns)
}

/// 构造发往 `codex app-server` 的 `ToolRequestUserInputResponse` JSON-RPC 回包。
pub(crate) fn build_codex_ask_rpc_response(
    rpc_id: &Value,
    question_ids: &[String],
    questions: &[AgyAskQuestion],
    submissions: &[CodexAskSubmissionItem],
) -> Value {
    let mut answers_map = serde_json::Map::new();
    for (idx, q) in questions.iter().enumerate() {
        let qid = question_ids
            .get(idx)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("q_{}", idx + 1));
        let sub = submissions.get(idx);
        let mut chosen: Vec<String> = Vec::new();
        if let Some(sub) = sub {
            if !sub.skipped {
                for &opt_idx in &sub.selected_indices {
                    if let Some(label) = q.options.get(opt_idx) {
                        if !chosen.contains(label) {
                            chosen.push(label.clone());
                        }
                    }
                }
                let custom = sub.custom_text.trim();
                if !custom.is_empty() {
                    chosen.push(custom.to_string());
                }
            }
        }
        answers_map.insert(qid, json!({ "answers": chosen }));
    }
    json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "result": { "answers": answers_map }
    })
}

/// 从世界线卡片或远程端直接向运行中的 Codex `app-server` 提交提问回答（TUI 收到 `serverRequest/resolved` 后自动关闭弹框）。
pub(crate) fn submit_live_codex_ask(
    thread_id: &str,
    ask_id: &str,
    submissions: &[CodexAskSubmissionItem],
) -> Result<(), String> {
    let (tx, rpc_payload) = {
        let guard = live_bridges().lock().unwrap_or_else(|e| e.into_inner());
        let bridge = guard
            .get(thread_id)
            .ok_or_else(|| "Codex CLI 终端未运行，无法提交回答".to_string())?;
        let asks = bridge.pending_asks.lock().unwrap_or_else(|e| e.into_inner());
        let pending = asks
            .iter()
            .rev()
            .find(|a| a.ask_id == ask_id || ask_id.is_empty())
            .ok_or_else(|| "该提问已关闭或已在右侧终端处理".to_string())?;
        let resp = build_codex_ask_rpc_response(
            &pending.rpc_id,
            &pending.question_ids,
            &pending.questions,
            submissions,
        );
        (bridge.inject_tx.clone(), resp.to_string())
    };
    tx.send(rpc_payload)
        .map_err(|_| "Codex CLI 桥接连接已关闭".to_string())
}

/// 跳过/取消当前运行中 Codex 会话的待回答提问。
pub(crate) fn skip_live_codex_ask(thread_id: &str, ask_id: &str) -> Result<(), String> {
    let empty_subs: Vec<CodexAskSubmissionItem> = Vec::new();
    submit_live_codex_ask(thread_id, ask_id, &empty_subs)
}

// ============================================================================
// 启动、账号绑定与回环桥接
// ============================================================================

fn pin_codex_terminal_account(
    thread: &mut crate::threads::Thread,
    account_id: &str,
) -> bool {
    let config = thread
        .terminal_config
        .get_or_insert_with(|| crate::threads::TerminalSessionConfig {
            menu_item_id: None,
            mode: crate::settings::TerminalMenuMode::Codex,
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: None,
            codex_account_id: None,
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        });
    if config.codex_account_id.as_deref() == Some(account_id) {
        return false;
    }
    config.codex_account_id = Some(account_id.to_string());
    true
}

pub(super) async fn launch(
    app: AppHandle,
    state: &AppState,
    manager: TerminalManager,
    id: String,
    tid: String,
    cwd: PathBuf,
    size: PtySize,
    channel: Channel<TerminalEvent>,
    cfg: &crate::threads::TerminalSessionConfig,
    allow_resume: bool,
    launch: &super::Launch<'_>,
) -> Result<TerminalCreateResult, String> {
    let path = state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .codex_cli_path
        .clone();
    let program = resolve_program(&path)?;

    // 1. 解析并固定账号隔离目录（对齐反重力 CLI 的账号隔离与首次自动绑定机制）
    let configured_account_id = cfg
        .codex_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let codex_accounts = state.codex_accounts.clone();
    let app_for_account = app.clone();
    let (pinned_account_id, isolated_codex_home, needs_pin) =
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(acc_id) = configured_account_id {
                let home = codex_accounts.prepare_terminal_account_home(&acc_id)?;
                Ok::<_, String>((Some(acc_id), Some(home), false))
            } else if let Some(acc_id) =
                codex_accounts.resolve_or_sync_current_terminal_account(Some(&app_for_account))?
            {
                let home = codex_accounts.prepare_terminal_account_home(&acc_id)?;
                Ok((Some(acc_id), Some(home), true))
            } else {
                Ok((None, None, false))
            }
        })
        .await
        .map_err(|e| e.to_string())??;

    if needs_pin {
        if let Some(ref acc_id) = pinned_account_id {
            let changed = {
                let mut store = state.store.lock().map_err(|e| e.to_string())?;
                if let Some(thread) = store.get_mut(&tid) {
                    let changed = pin_codex_terminal_account(thread, acc_id);
                    if changed {
                        store.save_thread(&tid);
                    }
                    changed
                } else {
                    false
                }
            };
            if changed {
                let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
            }
        }
    }

    let effective_codex_home = isolated_codex_home
        .clone()
        .or_else(|| state.codex_accounts.base_codex_home());

    let (saved_session_id, saved_rollout_path) = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store
            .get(&tid)
            .map(|t| (t.codex_session_id.clone(), t.codex_rollout_path.clone()))
            .unwrap_or((None, None))
    };

    let remote_resume = matches!(launch, super::Launch::Starlink(_));
    let resume_id = if allow_resume {
        saved_session_id.as_deref().filter(|sid| {
            effective_codex_home.as_deref().is_some_and(|home| {
                if remote_resume {
                    rollout::has_bound_session(home, sid)
                } else {
                    rollout::codex_session_exists(home, sid, saved_rollout_path.as_deref())
                }
            })
        })
    } else {
        None
    };

    if remote_resume && resume_id.is_none() {
        return Err("原 Codex 会话存档不可用，请在目标电脑检查账号和记录".into());
    }
    if matches!(launch, super::Launch::Advisor) && saved_session_id.is_some() && resume_id.is_none() {
        return Err("无法恢复 Codex CLI 历史，请检查账号及会话记录，或重置指挥会话绑定".into());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("创建 Codex 本地连接失败：{e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let token = uuid::Uuid::new_v4().to_string();

    let mut tui = CommandBuilder::new(program.as_os_str());
    tui.cwd(dunce::simplified(&cwd));
    tui.args(tui_args(
        addr,
        &cwd,
        cfg.bypass_permissions,
        cfg.model.trim(),
        resume_id,
    )?);
    apply_terminal_env(&mut tui, Some(TerminalCliKind::Codex));
    ensure_loopback_no_proxy_on_builder(&mut tui);
    if let Some(ref home) = isolated_codex_home {
        tui.env("CODEX_HOME", home);
    }

    let (mcp_args, automation_endpoint) = match build_automation_mcp_config(state, &tid, &id) {
        Ok((args, endpoint)) => (args, Some(endpoint)),
        Err(err) => {
            let _ = app.emit(
                crate::acp::EV_LOG,
                format!("[Codex] 未挂载 nova-automation MCP：{err}"),
            );
            (Vec::new(), None)
        }
    };

    let mut server = Command::new(&program);
    server
        .args(server_args(&cwd, cfg.bypass_permissions, &mcp_args))
        .current_dir(dunce::simplified(&cwd))
        .envs(tui.iter_extra_env_as_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(ref endpoint) = automation_endpoint {
        server.env(crate::automation_mcp::ENV_MCP_AUTOMATION_URL, &endpoint.url);
        server.env(
            crate::automation_mcp::ENV_MCP_AUTOMATION_TOKEN,
            &endpoint.token,
        );
    }
    let orchestrator_ctx = crate::orchestrator::delegate::terminal_context_token(&tid, &id);
    server.env(
        crate::automation_mcp::ORCHESTRATOR_CONTEXT_ENV,
        &orchestrator_ctx,
    );
    #[cfg(windows)]
    server.creation_flags(0x08000000);

    // 一次性令牌仅注入 TUI，不暴露给 app-server 及工具子进程。
    tui.env(AUTH_ENV, &token);

    launch.recheck()?;
    let child = server
        .spawn()
        .map_err(|e| format!("启动 Codex app-server 失败：{e}"))?;
    if let Some(pid) = child.id() {
        crate::acp::assign_pid_to_agent_job(pid);
    }

    let channel_id = Some(channel.id());
    let is_remote = super::is_remote_channel(&app, channel.id());
    let (m, sid, thread, out) = (manager.clone(), id.clone(), tid.clone(), channel.clone());
    tauri::async_runtime::spawn_blocking(move || {
        start_with_kind(
            m,
            sid,
            Some(thread),
            Some(TerminalCliKind::Codex),
            true,
            tui,
            size,
            channel_id,
            is_remote,
            move |event| out.send(event).map_err(|e| e.to_string()),
        )
    })
    .await
    .map_err(|e| e.to_string())??;

    let session = manager.get(&id)?;
    let (inject_tx, inject_rx) = mpsc::unbounded_channel::<String>();
    let live_turns = Arc::new(Mutex::new(Vec::<AgyTurn>::new()));
    let pending_asks = Arc::new(Mutex::new(Vec::<PendingCodexAsk>::new()));

    {
        let mut guard = live_bridges().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            tid.clone(),
            LiveCodexBridge {
                session_id: id.clone(),
                inject_tx,
                live_turns: live_turns.clone(),
                pending_asks: pending_asks.clone(),
            },
        );
    }

    let session_id = id.clone();
    let tid_cleanup = tid.clone();
    let sid_cleanup = id.clone();
    tauri::async_runtime::spawn(async move {
        let mut observer = Observer {
            app,
            manager,
            id,
            tid,
            account_id: pinned_account_id,
            codex_home: effective_codex_home,
            bind: allow_resume || saved_session_id.is_none(),
            saved: saved_session_id,
            live_turns,
            pending_asks,
        };
        let closed = async {
            loop {
                let wake = session.watcher_notify.notified();
                if session.is_closed() {
                    break;
                }
                wake.await;
            }
        };
        tokio::select! {
            _ = closed => {}
            result = bridge(listener, token, child, inject_rx, |tracker, update| observer.publish(tracker, update)) => {
                if let Err(err) = result {
                    if !session.is_closed() {
                        let _ = channel.send(TerminalEvent::Error {
                            message: format!("Codex CLI 本地连接异常：{err}"),
                        });
                        session.stop();
                    }
                }
            }
        }
        {
            let mut guard = live_bridges().lock().unwrap_or_else(|e| e.into_inner());
            if guard
                .get(&tid_cleanup)
                .is_some_and(|entry| entry.session_id == sid_cleanup)
            {
                guard.remove(&tid_cleanup);
            }
        }
        observer
            .manager
            .clear_agy_session(&observer.app, &observer.id);
    });

    Ok(TerminalCreateResult {
        init_command: None,
        alt_screen: true,
        cli_kind: Some(TerminalCliKind::Codex.as_str()),
        session_id: Some(session_id),
        viewer_id: Some(1),
        reused: false,
        primary: true,
        cols: Some(size.cols),
        rows: Some(size.rows),
    })
}

async fn connect(
    listener: TcpListener,
    token: String,
) -> anyhow::Result<WebSocketStream<TcpStream>> {
    let expected = format!("Bearer {token}");
    loop {
        let (stream, _) = listener.accept().await?;
        stream.set_nodelay(true)?;
        let handshake = accept_hdr_async(stream, |req: &Request, res: Response| {
            if req
                .headers()
                .get("authorization")
                .is_some_and(|h| h.as_bytes() == expected.as_bytes())
            {
                Ok(res)
            } else {
                Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(403)
                    .body(None)
                    .unwrap())
            }
        });
        if let Ok(Ok(socket)) = timeout(Duration::from_secs(5), handshake).await {
            return Ok(socket);
        }
    }
}

async fn bridge(
    listener: TcpListener,
    token: String,
    mut child: Server,
    mut inject_rx: mpsc::UnboundedReceiver<String>,
    mut publish: impl FnMut(&Tracker, Update),
) -> anyhow::Result<()> {
    let mut tracker = Tracker::default();
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("app-server 缺少标准输入"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("app-server 缺少标准输出"))?;
    let stderr_tail = Arc::new(Mutex::new(String::new()));
    if let Some(stderr) = child.stderr.take() {
        let tail_ref = stderr_tail.clone();
        tauri::async_runtime::spawn(async move {
            let mut err_lines = TokioBufReader::new(stderr).lines();
            while let Ok(Some(line)) = err_lines.next_line().await {
                let mut buf = tail_ref.lock().unwrap_or_else(|e| e.into_inner());
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
                if buf.len() > 8192 {
                    let cut = buf.len() - 4096;
                    let start = buf.ceil_char_boundary(cut);
                    buf.drain(..start);
                }
            }
        });
    }

    let mut lines = TokioBufReader::new(output).lines();
    let mut socket = tokio::select! {
        socket = timeout(Duration::from_secs(90), connect(listener, token)) => socket??,
        status = child.wait() => {
            let diag = stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
            let summary = diag.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
            if summary.is_empty() {
                anyhow::bail!("app-server 启动失败（{}）", status?);
            } else {
                anyhow::bail!("app-server 启动失败（{}）：{summary}", status?);
            }
        }
    };

    loop {
        tokio::select! {
            frame = socket.next() => match frame.transpose()? {
                Some(Frame::Text(text)) => {
                    if let Some(update) = tracker.observe_client_message(&text) {
                        publish(&tracker, update);
                    }
                    input.write_all(text.as_bytes()).await?;
                    input.write_all(b"\n").await?;
                    input.flush().await?;
                }
                Some(Frame::Close(_)) | None => return Ok(()),
                _ => {}
            },
            injected = inject_rx.recv() => {
                if let Some(text) = injected {
                    if let Some(update) = tracker.observe_client_message(&text) {
                        publish(&tracker, update);
                    }
                    input.write_all(text.as_bytes()).await?;
                    input.write_all(b"\n").await?;
                    input.flush().await?;
                }
            },
            line = lines.next_line() => {
                let Some(line) = line? else {
                    let diag = stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
                    let summary = diag.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
                    if summary.is_empty() {
                        anyhow::bail!("app-server 已退出");
                    } else {
                        anyhow::bail!("app-server 已退出：{summary}");
                    }
                };
                if let Ok(event) = serde_json::from_str::<Value>(&line) {
                    if let Some(update) = tracker.receive(&event) {
                        publish(&tracker, update);
                    }
                }
                socket.send(Frame::text(line)).await?;
            }
        }
    }
}

// ============================================================================
// 实时状态、世界线、交互式提问、子代理与配额追踪器
// ============================================================================

#[derive(Clone, Debug)]
struct LiveAskEntry {
    ask_id: String,
    rpc_id: Value,
    turn_id: String,
    question_ids: Vec<String>,
    block: AgyAskBlock,
}

#[derive(Default)]
struct Tracker {
    pending_rpc: HashMap<String, PendingRpc>,
    current: String,
    rollout_path: Option<String>,
    model: Option<String>,
    phase: Option<AgyAgentPhase>,
    turns: Vec<AgyTurn>,
    turn_index_by_id: HashMap<String, usize>,
    seen_item_ids: HashSet<(String, String)>,
    live_asks: Vec<LiveAskEntry>,
    active_subagents: HashSet<String>,
    active_commands: HashSet<String>,
    turn_cancelled: bool,
    step_counter: u64,
}

enum PendingRpc {
    Open,
    History(String),
}

#[derive(Default)]
struct Update {
    title: Option<String>,
    turns_changed: bool,
    asks_changed: bool,
    state_changed: bool,
    rebound_session: bool,
    rate_limits: Option<Value>,
}

fn parse_item_text_and_images(item: &Value) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    let mut has_inline_image = false;
    if let Some(arr) = item["content"].as_array() {
        for part in arr {
            match part["type"].as_str().unwrap_or("") {
                "text" | "Text" | "input_text" | "output_text" => {
                    if let Some(s) = part["text"].as_str() {
                        parts.push(s.to_string());
                    }
                }
                "localImage" | "local_image" => {
                    if let Some(p) = part["path"].as_str().map(str::trim).filter(|s| !s.is_empty())
                    {
                        images.push(p.to_string());
                    }
                }
                "image" | "input_image" => has_inline_image = true,
                _ => {}
            }
        }
    } else if let Some(s) = item["text"].as_str() {
        parts.push(s.to_string());
    }
    if has_inline_image && images.is_empty() && !parts.iter().any(|s| s.contains("[Image #")) {
        parts.insert(0, "[图片]".to_string());
    }
    (parts.join("\n"), images)
}

impl Tracker {
    fn ensure_turn_for_user(
        &mut self,
        turn_id: &str,
        prompt: String,
        images: Vec<String>,
        ts: i64,
        model: Option<String>,
    ) -> bool {
        if let Some(&idx) = self.turn_index_by_id.get(turn_id) {
            if let Some(t) = self.turns.get_mut(idx) {
                let mut changed = false;
                if t.prompt.is_empty() && !prompt.is_empty() {
                    t.prompt = prompt;
                    changed = true;
                }
                if t.images.is_empty() && !images.is_empty() {
                    t.images = images;
                    changed = true;
                }
                return changed;
            }
        }
        // 新轮次到来时，将上一轮遗留的 pending ask 标记为取消
        if let Some(prev) = self.turns.last_mut() {
            for ask in &mut prev.asks {
                if ask.status == AgyAskStatus::Pending {
                    ask.status = AgyAskStatus::Cancelled;
                }
            }
        }
        let idx = self.turns.len();
        self.turns.push(AgyTurn {
            index: idx + 1,
            prompt,
            images,
            prompt_timestamp: ts,
            model,
            ..Default::default()
        });
        if !turn_id.is_empty() {
            self.turn_index_by_id.insert(turn_id.to_string(), idx);
        }
        true
    }

    fn append_turn_response(
        &mut self,
        turn_id: &str,
        item_id: &str,
        text: String,
        ts: i64,
        model: Option<String>,
    ) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        if !item_id.is_empty()
            && !self
                .seen_item_ids
                .insert((turn_id.to_string(), item_id.to_string()))
        {
            return false;
        }
        let target_idx = self
            .turn_index_by_id
            .get(turn_id)
            .copied()
            .or_else(|| self.turns.len().checked_sub(1));
        let Some(idx) = target_idx else {
            return false;
        };
        let Some(turn) = self.turns.get_mut(idx) else {
            return false;
        };
        self.step_counter += 1;
        let resp_ts = (ts > 0).then_some(ts);
        turn.responses.push(AgyTurnResponse {
            step_index: self.step_counter,
            text: trimmed.to_string(),
            timestamp: resp_ts,
            model: model.clone(),
        });
        turn.response = Some(trimmed.to_string());
        turn.response_timestamp = resp_ts;
        if model.is_some() {
            turn.model = model;
        }
        true
    }

    fn upsert_process_item(&mut self, turn_id: &str, item: AgyProcessItem) -> bool {
        let target_idx = self
            .turn_index_by_id
            .get(turn_id)
            .copied()
            .or_else(|| self.turns.len().checked_sub(1));
        let Some(idx) = target_idx else {
            return false;
        };
        let Some(turn) = self.turns.get_mut(idx) else {
            return false;
        };
        if let Some(existing) = turn.process_items.iter_mut().find(|p| p.id == item.id) {
            if !item.title.is_empty() {
                existing.title = item.title;
            }
            if item.status.is_some() {
                existing.status = item.status;
            }
            if !item.locations.is_empty() {
                existing.locations = item.locations;
            }
            if item.input_preview.is_some() {
                existing.input_preview = item.input_preview;
            }
            if item.output_preview.is_some() {
                existing.output_preview = item.output_preview;
            }
            if item.duration_ms.is_some() {
                existing.duration_ms = item.duration_ms;
            }
        } else {
            turn.process_items.push(item);
        }
        true
    }

    fn ingest_codex_progress_item(
        &mut self,
        item: &Value,
        turn_id: &str,
        started: bool,
        ts: i64,
    ) -> bool {
        let item_type = item["type"].as_str().unwrap_or("");
        let raw_id = item["id"].as_str().unwrap_or("");
        let proc_status = if started {
            "in_progress"
        } else {
            let st = item["status"].as_str().unwrap_or("").to_ascii_lowercase();
            let exit_code = item["exitCode"].as_i64().or_else(|| item["exit_code"].as_i64());
            if matches!(st.as_str(), "failed" | "error" | "declined" | "cancelled" | "canceled")
                || exit_code.is_some_and(|c| c != 0)
            {
                "failed"
            } else {
                "completed"
            }
        };
        let duration_ms = item["durationMs"]
            .as_i64()
            .or_else(|| item["duration_ms"].as_i64())
            .or_else(|| {
                match (
                    item["startedAtMs"].as_i64(),
                    item["completedAtMs"].as_i64(),
                ) {
                    (Some(s), Some(e)) if e >= s => Some(e - s),
                    _ => None,
                }
            });

        match item_type {
            "reasoning" | "Reasoning" => {
                let text = item["summary"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().or_else(|| v["text"].as_str()))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .or_else(|| item["summary"].as_str().map(str::to_string))
                    .or_else(|| item["text"].as_str().map(str::to_string))
                    .unwrap_or_default();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return false;
                }
                self.step_counter += 1;
                let id = if raw_id.is_empty() {
                    format!("codex-thought:{}", self.step_counter)
                } else {
                    format!("codex-thought:{raw_id}")
                };
                self.upsert_process_item(
                    turn_id,
                    AgyProcessItem {
                        id,
                        step_index: self.step_counter,
                        item_type: "thought".into(),
                        kind: None,
                        title: truncate_cli_preview(trimmed, 4000),
                        status: None,
                        locations: Vec::new(),
                        input_preview: None,
                        output_preview: None,
                        timestamp: (ts > 0).then_some(ts),
                        duration_ms,
                    },
                )
            }
            "commandExecution" => {
                let cmd = item["command"]
                    .as_str()
                    .or_else(|| item["commandActions"].as_array().and_then(|a| a.first()).and_then(|v| v["command"].as_str()))
                    .unwrap_or("")
                    .trim();
                let title = if cmd.is_empty() {
                    "执行终端命令".to_string()
                } else {
                    format!("执行 {}", truncate_cli_preview(cmd, 96))
                };
                let out = item["aggregatedOutput"]
                    .as_str()
                    .or_else(|| item["output"].as_str())
                    .or_else(|| item["stdout"].as_str())
                    .map(|s| truncate_cli_preview(s, 2400))
                    .filter(|s| !s.is_empty());
                self.step_counter += 1;
                let id = if raw_id.is_empty() {
                    format!("codex-cmd:{}", self.step_counter)
                } else {
                    format!("codex-cmd:{raw_id}")
                };
                self.upsert_process_item(
                    turn_id,
                    AgyProcessItem {
                        id,
                        step_index: self.step_counter,
                        item_type: "tool".into(),
                        kind: Some("execute".into()),
                        title,
                        status: Some(proc_status.into()),
                        locations: Vec::new(),
                        input_preview: (!cmd.is_empty()).then(|| truncate_cli_preview(cmd, 1200)),
                        output_preview: out,
                        timestamp: (ts > 0).then_some(ts),
                        duration_ms,
                    },
                )
            }
            "fileChange" => {
                let mut locations = Vec::new();
                let mut names = Vec::new();
                if let Some(changes) = item["changes"].as_array() {
                    for ch in changes {
                        if let Some(p) = ch["path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            let base = p.rsplit(['/', '\\']).next().unwrap_or(p);
                            names.push(base.to_string());
                            locations.push(AgyProcessLocation {
                                path: p.to_string(),
                                line: None,
                            });
                        }
                    }
                }
                let title = if names.is_empty() {
                    "修改文件".to_string()
                } else if names.len() == 1 {
                    format!("编辑 {}", names[0])
                } else {
                    format!("编辑 {} 等 {} 个文件", names[0], names.len())
                };
                self.step_counter += 1;
                let id = if raw_id.is_empty() {
                    format!("codex-file:{}", self.step_counter)
                } else {
                    format!("codex-file:{raw_id}")
                };
                self.upsert_process_item(
                    turn_id,
                    AgyProcessItem {
                        id,
                        step_index: self.step_counter,
                        item_type: "tool".into(),
                        kind: Some("edit".into()),
                        title,
                        status: Some(proc_status.into()),
                        locations,
                        input_preview: None,
                        output_preview: None,
                        timestamp: (ts > 0).then_some(ts),
                        duration_ms,
                    },
                )
            }
            "webSearch" => {
                let query = item["query"].as_str().unwrap_or("").trim();
                let title = if query.is_empty() {
                    "搜索网页".to_string()
                } else {
                    format!("搜索网页 {}", truncate_cli_preview(query, 80))
                };
                self.step_counter += 1;
                let id = if raw_id.is_empty() {
                    format!("codex-web:{}", self.step_counter)
                } else {
                    format!("codex-web:{raw_id}")
                };
                self.upsert_process_item(
                    turn_id,
                    AgyProcessItem {
                        id,
                        step_index: self.step_counter,
                        item_type: "tool".into(),
                        kind: Some("search".into()),
                        title,
                        status: Some(proc_status.into()),
                        locations: Vec::new(),
                        input_preview: (!query.is_empty()).then(|| truncate_cli_preview(query, 1200)),
                        output_preview: None,
                        timestamp: (ts > 0).then_some(ts),
                        duration_ms,
                    },
                )
            }
            "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" | "subAgentActivity" => {
                let tool_name = item["tool"]
                    .as_str()
                    .or_else(|| item["name"].as_str())
                    .or_else(|| item["server"].as_str())
                    .unwrap_or(item_type);
                let args = if !item["arguments"].is_null() {
                    &item["arguments"]
                } else {
                    &item["input"]
                };
                let (kind, title, locations, input_preview) =
                    classify_cli_tool_call(tool_name, args);
                let out = item["result"]
                    .as_str()
                    .or_else(|| item["output"].as_str())
                    .map(|s| truncate_cli_preview(s, 2400))
                    .or_else(|| {
                        (!item["result"].is_null())
                            .then(|| serde_json::to_string_pretty(&item["result"]).ok())
                            .flatten()
                            .map(|s| truncate_cli_preview(&s, 2400))
                    });
                self.step_counter += 1;
                let id = if raw_id.is_empty() {
                    format!("codex-tool:{}", self.step_counter)
                } else {
                    format!("codex-tool:{raw_id}")
                };
                self.upsert_process_item(
                    turn_id,
                    AgyProcessItem {
                        id,
                        step_index: self.step_counter,
                        item_type: "tool".into(),
                        kind: Some(kind),
                        title,
                        status: Some(proc_status.into()),
                        locations,
                        input_preview,
                        output_preview: out,
                        timestamp: (ts > 0).then_some(ts),
                        duration_ms,
                    },
                )
            }
            _ => false,
        }
    }

    fn ingest_item(
        &mut self,
        item: &Value,
        turn_id: &str,
        ts: i64,
        model: Option<String>,
    ) -> bool {
        let item_type = item["type"].as_str().unwrap_or("");
        let item_id = item["id"].as_str().unwrap_or("");
        let item_ts = item["startedAtMs"]
            .as_i64()
            .or_else(|| item["completedAtMs"].as_i64())
            .unwrap_or(ts);
        match item_type {
            "userMessage" | "UserMessage" => {
                let (text, images) = parse_item_text_and_images(item);
                if text.trim().is_empty() && images.is_empty() {
                    return false;
                }
                self.ensure_turn_for_user(turn_id, text.trim().to_string(), images, item_ts, model)
            }
            "agentMessage" | "AgentMessage" | "plan" | "Plan" => {
                let (text, _) = parse_item_text_and_images(item);
                self.append_turn_response(turn_id, item_id, text, item_ts, model)
            }
            "reasoning"
            | "Reasoning"
            | "commandExecution"
            | "fileChange"
            | "webSearch"
            | "mcpToolCall"
            | "dynamicToolCall"
            | "collabAgentToolCall"
            | "subAgentActivity" => self.ingest_codex_progress_item(item, turn_id, false, item_ts),
            _ => false,
        }
    }

    fn sync_ask_into_turns(&mut self, entry: &LiveAskEntry) {
        let target_idx = self
            .turn_index_by_id
            .get(&entry.turn_id)
            .copied()
            .or_else(|| self.turns.len().checked_sub(1));
        let Some(idx) = target_idx else {
            return;
        };
        let Some(turn) = self.turns.get_mut(idx) else {
            return;
        };
        if let Some(existing) = turn.asks.iter_mut().find(|a| a.id == entry.ask_id) {
            *existing = entry.block.clone();
        } else {
            turn.asks.push(entry.block.clone());
        }
    }

    /// 观察 TUI（或 Nova 桥接注入）发往 `app-server` 的 JSON-RPC 消息。
    fn observe_client_message(&mut self, text: &str) -> Option<Update> {
        let Ok(msg) = serde_json::from_str::<Value>(text) else {
            return None;
        };
        if let Some(method) = msg["method"].as_str() {
            if msg["id"].is_null() {
                return None;
            }
            let params = &msg["params"];
            let pending = match method {
                "thread/start" | "thread/resume" | "thread/fork"
                    if params["ephemeral"] != true =>
                {
                    PendingRpc::Open
                }
                "thread/turns/list" if params["threadId"] == self.current => {
                    PendingRpc::History(self.current.clone())
                }
                _ => return None,
            };
            self.pending_rpc.insert(msg["id"].to_string(), pending);
            return None;
        }

        // 若是客户端对 `item/tool/requestUserInput` 服务端请求的回包，立即解析回答更新卡片状态
        if !msg["id"].is_null() {
            let rpc_id = &msg["id"];
            if let Some(pos) = self.live_asks.iter().position(|a| &a.rpc_id == rpc_id) {
                let mut update = Update::default();
                let mut entry = self.live_asks[pos].clone();
                if let Some(result) = msg.get("result") {
                    let (status, raw) = rollout::apply_codex_ask_answers(
                        &mut entry.block.questions,
                        &entry.question_ids,
                        result,
                    );
                    entry.block.status = status;
                    entry.block.raw_answer = raw;
                } else {
                    entry.block.status = AgyAskStatus::Cancelled;
                }
                self.live_asks[pos] = entry.clone();
                self.sync_ask_into_turns(&entry);
                update.turns_changed = true;
                update.asks_changed = true;
                return Some(update);
            }
        }
        None
    }

    fn receive(&mut self, event: &Value) -> Option<Update> {
        let mut update = Update::default();
        let mut next_phase = self.phase;
        let mut next_model: Option<&str> = None;
        let p = &event["params"];

        if event.get("method").is_none() {
            let pending = self.pending_rpc.remove(&event["id"].to_string())?;
            let result = event.get("result")?;
            let history = match pending {
                PendingRpc::Open => {
                    let thread = &result["thread"];
                    let id = thread["id"].as_str()?;
                    uuid::Uuid::parse_str(id).ok()?;
                    if thread["ephemeral"] == true
                        || !thread["parentThreadId"].is_null()
                        || thread["source"].get("subAgent").is_some()
                    {
                        return None;
                    }
                    let switched = self.current != id;
                    self.current = id.to_owned();
                    self.rollout_path = thread["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if switched {
                        self.turns.clear();
                        self.turn_index_by_id.clear();
                        self.seen_item_ids.clear();
                        self.live_asks.clear();
                        self.active_subagents.clear();
                        self.active_commands.clear();
                        update.rebound_session = true;
                    }
                    self.model = None;
                    next_model = result["model"]
                        .as_str()
                        .or_else(|| thread["model"].as_str());
                    update.title = thread["name"].as_str().and_then(format_prompt_title);
                    next_phase =
                        Some(status_phase(&thread["status"]).unwrap_or(AgyAgentPhase::Idle));
                    update.state_changed = true;
                    &thread["turns"]
                }
                PendingRpc::History(id) if id == self.current => &result["data"],
                _ => return None,
            };

            let mut history_turns: Vec<&Value> = history.as_array().into_iter().flatten().collect();
            history_turns.sort_by_key(|t| t["startedAt"].as_i64().unwrap_or_default());
            for turn in history_turns {
                let turn_id = turn["id"].as_str().unwrap_or("");
                let ts = turn["startedAt"]
                    .as_i64()
                    .unwrap_or_default()
                    .saturating_mul(1000);
                let turn_model = turn["model"].as_str().map(str::to_string);
                for item in turn["items"].as_array().into_iter().flatten() {
                    if self.ingest_item(item, turn_id, ts, turn_model.clone()) {
                        update.turns_changed = true;
                    }
                }
            }
        } else {
            let method = event["method"].as_str()?;
            // 账户配额更新不限定 threadId
            if method == "account/rateLimits/updated" {
                update.rate_limits = Some(p.clone());
                return Some(update);
            }
            if self.current.is_empty() || p["threadId"] != self.current {
                return None;
            }
            match method {
                "turn/started" => {
                    self.turn_cancelled = false;
                    next_phase = Some(AgyAgentPhase::Working);
                }
                "turn/completed" => {
                    self.active_subagents.clear();
                    self.active_commands.clear();
                    let status = p["turn"]["status"].as_str().unwrap_or("");
                    let failed = status == "failed";
                    self.turn_cancelled = matches!(
                        status.trim().to_ascii_lowercase().as_str(),
                        "interrupted" | "cancelled" | "canceled"
                    );
                    if let Some(turn) = self.turns.last_mut() {
                        settle_inflight_process_items(turn, if failed { "failed" } else { "completed" });
                        update.turns_changed = true;
                    }
                    for entry in &mut self.live_asks {
                        if entry.block.status == AgyAskStatus::Pending {
                            entry.block.status = AgyAskStatus::Cancelled;
                        }
                    }
                    let closed_entries: Vec<LiveAskEntry> = self.live_asks.clone();
                    for entry in &closed_entries {
                        self.sync_ask_into_turns(entry);
                    }
                    self.live_asks
                        .retain(|e| e.block.status == AgyAskStatus::Pending);
                    update.asks_changed = true;
                    next_phase = Some(if p["turn"]["status"] == "failed" {
                        AgyAgentPhase::Error
                    } else {
                        AgyAgentPhase::Idle
                    });
                }
                "thread/status/changed" => {
                    let next = status_phase(&p["status"])?;
                    if next != AgyAgentPhase::Idle {
                        next_phase = Some(next);
                    }
                }
                "item/started" | "item/completed" => {
                    let item = &p["item"];
                    let started = method == "item/started";
                    let turn_id = p["turnId"].as_str().unwrap_or("");
                    let item_id = item["id"].as_str().unwrap_or("").to_string();
                    let item_type = item["type"].as_str().unwrap_or("");

                    if !started || matches!(item_type, "userMessage" | "UserMessage") {
                        let model = self.model.clone();
                        if self.ingest_item(item, turn_id, crate::threads::now_ms(), model) {
                            update.turns_changed = true;
                        }
                    } else if self.ingest_codex_progress_item(
                        item,
                        turn_id,
                        true,
                        crate::threads::now_ms(),
                    ) {
                        update.turns_changed = true;
                    }

                    match item_type {
                        "collabAgentToolCall" | "subAgentActivity" => {
                            let key = if item_id.is_empty() {
                                format!("sub:{turn_id}")
                            } else {
                                item_id
                            };
                            if started {
                                if self.active_subagents.insert(key) {
                                    update.state_changed = true;
                                }
                                next_phase = Some(AgyAgentPhase::ToolUse);
                            } else {
                                if self.active_subagents.remove(&key) {
                                    update.state_changed = true;
                                }
                                if self.active_subagents.is_empty()
                                    && self.active_commands.is_empty()
                                {
                                    next_phase = Some(AgyAgentPhase::Working);
                                }
                            }
                        }
                        "commandExecution" => {
                            let key = if item_id.is_empty() {
                                format!("cmd:{turn_id}")
                            } else {
                                item_id
                            };
                            if started {
                                if self.active_commands.insert(key) {
                                    update.state_changed = true;
                                }
                                next_phase = Some(AgyAgentPhase::ToolUse);
                            } else {
                                if self.active_commands.remove(&key) {
                                    update.state_changed = true;
                                }
                                if self.active_subagents.is_empty()
                                    && self.active_commands.is_empty()
                                {
                                    next_phase = Some(AgyAgentPhase::Working);
                                }
                            }
                        }
                        "fileChange" | "mcpToolCall" | "webSearch" | "dynamicToolCall" => {
                            next_phase = Some(if started {
                                AgyAgentPhase::ToolUse
                            } else {
                                AgyAgentPhase::Working
                            });
                        }
                        _ => {}
                    }
                }
                "item/tool/requestUserInput" => {
                    next_phase = Some(AgyAgentPhase::Reviewing);
                    if let Some(questions) = rollout::parse_codex_ask_questions(p) {
                        let q_ids: Vec<String> = p["questions"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .map(|q| q["id"].as_str().unwrap_or_default().to_string())
                                    .collect()
                            })
                            .unwrap_or_default();
                        let turn_id = p["turnId"].as_str().unwrap_or("").to_string();
                        let ask_id = p["itemId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| event["id"].to_string());
                        self.step_counter += 1;
                        let block = AgyAskBlock {
                            id: ask_id.clone(),
                            step_index: self.step_counter,
                            preamble: None,
                            questions,
                            status: AgyAskStatus::Pending,
                            raw_answer: None,
                            timestamp: Some(crate::threads::now_ms()),
                        };
                        let entry = LiveAskEntry {
                            ask_id,
                            rpc_id: event["id"].clone(),
                            turn_id,
                            question_ids: q_ids,
                            block,
                        };
                        self.sync_ask_into_turns(&entry);
                        self.live_asks.push(entry);
                        update.turns_changed = true;
                        update.asks_changed = true;
                    }
                }
                "item/commandExecution/requestApproval"
                | "item/fileChange/requestApproval"
                | "item/permissions/requestApproval"
                | "mcpServer/elicitation/request" => {
                    next_phase = Some(AgyAgentPhase::Reviewing);
                }
                "serverRequest/resolved" => {
                    let req_id = &p["requestId"];
                    if !req_id.is_null() {
                        if let Some(pos) = self.live_asks.iter().position(|a| &a.rpc_id == req_id) {
                            let mut entry = self.live_asks.remove(pos);
                            if entry.block.status == AgyAskStatus::Pending {
                                entry.block.status = AgyAskStatus::Answered;
                                self.sync_ask_into_turns(&entry);
                                update.turns_changed = true;
                            }
                            update.asks_changed = true;
                        }
                    }
                    if self.phase == Some(AgyAgentPhase::Reviewing) {
                        next_phase = Some(AgyAgentPhase::Working);
                    }
                }
                "thread/name/updated" => {
                    update.title = p["threadName"].as_str().and_then(format_prompt_title);
                }
                "thread/settings/updated" => {
                    next_model = p["threadSettings"]["model"]
                        .as_str()
                        .or_else(|| p["settings"]["model"].as_str())
                        .or_else(|| p["model"].as_str());
                }
                "model/rerouted" => {
                    next_model = p["toModel"].as_str();
                }
                _ => return None,
            }
        }

        if let Some(model) = next_model.filter(|m| !m.is_empty()) {
            update.state_changed |= self.model.as_deref() != Some(model);
            self.model = Some(model.to_string());
        }
        update.state_changed |= self.phase != next_phase;
        self.phase = next_phase;

        (update.state_changed
            || update.title.is_some()
            || update.turns_changed
            || update.asks_changed
            || update.rebound_session
            || update.rate_limits.is_some())
        .then_some(update)
    }

    fn pending_ask_handles(&self) -> Vec<PendingCodexAsk> {
        self.live_asks
            .iter()
            .filter(|a| a.block.status == AgyAskStatus::Pending)
            .map(|a| PendingCodexAsk {
                ask_id: a.ask_id.clone(),
                rpc_id: a.rpc_id.clone(),
                question_ids: a.question_ids.clone(),
                questions: a.block.questions.clone(),
            })
            .collect()
    }
}

fn status_phase(status: &Value) -> Option<AgyAgentPhase> {
    match status["type"].as_str()? {
        "active"
            if status["activeFlags"].as_array().is_some_and(|flags| {
                flags
                    .iter()
                    .any(|f| f == "waitingOnApproval" || f == "waitingOnUserInput")
            }) =>
        {
            Some(AgyAgentPhase::Reviewing)
        }
        "active" => Some(AgyAgentPhase::Working),
        "idle" => Some(AgyAgentPhase::Idle),
        "systemError" => Some(AgyAgentPhase::Error),
        _ => None,
    }
}

struct Observer {
    app: AppHandle,
    manager: TerminalManager,
    id: String,
    tid: String,
    account_id: Option<String>,
    codex_home: Option<PathBuf>,
    bind: bool,
    saved: Option<String>,
    live_turns: Arc<Mutex<Vec<AgyTurn>>>,
    pending_asks: Arc<Mutex<Vec<PendingCodexAsk>>>,
}

impl Observer {
    fn publish(&mut self, tracker: &Tracker, mut update: Update) {
        if let Some(ref rl) = update.rate_limits {
            if let Some(snap) = quota::parse_codex_rate_limits(
                rl,
                self.account_id.clone(),
                crate::threads::now_ms(),
            ) {
                self.app
                    .state::<AppState>()
                    .codex_accounts
                    .ingest_quota_snapshot(snap, Some(&self.app));
            }
        }

        if update.asks_changed {
            *self.pending_asks.lock().unwrap_or_else(|e| e.into_inner()) =
                tracker.pending_ask_handles();
        }

        // 若恢复会话时 app-server 返回分页空 turns 但本地 rollout 文件已有完整历史，补充读取一次
        let mut effective_turns = tracker.turns.clone();
        if effective_turns.is_empty() && !tracker.current.is_empty() {
            if let Some(ref home) = self.codex_home {
                let disk_turns = rollout::read_codex_turns(
                    home,
                    &tracker.current,
                    tracker.rollout_path.as_deref(),
                );
                if !disk_turns.is_empty() {
                    effective_turns = disk_turns;
                    update.turns_changed = true;
                }
            }
        }

        if update.turns_changed || update.rebound_session {
            if let Ok(session) = self.manager.get(&self.id) {
                session.observe_turns(&effective_turns);
            }
            *self.live_turns.lock().unwrap_or_else(|e| e.into_inner()) = effective_turns.clone();
        }

        if self.bind
            && !tracker.current.is_empty()
            && (update.turns_changed || update.title.is_some() || update.rebound_session)
        {
            self.sync_thread_metadata(
                &tracker.current,
                tracker.rollout_path.as_deref(),
                &effective_turns,
                &mut update,
            );
        }

        if update.turns_changed && !tracker.current.is_empty() {
            let _ = self.app.emit(
                EV_TERMINAL_AGY_TURNS,
                json!({
                    "threadId": self.tid,
                    "conversationId": tracker.current,
                    "turns": effective_turns,
                }),
            );
            let prompts: Vec<AgyUserPrompt> = effective_turns
                .iter()
                .map(|t| AgyUserPrompt {
                    index: t.index,
                    text: t.prompt.clone(),
                    timestamp: t.prompt_timestamp,
                })
                .collect();
            let _ = self.app.emit(
                EV_TERMINAL_AGY_PROMPTS,
                json!({
                    "threadId": self.tid,
                    "conversationId": tracker.current,
                    "prompts": prompts,
                }),
            );
        }

        if update.state_changed {
            if let Some(phase) = tracker.phase {
                self.manager.apply_cli_state(
                    &self.app,
                    &self.id,
                    &self.tid,
                    TerminalCliKind::Codex,
                    phase,
                    AgyLiveStateUpdate {
                        task_count: Some(tracker.active_commands.len() as u64),
                        subagent_count: Some(tracker.active_subagents.len() as u64),
                        coordinator_busy: Some(phase.is_running()),
                        has_swarm: None,
                        model_label: tracker.model.clone(),
                        turn_cancelled: Some(tracker.turn_cancelled),
                    },
                );
            }
        }
    }

    fn sync_thread_metadata(
        &mut self,
        sid: &str,
        rollout_path: Option<&str>,
        turns: &[AgyTurn],
        update: &mut Update,
    ) {
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let Some(thread) = store.get_mut(&self.tid) else {
            return;
        };
        // 新标签不抢占其他 PTY 的续聊绑定
        if thread.codex_session_id != self.saved {
            return;
        }
        let rebound = self.saved.as_deref() != Some(sid);
        if rebound {
            // 未提交过任何消息的空白对话不落盘绑定
            if turns.is_empty() {
                return;
            }
            self.saved = Some(sid.to_owned());
            thread.codex_session_id = self.saved.clone();
        }
        let mut path_changed = false;
        if let Some(p) = rollout_path.filter(|s| !s.is_empty()) {
            if thread.codex_rollout_path.as_deref() != Some(p) {
                thread.codex_rollout_path = Some(p.to_string());
                path_changed = true;
            }
        }
        let mut title_changed = false;
        if !thread.title_locked {
            let candidate = update.title.take().or_else(|| {
                if !rebound {
                    return None;
                }
                turns
                    .first()
                    .and_then(|t| format_prompt_title(&t.prompt))
            });
            if let Some(title) = candidate.filter(|s| s != &thread.title) {
                thread.title = title;
                title_changed = true;
            }
        }
        if !rebound && !title_changed && !path_changed {
            return;
        }
        store.save_thread(&self.tid);
        drop(store);
        if title_changed {
            let _ = self.app.emit(
                crate::acp::EV_TITLE_GENERATED,
                json!({"threadId": self.tid}),
            );
        }
        if rebound || title_changed {
            let _ = self.app.emit(crate::acp::EV_THREADS, json!({}));
        }
    }
}

// ============================================================================
// Codex 终端换号接力（对齐 `handoff_agy_terminal_thread`）
// ============================================================================

fn sanitize_codex_handoff_text(
    input: &str,
    config_dir: &Path,
    source_account_id: Option<&str>,
) -> String {
    let mut out = crate::antigravity::core::process::redact_stderr(input);
    let mut sensitive_prefixes: Vec<String> = Vec::new();
    if let Some(acc_id) = source_account_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(home) = accounts::terminal_account_home(config_dir, acc_id) {
            sensitive_prefixes.push(home.to_string_lossy().into_owned());
            if let Ok(canon) = dunce::canonicalize(&home) {
                sensitive_prefixes.push(canon.to_string_lossy().into_owned());
            }
        }
        sensitive_prefixes.push(format!("terminal-codex-profiles/{acc_id}"));
        sensitive_prefixes.push(format!("terminal-codex-profiles\\{acc_id}"));
    }
    let mut expanded: Vec<String> = Vec::new();
    for p in sensitive_prefixes {
        let forward = p.replace('\\', "/");
        let backward = p.replace('/', "\\");
        for candidate in [p, forward, backward] {
            if !candidate.is_empty() && !expanded.iter().any(|e| e == &candidate) {
                expanded.push(candidate);
            }
        }
    }
    expanded.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for prefix in expanded {
        if out.contains(&prefix) {
            out = out.replace(&prefix, "<previous-codex-profile>");
        }
    }
    out
}

pub(crate) fn render_codex_handoff_markdown(
    source_title: &str,
    cwd: &str,
    turns: &[AgyTurn],
    git_status: Option<&str>,
    extra_note: Option<&str>,
    config_dir: &Path,
    source_account_id: Option<&str>,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    let now = chrono::Local::now()
        .format("%Y-%m-%d %H:%M:%S %:z")
        .to_string();
    let title = if source_title.trim().is_empty() {
        "Codex 终端会话"
    } else {
        source_title.trim()
    };

    sections.push(format!(
        "# Codex 终端会话交接文档\n\n\
         - **原会话标题**：{title}\n\
         - **工作目录**：`{cwd}`\n\
         - **交接时间**：{now}\n\
         - **已记录对话轮数**：{}\n\n\
         > 你正在接替上一账号继续处理本工作区的任务。请以当前磁盘上的最新代码与文件为准，接着未完成的步骤推进，已完成的内容无需重复。",
        turns.len()
    ));

    if let Some(note) = extra_note.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("## 用户附加交接说明\n\n{note}"));
    }

    if let Some(status) = git_status.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!("## 当前工作区 Git 状态\n\n```text\n{status}\n```"));
    }

    if turns.is_empty() {
        sections.push(
            "## 历史对话记录\n\n原会话尚无已落盘的对话记录，请结合当前工作区代码状态直接开始。"
                .to_string(),
        );
    } else {
        let total = turns.len();
        let mut history_block = String::from("## 历史对话记录");
        for (idx, turn) in turns.iter().enumerate() {
            let mut item = format!(
                "### 第 {} 轮\n\n**用户：**\n{}",
                idx + 1,
                turn.prompt.trim()
            );
            if let Some(asks) = format_agy_turn_asks(turn) {
                item.push_str(&format!("\n\n**交互确认：**\n{asks}"));
            }
            if let Some(resp) = format_agy_turn_response_text(turn) {
                item.push_str(&format!("\n\n**助手：**\n{}", resp.trim()));
            } else if idx + 1 == total {
                item.push_str(
                    "\n\n**助手：**\n（上一账号在本轮尚未完成回复或已中断，请直接接着本轮需求继续完成。）",
                );
            }
            history_block.push_str("\n\n");
            history_block.push_str(&item);
        }
        sections.push(history_block);
    }

    let raw = sections.join("\n\n");
    sanitize_codex_handoff_text(&raw, config_dir, source_account_id)
}

fn build_codex_handoff_terminal_config(
    source_cfg: Option<&crate::threads::TerminalSessionConfig>,
    target_account_id: String,
) -> crate::threads::TerminalSessionConfig {
    match source_cfg {
        Some(cfg) => crate::threads::TerminalSessionConfig {
            menu_item_id: cfg.menu_item_id.clone(),
            mode: crate::settings::TerminalMenuMode::Codex,
            bypass_permissions: cfg.bypass_permissions,
            model: cfg.model.trim().to_string(),
            agy_account_id: None,
            codex_account_id: Some(target_account_id),
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
        None => crate::threads::TerminalSessionConfig {
            menu_item_id: None,
            mode: crate::settings::TerminalMenuMode::Codex,
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: None,
            codex_account_id: Some(target_account_id),
            unlock_region: false,
            init_command: String::new(),
            shell: String::new(),
            args: Vec::new(),
        },
    }
}

#[tauri::command]
pub async fn handoff_codex_terminal_thread(
    app: AppHandle,
    webview: Webview,
    state: State<'_, AppState>,
    source_thread_id: String,
    target_account_id: String,
    extra_note: Option<String>,
) -> Result<AgyTerminalHandoffResult, String> {
    require_main(&webview)?;
    let target_account_id = target_account_id.trim().to_string();
    uuid::Uuid::parse_str(&target_account_id).map_err(|_| "无效的目标 Codex 账号标识")?;

    let source = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        store
            .get(&source_thread_id)
            .cloned()
            .ok_or("源终端会话不存在")?
    };
    if terminal_cli_kind(&source) != Some(TerminalCliKind::Codex) {
        return Err("仅支持从 Codex CLI 终端会话发起换号接力".into());
    }
    if !Path::new(&source.cwd).is_dir() {
        return Err(format!("原会话工作目录不存在：{}", source.cwd));
    }
    let source_account_id = source
        .terminal_config
        .as_ref()
        .and_then(|cfg| cfg.codex_account_id.clone());
    if source_account_id.as_deref() == Some(target_account_id.as_str()) {
        return Err("目标账号与当前会话账号相同，请选择其他账号".into());
    }

    let mut new_thread = crate::threads::Thread::new(
        source.cwd.clone(),
        crate::threads::AgentKind::Lyra,
        None,
        None,
        None,
        false,
    );
    new_thread.terminal_thread = true;
    new_thread.title = handoff_thread_title(if source.title.trim().is_empty() {
        "Codex"
    } else {
        &source.title
    });
    new_thread.title_locked = true;
    new_thread.terminal_config = Some(build_codex_handoff_terminal_config(
        source.terminal_config.as_ref(),
        target_account_id.clone(),
    ));
    new_thread.worktree = source.worktree.clone().or_else(|| {
        let worktrees = state.worktrees.lock().ok()?;
        worktrees
            .worktrees
            .iter()
            .find(|w| w.path == source.cwd)
            .map(|wt| crate::threads::Worktree {
                repo: wt.repo.clone(),
                path: wt.path.clone(),
                branch: wt.branch.clone(),
            })
    });

    let codex_accounts = state.codex_accounts.clone();
    let config_dir = state.config_dir.clone();
    let new_thread_id = new_thread.id.clone();
    let extra_note_clone = extra_note.clone();
    let target_for_prepare = target_account_id.clone();
    let (handoff_path, turn_count) = tauri::async_runtime::spawn_blocking(move || {
        codex_accounts.prepare_terminal_account_home(&target_for_prepare)?;
        let turns = agy_turns_for_thread_ref(&config_dir, &source);
        let git_status = read_git_status_summary(Path::new(&source.cwd));
        let markdown = render_codex_handoff_markdown(
            &source.title,
            &source.cwd,
            &turns,
            git_status.as_deref(),
            extra_note_clone.as_deref(),
            &config_dir,
            source_account_id.as_deref(),
        );
        let path = write_handoff_markdown_file(&config_dir, &new_thread_id, &markdown)?;
        Ok::<_, String>((path, turns.len()))
    })
    .await
    .map_err(|e| e.to_string())??;

    let prompt = build_agy_handoff_prompt(&handoff_path, extra_note.as_deref(), turn_count > 0);
    let project_dir = new_thread
        .worktree
        .as_ref()
        .map(|wt| wt.repo.clone())
        .unwrap_or_else(|| new_thread.cwd.clone());
    {
        let mut store = state.store.lock().map_err(|e| e.to_string())?;
        store.threads.push(new_thread.clone());
        store.save();
    }
    if !project_dir.contains(crate::SCRATCH_MARK) {
        state.projects.lock().unwrap().touch(&project_dir);
        state.relay.publish_folders();
    }
    let _ = app.emit(crate::acp::EV_THREADS, serde_json::json!({}));

    Ok(AgyTerminalHandoffResult {
        thread: new_thread,
        prompt,
        handoff_path: handoff_path.to_string_lossy().into_owned(),
        turn_count,
        artifact_count: 0,
    })
}

#[tauri::command]
pub async fn submit_codex_terminal_ask(
    webview: Webview,
    thread_id: String,
    ask_id: String,
    submissions: Vec<CodexAskSubmissionItem>,
) -> Result<(), String> {
    require_main(&webview)?;
    submit_live_codex_ask(&thread_id, &ask_id, &submissions)
}

#[tauri::command]
pub async fn skip_codex_terminal_ask(
    webview: Webview,
    thread_id: String,
    ask_id: String,
) -> Result<(), String> {
    require_main(&webview)?;
    skip_live_codex_ask(&thread_id, &ask_id)
}

#[cfg(test)]
mod tests;
