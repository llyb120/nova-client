//! Built-in, lazily started Cua Driver. One direct stdio runtime per Nova session.
//! No network endpoint, project executable lookup or cross-session capture pool.
use super::*;
use crate::jianlai_tools::foreground;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
include!(concat!(env!("OUT_DIR"), "/cua_payload.rs"));

fn install(root: &Path) -> std::io::Result<PathBuf> {
    let dir = root
        .join("drivers")
        .join(format!("cua-{VERSION}-{}", std::env::consts::ARCH));
    if !dir.is_absolute() {
        return Err(std::io::Error::other("Nova 数据目录必须为绝对路径"));
    }
    std::fs::create_dir_all(&dir)?;
    for &(name, expected, packed) in PAYLOAD {
        let path = dir.join(name);
        let matches = || -> bool {
            let Ok(mut input) = std::fs::File::open(&path) else {
                return false;
            };
            let mut hash = Sha256::new();
            std::io::copy(&mut input, &mut hash).is_ok()
                && format!("{:x}", hash.finalize()) == expected
        };
        if matches() {
            continue;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        let mut decoder = flate2::read::GzDecoder::new(packed);
        let mut buf = vec![0; 128 * 1024];
        let mut hash = Sha256::new();
        loop {
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            tmp.write_all(&buf[..n])?;
        }
        if format!("{:x}", hash.finalize()) != expected {
            return Err(std::io::Error::other("Cua Driver 校验失败"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        }
        // Concurrent sessions may have installed the same file (locked on Windows).
        if let Err(e) = tmp.persist(&path) {
            if !matches() {
                return Err(e.error);
            }
        }
    }
    let notice = dir.join("NOTICES.md");
    if !notice.exists() {
        std::fs::write(notice, include_str!("../../../../docs/CUA-NOTICES.md"))?;
    }
    Ok(dir.join(PAYLOAD[0].0))
}

pub(super) struct Driver {
    conn: Connection,
    catalog: BTreeMap<String, Value>,
}

impl Driver {
    async fn start() -> Result<Self> {
        let exe = tokio::task::spawn_blocking(|| install(&crate::lyra::config::nova_root()))
            .await
            .map_err(|_| error("install", "Cua Driver 初始化中断"))?
            .map_err(|e| error("install", &format!("无法准备 Cua Driver: {e}")))?;
        let mut env = BTreeMap::from([("DO_NOT_TRACK".to_string(), "1".to_string())]);
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
            "XDG_SESSION_TYPE",
            "XDG_CURRENT_DESKTOP",
            "DBUS_SESSION_BUS_ADDRESS",
            "AT_SPI_BUS_ADDRESS",
            "CUA_DRIVER_RS_ENABLE_WAYLAND",
        ] {
            if let Ok(value) = std::env::var(key) {
                env.insert(key.to_owned(), value);
            }
        }
        let args = if cfg!(target_os = "macos") {
            vec![
                "mcp".into(),
                "--direct".into(),
                "--embedded".into(),
                "--host-bundle-id".into(),
                "com.nova.desktop".into(),
            ]
        } else {
            vec!["mcp".into(), "--direct".into()]
        };
        let server = Server {
            config: ServerConfig {
                enabled: true,
                startup_timeout_ms: 15000,
                request_timeout_ms: 120000,
                read_only_tools: Default::default(),
                transport: Transport::Stdio {
                    command: exe.to_str().ok_or_else(protocol)?.into(),
                    args,
                    cwd: None,
                    env: Default::default(),
                },
            },
            env: Ok(env),
            connection: None,
        };
        let mut conn = Connection::spawn_inner(&server, exe.parent().unwrap(), &[], true)?;
        let info = conn.initialize().await?.server_info.ok_or_else(protocol)?;
        if info.name != "cua-driver" || info.version.as_deref() != Some(VERSION) {
            return Err(error("version", "Cua Driver 版本不匹配"));
        }
        let (tools, next) = conn.list_page(None).await?;
        if next.is_some() {
            return Err(protocol());
        }
        let catalog = tools
            .into_iter()
            .map(|t| (t["name"].as_str().unwrap().to_owned(), t))
            .collect();
        Ok(Self { conn, catalog })
    }

    async fn request(&mut self, tool: &str, args: Value) -> Result<Value> {
        if tool == "list" {
            return Ok(local(
                json!({"version":VERSION,"tools":self.catalog.keys().collect::<Vec<_>>()}),
            ));
        }
        if tool == "describe" {
            let schema = args["name"]
                .as_str()
                .and_then(|name| self.catalog.get(name))
                .ok_or_else(|| error("tool", "请传 args.name 指定当前平台支持的工具"))?;
            return Ok(local(
                json!({"description":schema["description"],"inputSchema":schema["inputSchema"]}),
            ));
        }
        if !self.catalog.contains_key(tool) {
            return Err(error(
                "tool",
                "当前平台没有这个工具，请用 jianlai_driver(tool=\"list\") 查看",
            ));
        }
        self.conn
            .rpc("tools/call", json!({"name":tool,"arguments":args}))
            .await
    }
}

fn local(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}

fn failed(status: &str, message: &str) -> ToolOutcome {
    ToolOutcome {
        is_error: true,
        details: Some(json!({"ok":false,"status":status})),
        content: vec![json!({"type":"text","text":message})],
    }
}

fn outcome(
    mut response: Value,
    archive: Option<&Path>,
    args: &Value,
    structured: bool,
) -> ToolOutcome {
    let data = response["structuredContent"].take();
    let bad = response["isError"] == true || data["ok"] == false;
    let mut details = json!({"ok":!bad});
    for (src, dst) in [
        ("snapshot_id", "snapshotId"),
        ("window_id", "windowId"),
        ("code", "errorCode"),
        ("failed_step", "completedActions"),
    ] {
        if let Some(v) = data.get(src) {
            details[dst] = v.clone();
        }
    }
    let mut content = Vec::new();
    let mut images = Vec::new();
    let observed = data
        .get("observation")
        .filter(|v| v.is_object())
        .unwrap_or(&data);
    let field = |key: &str| observed.get(key).unwrap_or(&args[key]);
    let stream = format!("cua:{}:{}", field("pid"), field("window_id"));
    if let Some(id) = observed.get("snapshot_id") {
        details["snapshotId"] = id.clone();
    }
    if let Some(wid) = observed.get("window_id") {
        details["windowId"] = wid.clone();
    }
    for part in response["content"].as_array().into_iter().flatten() {
        match part["type"].as_str() {
            Some("text") if part["text"].is_string() => content.push(part.clone()),
            Some("image") => {
                let ext = match part["mimeType"].as_str() {
                    Some("image/png") => "png",
                    Some("image/jpeg") => "jpg",
                    Some("image/webp") => "webp",
                    _ => continue,
                };
                // Keep original bytes and coordinates. Never trust a path returned by the driver.
                let saved = archive.and_then(|dir| {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(part["data"].as_str()?)
                        .ok()?;
                    std::fs::create_dir_all(dir).ok()?;
                    let path = dir.join(format!("cua-{}.{ext}", uuid::Uuid::new_v4()));
                    std::fs::File::create_new(&path)
                        .ok()?
                        .write_all(&bytes)
                        .ok()?;
                    Some(path)
                });
                if let Some(path) = saved {
                    images.push(
                        json!({"path":path,"frameStream":stream,"imageId":observed["capture_id"]}),
                    );
                } else {
                    content.push(part.clone());
                }
            }
            _ => {}
        }
    }
    if !images.is_empty() {
        details["images"] = Value::Array(images);
    }
    if !data.is_null() {
        // Preserve target identity and partial progress even if the formatted text is abbreviated.
        let mut meta = serde_json::Map::new();
        for key in [
            "snapshot_id",
            "capture_id",
            "ui_tree_revision",
            "invalidated_snapshot_ids",
            "pid",
            "window_id",
            "code",
            "failed_step",
            "executed",
            "total",
            "effect",
            "next_call",
            "ok",
        ] {
            if let Some(value) = data.get(key) {
                meta.insert(key.into(), value.clone());
            }
        }
        if structured || matches!(args["tree_format"].as_str(), Some("elements" | "both")) {
            content.retain(|v| v["type"] != "text");
            content.insert(0, json!({"type":"text","text":data.to_string()}));
        } else if bad || !content.iter().any(|v| v["type"] == "text") {
            content.push(json!({"type":"text","text":data.to_string()}));
        } else if !meta.is_empty() {
            content.insert(
                0,
                json!({"type":"text","text":Value::Object(meta).to_string()}),
            );
        }
    }
    if content.is_empty() && details["images"].is_null() {
        return failed(
            "needs_review",
            "驱动没有返回可读结果，请重新观察，勿重放操作",
        );
    }
    ToolOutcome {
        content,
        details: Some(details),
        is_error: bad,
    }
}

fn decode<'a>(name: &'a str, raw: &'a Value) -> Option<(&'a str, Value)> {
    let mut args = raw.clone();
    let obj = args.as_object_mut()?;
    for key in ["_hostApprovedConfirmed", "confirm", "notes"] {
        obj.remove(key);
    }
    match name {
        "jianlai_driver" => {
            let tool = raw["tool"].as_str()?;
            obj.remove("tool");
            obj.remove("structured");
            let payload = obj.remove("args").unwrap_or_else(empty_object);
            (obj.is_empty() && payload.is_object()).then_some((tool, payload))
        }
        "jianlai_get_window_state"
        | "jianlai_run_steps"
        | "jianlai_run_script"
        | "jianlai_list_windows" => Some((name.strip_prefix("jianlai_")?, args)),
        _ => None,
    }
}

#[cfg(windows)]
struct Lease;
#[cfg(windows)]
impl Drop for Lease {
    fn drop(&mut self) {
        crate::agent_glow::release();
    }
}

async fn intervention(_active: bool) {
    #[cfg(windows)]
    if _active {
        loop {
            if crate::agent_glow::user_intervened_recently(180) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
    }
    std::future::pending::<()>().await
}

impl McpSession {
    pub(crate) async fn desktop(
        &mut self,
        name: &str,
        raw: &Value,
        cancel: &Arc<AtomicBool>,
        archive: Option<&Path>,
    ) -> ToolOutcome {
        if self.read_only || cancel.load(Ordering::SeqCst) {
            return failed("not_executed", "只读或已取消，未执行桌面操作");
        }
        let Some(definition) = crate::jianlai_tools::cua_definitions()
            .iter()
            .find(|t| t["name"] == name)
        else {
            return failed("not_executed", "当前工具未启用");
        };
        let mut input = raw.clone();
        if let Some(m) = input.as_object_mut() {
            m.remove("_hostApprovedConfirmed");
        }
        let input = match crate::automation_schema::check(&definition["parameters"], &input, "参数")
        {
            Ok(value) => value,
            Err(e) => return failed("not_executed", &e),
        };
        let Some((tool, args)) = decode(name, &input) else {
            return failed("not_executed", "剑来参数无效，请按工具定义调用");
        };
        if self.cua.is_none() {
            let start = tokio::select! {
                biased;
                _=super::super::provider::wait_cancelled(cancel)=>return failed("not_executed","启动已取消"),
                result=tokio::time::timeout(Duration::from_secs(30),Driver::start())=>result,
            };
            match start {
                Ok(Ok(driver)) => self.cua = Some(driver),
                Ok(Err(e)) => return failed("not_executed", &e.message),
                Err(_) => return failed("not_executed", "Cua Driver 启动超时"),
            }
        }
        let active = foreground(&args)
            || matches!(tool, "bring_to_front" | "run_script" | "replay_trajectory");
        #[cfg(windows)]
        let _lease = if active {
            crate::agent_glow::hold();
            let lease = Lease;
            if crate::agent_glow::begin_mutating_desktop_action(180) {
                return failed("user_intervened", "用户接管，未执行操作");
            }
            Some(lease)
        } else {
            None
        };
        // Taking ownership first also closes the process on future drop mid-RPC.
        // Never reconnect and replay an action after timeout, cancellation or EOF.
        let mut driver = self.cua.take().unwrap();
        let result = tokio::select! {
            biased;
            _=super::super::provider::wait_cancelled(cancel)=>return failed("needs_review","操作已取消，可能部分执行，请重新观察，勿重放"),
            _=intervention(active)=>return failed("user_intervened","用户接管，已停止驱动，恢复后须重新观察"),
            result=tokio::time::timeout(Duration::from_secs(120),driver.request(tool,args.clone()))=>result,
        };
        match result {
            Ok(Ok(result)) => {
                self.cua = Some(driver);
                outcome(result, archive, &args, input["structured"] == true)
            }
            Ok(Err(e)) if e.code == "tool" => {
                self.cua = Some(driver);
                failed("not_executed", &e.message)
            }
            Ok(Err(e)) => failed(
                "needs_review",
                &format!("{}。请重新观察，勿重放", e.message),
            ),
            Err(_) => failed(
                "needs_review",
                "Cua Driver 超时，可能部分执行，请重新观察，勿重放",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bundled_driver_executes_and_stops_on_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mut session = McpSession::new(Default::default(), tmp.path().into(), false).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let catalog = session
            .desktop("jianlai_driver", &json!({"tool":"list"}), &cancel, None)
            .await;
        assert!(!catalog.is_error, "{:?}", catalog.content);
        assert!(catalog.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("run_steps"));
        let describe = session
            .desktop(
                "jianlai_driver",
                &json!({"tool":"describe","args":{"name":"click"}}),
                &cancel,
                None,
            )
            .await;
        assert!(describe.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("element_token"));
        let script = session
            .desktop(
                "jianlai_run_script",
                &json!({"script":"return 6 * 7;"}),
                &cancel,
                None,
            )
            .await;
        assert!(
            !script.is_error && json!(script.content).to_string().contains("42"),
            "{:?}",
            script.content
        );
        let batch = session
            .desktop(
                "jianlai_run_steps",
                &json!({"steps":[{"tool":"click","args":{}},{"tool":"click","args":{}}]}),
                &cancel,
                None,
            )
            .await;
        assert!(batch.is_error, "{:?}", batch.content);
        assert_eq!(batch.details.unwrap()["completedActions"], 0);
        session.close();
        assert!(session.cua.is_none());
    }

    #[tokio::test]
    async fn cancellation_discards_the_active_runtime_without_affecting_another_session() {
        let tmp = tempfile::tempdir().unwrap();
        let new_session = || McpSession::new(Default::default(), tmp.path().into(), false).unwrap();
        let (mut a, mut b) = (new_session(), new_session());
        let cancel = Arc::new(AtomicBool::new(false));
        let list = json!({"tool":"list"});
        for session in [&mut a, &mut b] {
            let result = session
                .desktop("jianlai_driver", &list, &cancel, None)
                .await;
            assert!(!result.is_error, "{:?}", result.content);
        }
        let pid = |s: &McpSession| match &s.cua.as_ref().unwrap().conn.wire {
            Wire::Stdio(w) => w.child.id().unwrap(),
            _ => panic!("expected a direct stdio session"),
        };
        let other = pid(&b);
        assert_ne!(pid(&a), other);
        let script = json!({"script":"await cua.sleep(2000); return 7;"});
        let (out, _) = tokio::join!(
            a.desktop("jianlai_run_script", &script, &cancel, None),
            async {
                tokio::time::sleep(Duration::from_millis(75)).await;
                cancel.store(true, Ordering::SeqCst);
            }
        );
        assert!(out.is_error && a.cua.is_none(), "{:?}", out.content);
        assert_eq!(pid(&b), other);
        assert!(
            !b.desktop(
                "jianlai_driver",
                &list,
                &Arc::new(AtomicBool::new(false)),
                None
            )
            .await
            .is_error
        );
    }

    #[tokio::test]
    async fn no_start_when_readonly_or_cancelled() {
        for ro in [true, false] {
            let mut session = McpSession::new(Default::default(), PathBuf::new(), ro).unwrap();
            let out = session
                .desktop(
                    "jianlai_list_windows",
                    &json!({}),
                    &Arc::new(AtomicBool::new(!ro)),
                    None,
                )
                .await;
            assert!(out.is_error && session.cua.is_none());
        }
    }

    #[tokio::test]
    async fn invalid_batches_and_unknown_fields_never_start_driver() {
        let mut session = McpSession::new(Default::default(), PathBuf::new(), false).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        for args in [
            json!({"steps":[]}),
            json!({"steps":[{}],"background":true}),
            json!({"steps":[42]}),
        ] {
            let out = session
                .desktop("jianlai_run_steps", &args, &cancel, None)
                .await;
            assert!(out.is_error && session.cua.is_none());
        }
    }

    #[test]
    fn explicit_structured_observation_retains_original_rows() {
        let data = json!({"elements":[{"name":"保存","element_token":"s0:1"}],"snapshot_id":"s0"});
        let result = outcome(
            json!({"structuredContent":data,"content":[{"type":"text","text":"short"}]}),
            None,
            &json!({"tree_format":"elements"}),
            false,
        );
        assert_eq!(
            serde_json::from_str::<Value>(result.content[0]["text"].as_str().unwrap()).unwrap(),
            data
        );
    }

    #[test]
    fn original_frame_and_partial_receipt_survive() {
        let dir = tempfile::tempdir().unwrap();
        let r = outcome(
            json!({"content":[{"type":"image","mimeType":"image/png","data":"AQID"}],"isError":true,
            "structuredContent":{"ok":false,"failed_step":2,"snapshot_id":"s1","capture_id":"c1"}}),
            Some(dir.path()),
            &json!({"pid":8,"window_id":5}),
            false,
        );
        assert!(r.is_error);
        let details = r.details.unwrap();
        assert_eq!(details["completedActions"], 2);
        assert_eq!(details["images"][0]["frameStream"], "cua:8:5");
        assert_eq!(
            std::fs::read(details["images"][0]["path"].as_str().unwrap()).unwrap(),
            [1, 2, 3]
        );
    }

    #[test]
    fn routing_preserves_nested_fields_and_rejects_ambiguous_arguments() {
        let step = json!({"steps":[{"tool":"press_key","args":{"key":"ENTER","delivery_mode":"foreground"}}],"observe":{},"notes":"submit","_hostApprovedConfirmed":true});
        let (name, args) = decode("jianlai_run_steps", &step).unwrap();
        assert_eq!(name, "run_steps");
        assert!(foreground(&args));
        assert_eq!(args["steps"], step["steps"]);
        assert!(args.get("notes").is_none() && args.get("_hostApprovedConfirmed").is_none());
        assert!(decode("jianlai_driver", &json!({"tool":"click","pid":1})).is_none());
    }
}

/// Exercise an isolated, disposable target on an interactive Windows desktop.
/// No external application, user document or guessed pixel is ever targeted.
#[cfg(all(test, windows))]
#[tokio::test]
#[ignore = "requires an unlocked interactive Windows desktop"]
async fn cua_windows_background_roundtrip() {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};
    fn desktop_state() -> (usize, i32, i32) {
        let mut p = POINT { x: 0, y: 0 };
        unsafe {
            assert_ne!(GetCursorPos(&mut p), 0);
            (GetForegroundWindow() as usize, p.x, p.y)
        }
    }
    let fixture = r#"
Add-Type -AssemblyName System.Windows.Forms
$target = New-Object System.Windows.Forms.Form
$target.Text = 'Nova Cua test target'
$edit = New-Object System.Windows.Forms.TextBox
$edit.AccessibleName = 'NovaTestField'
$edit.Dock = 'Top'
$target.Controls.Add($edit)
$front = New-Object System.Windows.Forms.Form
$front.Text = 'Nova Cua foreground witness'
$front.Add_Shown({
  $target.Show()
  $front.Activate()
  [Console]::WriteLine($target.Handle.ToInt64())
  [Console]::Out.Flush()
})
$edit.Add_TextChanged({[Console]::WriteLine($edit.Text);[Console]::Out.Flush()})
[System.Windows.Forms.Application]::Run($front)
"#;
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", fixture])
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let pid = child.id().unwrap();
    let wid = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut s = McpSession::new(Default::default(), tmp.path().into(), false).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let windows = s
        .desktop("jianlai_list_windows", &json!({"pid":pid}), &cancel, None)
        .await;
    assert!(windows.content.iter().any(|v| v["text"]
        .as_str()
        .unwrap_or("")
        .contains("Nova Cua test target")));
    let before = desktop_state();
    assert_ne!(before.0, wid as usize);
    let view = s
        .desktop(
            "jianlai_get_window_state",
            &json!({"pid":pid,"window_id":wid,"tree_format":"elements","include_screenshot":true}),
            &cancel,
            Some(tmp.path()),
        )
        .await;
    assert!(!view.is_error, "{:?}", view.content);
    let meta = view.details.unwrap();
    assert!(Path::new(meta["images"][0]["path"].as_str().unwrap()).is_file());
    let data: Value = serde_json::from_str(view.content[0]["text"].as_str().unwrap()).unwrap();
    let token = data["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["label"] == "NovaTestField")
        .unwrap()["element_token"]
        .as_str()
        .unwrap();
    let result = s
        .desktop(
            "jianlai_run_steps",
            &json!({"pid":pid,"window_id":wid,"delivery_mode":"background","steps":[
        {"tool":"set_value","args":{"element_token":token,"value":"Nova-42"}}
    ],"observe":{}}),
            &cancel,
            None,
        )
        .await;
    assert!(!result.is_error, "{:?}", result.content);
    let text = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(text, "Nova-42");
    assert_eq!(desktop_state(), before);
    child.kill().await.unwrap();
}
