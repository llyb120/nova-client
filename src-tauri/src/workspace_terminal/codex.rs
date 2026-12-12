//! Codex TUI 和本机 app-server 使用同一次 CLI 安装。每个 PTY 独占一个回环连接，
//! 只根据该 TUI 的请求/响应绑定会话，不扫描 CODEX_HOME、猜测最近的 rollout 或解析屏幕。
use super::*;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child as Server, Command},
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

pub(crate) fn resolve_program(configured: &str) -> Result<PathBuf, String> {
    let name = configured.trim().trim_matches(['"', '\'']);
    let name = if name.is_empty() { "codex" } else { name };
    let program = crate::acp::resolve_program_on_path(name)
        .ok_or_else(|| format!("未找到 Codex CLI（{name}），请检查终端设置或 PATH"))?;
    // npm 的 cmd/ps1 入口不能直接交给 ConPTY。使用 npm 安装的原生程序，
    // 模型等参数不经过 cmd.exe 二次解析。
    #[cfg(windows)]
    if program
        .extension()
        .is_some_and(|ext| !ext.eq_ignore_ascii_case("exe"))
    {
        let root = program
            .parent()
            .unwrap_or(Path::new(""))
            .join("node_modules/@openai/codex");
        for (arch, triple) in [
            ("x64", "x86_64-pc-windows-msvc"),
            ("arm64", "aarch64-pc-windows-msvc"),
        ] {
            for package in [
                root.join(format!("node_modules/@openai/codex-win32-{arch}")),
                root.clone(),
            ] {
                for folder in ["bin", "codex"] {
                    let native = package
                        .join("vendor")
                        .join(triple)
                        .join(folder)
                        .join("codex.exe");
                    if native.is_file() {
                        return Ok(native);
                    }
                }
            }
        }
        return Err(
            "未找到 npm 安装的 Codex 原生程序，请在终端设置中填写 codex.exe 的完整路径".into(),
        );
    }
    Ok(program)
}

fn tui_args(
    addr: std::net::SocketAddr,
    model: &str,
    resume: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut args = vec![
        "--remote".into(),
        format!("ws://{addr}"),
        "--remote-auth-token-env".into(),
        AUTH_ENV.into(),
        "--no-alt-screen".into(),
    ];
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

// 进程级覆盖，不写入用户的 config.toml，也不把桥接凭据放入参数。
fn automation_config(state: &AppState, tid: &str, pty: &str) -> Result<String, String> {
    use crate::automation_mcp as mcp;
    state.automation_mcp.ensure_internal_endpoint()?;
    let exe = mcp::current_executable_path()?;
    let context = crate::orchestrator::delegate::terminal_context_token(tid, pty);
    let spec = serde_json::json!({
        "command": exe,
        "args": [mcp::MCP_AUTOMATION_CLI_FLAG, "--internal", "--data-dir", state.config_dir,
                 "--orchestrator-context", context],
    });
    let value = toml::Value::try_from(spec).map_err(|e| e.to_string())?;
    Ok(format!("mcp_servers.{}={value}", mcp::SERVER_NAME))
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
    model: &str,
    allow_resume: bool,
) -> Result<TerminalCreateResult, String> {
    let path = state
        .settings
        .lock()
        .map_err(|e| e.to_string())?
        .codex_cli_path
        .clone();
    let program = resolve_program(&path)?;
    let saved = state
        .store
        .lock()
        .map_err(|e| e.to_string())?
        .get(&tid)
        .and_then(|t| t.codex_session_id.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("创建 Codex 本地连接失败：{e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let token = uuid::Uuid::new_v4().to_string();
    let mut tui = CommandBuilder::new(program.as_os_str());
    tui.cwd(dunce::simplified(&cwd));
    tui.args(tui_args(
        addr,
        model,
        saved.as_deref().filter(|_| allow_resume),
    )?);
    apply_terminal_env(&mut tui, Some(TerminalCliKind::Codex));

    let mut server = Command::new(&program);
    server
        .arg("app-server")
        .current_dir(dunce::simplified(&cwd))
        .envs(tui.iter_extra_env_as_str())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    server.creation_flags(0x08000000);
    match automation_config(state, &tid, &id) {
        Ok(config) => {
            server.arg("-c").arg(config);
        }
        Err(err) => {
            let _ = app.emit(
                crate::acp::EV_LOG,
                format!("[Codex] 未挂载 nova-automation MCP：{err}"),
            );
        }
    }
    // 仅 TUI 需要这个一次性令牌，app-server 和工具进程不继承。
    tui.env(AUTH_ENV, &token);
    let child = server
        .spawn()
        .map_err(|e| format!("启动 Codex app-server 失败：{e}"))?;
    if let Some(pid) = child.id() {
        crate::acp::assign_pid_to_agent_job(pid);
    }
    let (m, sid, thread, out) = (manager.clone(), id.clone(), tid.clone(), channel.clone());
    tauri::async_runtime::spawn_blocking(move || {
        start_with_kind(
            m,
            sid,
            Some(thread),
            Some(TerminalCliKind::Codex),
            tui,
            size,
            move |event| out.send(event).map_err(|e| e.to_string()),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    let session = manager.get(&id)?;
    tauri::async_runtime::spawn(async move {
        let mut observer = Observer {
            app,
            manager,
            id,
            tid,
            bind: allow_resume || saved.is_none(),
            saved,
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
            result = bridge(listener, token, child, |tracker, update| observer.publish(tracker, update)) => {
                if let Err(err) = result {
                    if !session.is_closed() {
                        let _ = channel.send(TerminalEvent::Error { message: format!("Codex CLI 本地连接失败，请检查 CLI 版本和配置：{err}") });
                        session.stop();
                    }
                }
            }
        }
        observer
            .manager
            .clear_agy_session(&observer.app, &observer.id);
    });
    Ok(TerminalCreateResult {
        init_command: None,
        alt_screen: false,
        cli_kind: Some(TerminalCliKind::Codex.as_str()),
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
        if let Ok(Ok(socket)) = timeout(Duration::from_secs(3), handshake).await {
            return Ok(socket);
        }
    }
}

async fn bridge(
    listener: TcpListener,
    token: String,
    mut child: Server,
    mut publish: impl FnMut(&Tracker, Update),
) -> anyhow::Result<()> {
    let mut tracker = Tracker::default();
    // Child::wait() 在首次轮询时会关闭尚未取走的 stdin，即便 select! 最终选择了连接分支。
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("app-server 缺少标准输入"))?;
    let output = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("app-server 缺少标准输出"))?;
    let mut lines = BufReader::new(output).lines();
    let mut socket = tokio::select! {
        socket = timeout(Duration::from_secs(90), connect(listener, token)) => socket??,
        status = child.wait() => anyhow::bail!("app-server 启动失败（{}）", status?),
    };
    loop {
        tokio::select! {
            frame = socket.next() => match frame.transpose()? {
                Some(Frame::Text(text)) => {
                    tracker.request(&text);
                    input.write_all(text.as_bytes()).await?;
                    input.write_all(b"\n").await?;
                }
                Some(Frame::Close(_)) | None => return Ok(()),
                _ => {}
            },
            line = lines.next_line() => {
                let Some(line) = line? else { anyhow::bail!("app-server 已退出"); };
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Message {
    turn_id: String,
    id: String,
    timestamp: i64,
    user: bool,
    text: String,
    images: Vec<String>,
    model: Option<String>,
}

impl Message {
    fn parse(item: &Value, turn_id: &str, ts: i64, model: Option<&str>) -> Option<Self> {
        let mut images = Vec::new();
        let (user, text) = match item["type"].as_str()? {
            "userMessage" => {
                let mut parts = Vec::new();
                let mut has_image = false;
                for part in item["content"].as_array()? {
                    match part["type"].as_str()? {
                        "text" => parts.push(part["text"].as_str()?),
                        "localImage" => images.push(part["path"].as_str()?.to_owned()),
                        "image" => has_image = true,
                        _ => {}
                    }
                }
                if has_image && !parts.iter().any(|s| s.contains("[Image #")) {
                    parts.insert(0, "[图片]");
                }
                (true, parts.join("\n"))
            }
            "agentMessage" | "plan" => (false, item["text"].as_str()?.to_owned()),
            _ => return None,
        };
        if text.trim().is_empty() && images.is_empty() {
            return None;
        }
        Some(Self {
            turn_id: turn_id.to_owned(),
            id: item["id"].as_str()?.to_owned(),
            timestamp: item["startedAtMs"].as_i64().unwrap_or(ts),
            user,
            text,
            images,
            model: model.map(str::to_owned),
        })
    }
}

pub(crate) fn turns(messages: &[Message]) -> Vec<AgyTurn> {
    let mut turns = Vec::new();
    let mut prompt_turn = None;
    for (step, m) in messages.iter().enumerate() {
        if m.user {
            prompt_turn = Some(&m.turn_id);
            turns.push(AgyTurn {
                index: turns.len() + 1,
                prompt: m.text.clone(),
                images: m.images.clone(),
                prompt_timestamp: m.timestamp,
                response: None,
                response_timestamp: None,
                model: m.model.clone(),
                responses: Vec::new(),
                asks: Vec::new(),
                background_tasks: Vec::new(),
            });
        } else if let Some(turn) = turns.last_mut().filter(|_| prompt_turn == Some(&m.turn_id)) {
            turn.response = Some(m.text.clone());
            turn.response_timestamp = Some(m.timestamp);
            turn.model = m.model.clone().or_else(|| turn.model.clone());
            turn.responses.push(AgyTurnResponse {
                step_index: step as u64,
                text: m.text.clone(),
                timestamp: Some(m.timestamp),
                model: m.model.clone(),
            });
        }
    }
    turns
}

#[derive(Default)]
struct Tracker {
    pending: HashMap<String, Pending>,
    current: String,
    model: Option<String>,
    phase: Option<AgyAgentPhase>,
}

enum Pending {
    Open,
    History(String),
}

#[derive(Default)]
struct Update {
    title: Option<String>,
    messages: Vec<Message>,
    history: bool,
    state_changed: bool,
}

impl Tracker {
    fn request(&mut self, text: &str) {
        let Ok(req) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if req["id"].is_null() {
            return;
        }
        let params = &req["params"];
        let pending = match req["method"].as_str() {
            Some("thread/start" | "thread/resume" | "thread/fork")
                if params["ephemeral"] != true =>
            {
                Pending::Open
            }
            Some("thread/turns/list") if params["threadId"] == self.current => {
                Pending::History(self.current.clone())
            }
            _ => return,
        };
        self.pending.insert(req["id"].to_string(), pending);
    }

    fn receive(&mut self, event: &Value) -> Option<Update> {
        let mut update = Update::default();
        let mut phase = self.phase;
        let mut model = None;
        let p = &event["params"];
        if event.get("method").is_none() {
            let pending = self.pending.remove(&event["id"].to_string())?;
            let result = event.get("result")?;
            let history = match pending {
                Pending::Open => {
                    let thread = &result["thread"];
                    let id = thread["id"].as_str()?;
                    uuid::Uuid::parse_str(id).ok()?;
                    if thread["ephemeral"] == true
                        || !thread["parentThreadId"].is_null()
                        || thread["source"].get("subAgent").is_some()
                    {
                        return None;
                    }
                    self.current = id.to_owned();
                    self.model = None;
                    model = result["model"]
                        .as_str()
                        .or_else(|| thread["model"].as_str());
                    update.title = thread["name"].as_str().and_then(format_prompt_title);
                    phase = Some(status_phase(&thread["status"]).unwrap_or(AgyAgentPhase::Idle));
                    update.state_changed = true;
                    &thread["turns"]
                }
                Pending::History(id) if id == self.current => &result["data"],
                _ => return None,
            };
            update.history = true;
            for turn in history.as_array().into_iter().flatten() {
                let Some(id) = turn["id"].as_str() else {
                    continue;
                };
                let ts = turn["startedAt"]
                    .as_i64()
                    .unwrap_or_default()
                    .saturating_mul(1000);
                for item in turn["items"].as_array().into_iter().flatten() {
                    if let Some(message) = Message::parse(item, id, ts, turn["model"].as_str()) {
                        update.messages.push(message);
                    }
                }
            }
            // 分页默认最新轮次在前，同一时间戳内保留 item 的原顺序。
            update.messages.sort_by_key(|m| m.timestamp);
        } else {
            if self.current.is_empty() || p["threadId"] != self.current {
                return None;
            }
            match event["method"].as_str()? {
                "turn/started" => phase = Some(AgyAgentPhase::Working),
                "turn/completed" => {
                    phase = Some(if p["turn"]["status"] == "failed" {
                        AgyAgentPhase::Error
                    } else {
                        AgyAgentPhase::Idle
                    })
                }
                "thread/status/changed" => {
                    // idle 通常先于 turn/completed，等待后者确定本轮是否失败。
                    let next = status_phase(&p["status"])?;
                    if next != AgyAgentPhase::Idle {
                        phase = Some(next);
                    }
                }
                "item/started" | "item/completed" => {
                    let item = &p["item"];
                    let started = event["method"] == "item/started";
                    if !started || item["type"] == "userMessage" {
                        if let Some(message) = Message::parse(
                            item,
                            p["turnId"].as_str()?,
                            crate::threads::now_ms(),
                            self.model.as_deref(),
                        ) {
                            update.messages.push(message);
                        }
                    }
                    if matches!(
                        item["type"].as_str(),
                        Some(
                            "commandExecution"
                                | "fileChange"
                                | "mcpToolCall"
                                | "webSearch"
                                | "dynamicToolCall"
                        )
                    ) {
                        phase = Some(if started {
                            AgyAgentPhase::ToolUse
                        } else {
                            AgyAgentPhase::Working
                        });
                    }
                }
                "item/commandExecution/requestApproval"
                | "item/fileChange/requestApproval"
                | "item/permissions/requestApproval"
                | "item/tool/requestUserInput"
                | "mcpServer/elicitation/request" => phase = Some(AgyAgentPhase::Reviewing),
                "serverRequest/resolved" if self.phase == Some(AgyAgentPhase::Reviewing) => {
                    phase = Some(AgyAgentPhase::Working)
                }
                "thread/name/updated" => {
                    update.title = p["threadName"].as_str().and_then(format_prompt_title)
                }
                "thread/settings/updated" => {
                    model = p["threadSettings"]["model"]
                        .as_str()
                        .or_else(|| p["settings"]["model"].as_str())
                        .or_else(|| p["model"].as_str())
                }
                "model/rerouted" => model = p["toModel"].as_str(),
                _ => return None,
            }
        }
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            update.state_changed |= self.model.as_deref() != Some(model);
            self.model = Some(model.to_string());
        }
        update.state_changed |= self.phase != phase;
        self.phase = phase;
        (update.state_changed || update.title.is_some() || !update.messages.is_empty())
            .then_some(update)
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
    bind: bool,
    saved: Option<String>,
}

// 用户消息会同时出现在 started、completed 和分页结果中，按轮次和 item ID 去重。
// 历史摘要可能缺少模型或正文，不能覆盖已保存的完整消息。
fn merge_messages(messages: &mut Vec<Message>, update: &mut Update) -> bool {
    let mut seen: HashSet<_> = messages
        .iter()
        .map(|m| (m.turn_id.as_str(), m.id.as_str()))
        .collect();
    let new: Vec<_> = update
        .messages
        .iter()
        .filter(|m| seen.insert((&m.turn_id, &m.id)))
        .cloned()
        .collect();
    if new.is_empty() {
        return false;
    }
    messages.extend(new);
    if update.history {
        messages.sort_by_key(|m| m.timestamp);
    }
    true
}

impl Observer {
    fn publish(&mut self, tracker: &Tracker, mut update: Update) {
        if self.bind && (!update.messages.is_empty() || update.title.is_some()) {
            self.publish_history(&tracker.current, &mut update);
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
                        model_label: tracker.model.clone(),
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn publish_history(&mut self, sid: &str, update: &mut Update) {
        let state = self.app.state::<AppState>();
        let mut store = state.store.lock().unwrap_or_else(|e| e.into_inner());
        let Some(thread) = store.get_mut(&self.tid) else {
            return;
        };
        // 新标签不能抢走另一 PTY 的续聊绑定。未提交过消息的空对话也不保存。
        if thread.codex_session_id != self.saved {
            return;
        }
        let rebound = self.saved.as_deref() != Some(sid);
        if rebound {
            if !update.messages.iter().any(|m| m.user) {
                return;
            }
            self.saved = Some(sid.to_owned());
            thread.codex_session_id = self.saved.clone();
            thread.codex_messages.clear();
        }
        let changed = merge_messages(&mut thread.codex_messages, update);
        let mut title_changed = false;
        if !thread.title_locked {
            let title = update.title.take().or_else(|| {
                if !rebound {
                    return None;
                }
                thread
                    .codex_messages
                    .iter()
                    .find(|m| m.user)
                    .and_then(|m| format_prompt_title(&m.text))
            });
            if let Some(title) = title.filter(|s| s != &thread.title) {
                thread.title = title;
                title_changed = true;
            }
        }
        if !changed && !title_changed && !rebound {
            return;
        }
        let conversation = changed.then(|| turns(&thread.codex_messages));
        store.save_thread(&self.tid);
        drop(store);
        if title_changed {
            let _ = self.app.emit(
                crate::acp::EV_TITLE_GENERATED,
                serde_json::json!({"threadId": self.tid}),
            );
        }
        if rebound || title_changed {
            let _ = self.app.emit(crate::acp::EV_THREADS, serde_json::json!({}));
        }
        if let Some(turns) = conversation {
            let _ = self.app.emit(
                EV_TERMINAL_AGY_TURNS,
                serde_json::json!({
                    "threadId": self.tid, "conversationId": sid, "turns": turns,
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests;
