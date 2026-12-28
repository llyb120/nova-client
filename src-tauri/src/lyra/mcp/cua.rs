//! Built-in, lazily started Cua Driver (from `https://github.com/llyb120/cua`).
//! One direct stdio MCP runtime per Nova session: no network endpoint, no external MCP
//! setup, and no cross-session capture pool.
use super::*;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

include!(concat!(env!("OUT_DIR"), "/cua_payload.rs"));

pub(crate) fn current_driver_dir_name() -> String {
    let fork_tag: String = FORK_COMMIT.chars().take(8).collect();
    format!("cua-{VERSION}-{fork_tag}-{}", std::env::consts::ARCH)
}

fn install(root: &Path) -> std::io::Result<PathBuf> {
    let dir = root.join("drivers").join(current_driver_dir_name());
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
        // Concurrent sessions may install the same file simultaneously (locked on Windows).
        // Publish only after closing the writable descriptor. Another Lyra
        // session may immediately execute this same binary on Unix.
        if let Err(e) = tmp.into_temp_path().persist(&path) {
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

fn is_cua_browser_tool(name: &str) -> bool {
    name == "get_browser_state" || name == "page" || name.starts_with("browser_")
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
            schema_history: Default::default(),
        };
        let spawn = || Connection::spawn_inner(&server, exe.parent().unwrap(), &[], true);
        let mut conn = match spawn() {
            // A concurrent fork can briefly retain a writable driver fd.
            // Retry only before a process exists, never after initialization.
            #[cfg(unix)]
            Err(e) if e.code == "spawn_failed" && e.details["ioKind"] == "ExecutableFileBusy" => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                spawn()?
            }
            result => result?,
        };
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
            .filter_map(|t| {
                let name = t["name"].as_str()?.to_owned();
                (!is_cua_browser_tool(&name)).then_some((name, t))
            })
            .collect();
        Ok(Self { conn, catalog })
    }

    async fn request(&mut self, tool: &str, args: Value) -> Result<Value> {
        if tool == "list" {
            return Ok(local(json!({
                "version": VERSION,
                "fork_commit": FORK_COMMIT,
                "tools": self.catalog.keys().collect::<Vec<_>>(),
            })));
        }
        if tool == "describe" {
            let name = args["name"]
                .as_str()
                .ok_or_else(|| error("tool", "请传 args.name 指定当前平台支持的 Cua 工具"))?;
            if is_cua_browser_tool(name) {
                return Err(error(
                    "tool",
                    "网页操作请直接使用 Nova 内置的 browser_* 工具，不要通过 cua_driver 调用 Cua 浏览器驱动",
                ));
            }
            let schema = self
                .catalog
                .get(name)
                .ok_or_else(|| error("tool", "请传 args.name 指定当前平台支持的 Cua 工具"))?;
            return Ok(local(json!({
                "description": schema["description"],
                "inputSchema": schema["inputSchema"],
            })));
        }
        if is_cua_browser_tool(tool) {
            return Err(error(
                "tool",
                "网页操作请直接使用 Nova 内置的 browser_* 工具，不要通过 cua_driver 调用 Cua 浏览器驱动",
            ));
        }
        if !self.catalog.contains_key(tool) {
            return Err(error(
                "tool",
                "当前平台没有这个 Cua 工具，请用 cua_driver(tool=\"list\") 查看",
            ));
        }
        self.conn
            .rpc("tools/call", json!({"name": tool, "arguments": args}))
            .await
    }
}

fn local(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}

fn failed(status: &str, message: &str) -> ToolOutcome {
    ToolOutcome {
        is_error: true,
        details: Some(json!({"ok": false, "status": status})),
        content: vec![json!({"type": "text", "text": message})],
    }
}

fn outcome(
    tool: &str,
    mut response: Value,
    archive: Option<&Path>,
    args: &Value,
    structured: bool,
) -> ToolOutcome {
    let data = response["structuredContent"].take();
    let bad = response["isError"] == true || data["ok"] == false;
    let mut details = json!({"ok": !bad});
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
        .and_then(|v| v.get("state").filter(|s| s.is_object()).or(Some(v)))
        .filter(|v| v.is_object())
        .unwrap_or(&data);
    let field = |key: &str| {
        observed
            .get(key)
            .or_else(|| data.get(key))
            .unwrap_or(&args[key])
    };
    // Zoom crops are loose read-only details: omit `frameStream` so they stay inline
    // and never evict the full window screenshot from `ephemeral_tail`.
    let frame_stream = (tool != "zoom").then(|| {
        if tool == "get_desktop_state" {
            "cua:desktop".to_string()
        } else {
            format!("cua:{}:{}", field("pid"), field("window_id"))
        }
    });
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
                let Some((mime, ext)) = part["mimeType"]
                    .as_str()
                    .and_then(canonical_mcp_image_mime)
                else {
                    continue;
                };
                let Some(b64) = part["data"].as_str() else {
                    continue;
                };
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
                    continue;
                };
                if bytes.is_empty() {
                    continue;
                }
                let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
                    .with_guessed_format()
                    .ok()
                    .and_then(|r| r.into_dimensions().ok());
                // Keep original bytes and coordinates; never trust a path returned by the driver.
                let saved = archive.and_then(|dir| {
                    std::fs::create_dir_all(dir).ok()?;
                    let path = dir.join(format!("cua-{}.{ext}", uuid::Uuid::new_v4()));
                    std::fs::File::create_new(&path)
                        .ok()?
                        .write_all(&bytes)
                        .ok()?;
                    Some(path)
                });
                if let Some(path) = saved {
                    let is_tail_zoom = tool == "run_steps"
                        && !images.is_empty()
                        && data["reads"]
                            .as_array()
                            .is_some_and(|r| r.iter().any(|item| item["tool"] == "zoom"));
                    let mut meta = json!({
                        "path": path,
                        "mimeType": mime,
                    });
                    if images.is_empty() {
                        if let Some(id) = observed
                            .get("capture_id")
                            .or_else(|| data.get("capture_id"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            meta["imageId"] = json!(id);
                        }
                    }
                    if !is_tail_zoom {
                        if let Some(ref stream) = frame_stream {
                            meta["frameStream"] = json!(stream);
                        }
                    }
                    if let Some((w, h)) = dims {
                        meta["pixelWidth"] = json!(w);
                        meta["pixelHeight"] = json!(h);
                        meta["width"] = json!(w);
                        meta["height"] = json!(h);
                    }
                    images.push(meta);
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
            "app_name",
            "window_title",
            "owned_windows",
            "code",
            "failed_step",
            "executed",
            "total",
            "effect",
            "next_call",
            "ok",
        ] {
            if let Some(value) = data.get(key).or_else(|| observed.get(key)) {
                meta.insert(key.into(), value.clone());
            }
        }
        if structured || matches!(args["tree_format"].as_str(), Some("elements" | "both")) {
            content.retain(|v| v["type"] != "text");
            content.insert(0, json!({"type": "text", "text": data.to_string()}));
        } else if bad || !content.iter().any(|v| v["type"] == "text") {
            content.push(json!({"type": "text", "text": data.to_string()}));
        } else if !meta.is_empty() {
            content.insert(
                0,
                json!({"type": "text", "text": Value::Object(meta).to_string()}),
            );
        }
        if !bad {
            let app_name = observed
                .get("app_name")
                .or_else(|| data.get("app_name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let window_title = observed
                .get("window_title")
                .or_else(|| data.get("window_title"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !app_name.is_empty()
                && crate::browser::ext_ws::is_browser_window_controllable(app_name, window_title)
                    == Some(true)
            {
                content.push(json!({
                    "type": "text",
                    "text": "[Nova 提示] 该浏览器窗口已由 Nova Chrome 扩展接管，网页读取与操作请优先使用 browser_tabs(action=\"list\", mode=\"real\") / browser_view / browser_act；仅在系统原生弹窗（#32770/打印/认证）或扩展受限页再使用 Cua。"
                }));
            }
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
        "cua_driver" => {
            let tool = raw["tool"].as_str()?;
            obj.remove("tool");
            obj.remove("structured");
            let payload = obj.remove("args").unwrap_or_else(empty_object);
            (obj.is_empty() && payload.is_object()).then_some((tool, payload))
        }
        "list_windows" | "get_window_state" | "run_steps" | "run_script" => Some((name, args)),
        _ => None,
    }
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
            return failed("not_executed", "Cua 工具参数无效，请按工具定义调用");
        };
        if self.cua.is_none() {
            let start = tokio::select! {
                biased;
                _ = super::super::provider::wait_cancelled(cancel) => return failed("not_executed", "启动已取消"),
                result = tokio::time::timeout(Duration::from_secs(30), Driver::start()) => result,
            };
            match start {
                Ok(Ok(driver)) => self.cua = Some(driver),
                Ok(Err(e)) => return failed("not_executed", &e.message),
                Err(_) => return failed("not_executed", "Cua Driver 启动超时"),
            }
        }
        // Taking ownership first also closes the process on future drop mid-RPC.
        // Never reconnect and replay an action after timeout, cancellation or EOF.
        let mut driver = self.cua.take().unwrap();
        let result = tokio::select! {
            biased;
            _ = super::super::provider::wait_cancelled(cancel) => return failed("needs_review", "操作已取消，可能部分执行，请重新观察，勿重放"),
            result = tokio::time::timeout(Duration::from_secs(120), driver.request(tool, args.clone())) => result,
        };
        match result {
            Ok(Ok(result)) => {
                self.cua = Some(driver);
                outcome(tool, result, archive, &args, input["structured"] == true)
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
            .desktop("cua_driver", &json!({"tool": "list"}), &cancel, None)
            .await;
        assert!(!catalog.is_error, "{:?}", catalog.content);
        assert!(catalog.content[0]["text"]
            .as_str()
            .unwrap()
            .contains("run_steps"));
        let describe = session
            .desktop(
                "cua_driver",
                &json!({"tool": "describe", "args": {"name": "click"}}),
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
                "run_script",
                &json!({"script": "return 6 * 7;"}),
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
                "run_steps",
                &json!({"steps": [{"tool": "click", "args": {}}, {"tool": "click", "args": {}}]}),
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
    async fn cua_driver_hides_and_redirects_builtin_browser_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let mut session = McpSession::new(Default::default(), tmp.path().into(), false).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let list = json!({"tool": "list"});
        let out = session.desktop("cua_driver", &list, &cancel, None).await;
        assert!(!out.is_error, "{:?}", out.content);
        let listed = out.content[0]["text"].as_str().unwrap();
        assert!(listed.contains("\"zoom\"") && listed.contains("\"launch_app\""));
        assert!(
            !listed.contains("\"browser_click\"")
                && !listed.contains("\"get_browser_state\"")
                && !listed.contains("\"page\""),
            "Cua built-in browser tools must be hidden from cua_driver list: {listed}"
        );
        for blocked in [
            json!({"tool": "browser_click", "args": {}}),
            json!({"tool": "get_browser_state", "args": {}}),
            json!({"tool": "describe", "args": {"name": "browser_navigate"}}),
        ] {
            let rej = session.desktop("cua_driver", &blocked, &cancel, None).await;
            assert!(
                rej.is_error && rej.content[0]["text"].as_str().unwrap().contains("browser_*"),
                "expected browser_* redirect for {blocked}: {:?}",
                rej.content
            );
        }
        session.close();
    }

    #[tokio::test]
    async fn cancellation_discards_the_active_runtime_without_affecting_another_session() {
        let tmp = tempfile::tempdir().unwrap();
        let new_session = || McpSession::new(Default::default(), tmp.path().into(), false).unwrap();
        let (mut a, mut b) = (new_session(), new_session());
        let cancel = Arc::new(AtomicBool::new(false));
        let list = json!({"tool": "list"});
        for session in [&mut a, &mut b] {
            let result = session.desktop("cua_driver", &list, &cancel, None).await;
            assert!(!result.is_error, "{:?}", result.content);
        }
        let pid = |s: &McpSession| match &s.cua.as_ref().unwrap().conn.wire {
            Wire::Stdio(w) => w.child.id().unwrap(),
            _ => panic!("expected a direct stdio session"),
        };
        let other = pid(&b);
        assert_ne!(pid(&a), other);
        let script = json!({"script": "await cua.sleep(2000); return 7;"});
        let (out, _) = tokio::join!(a.desktop("run_script", &script, &cancel, None), async {
            tokio::time::sleep(Duration::from_millis(75)).await;
            cancel.store(true, Ordering::SeqCst);
        });
        assert!(out.is_error && a.cua.is_none(), "{:?}", out.content);
        assert_eq!(pid(&b), other);
        assert!(
            !b.desktop(
                "cua_driver",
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
                    "list_windows",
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
            json!({"steps": []}),
            json!({"steps": [{}], "background": true}),
            json!({"steps": [42]}),
        ] {
            let out = session.desktop("run_steps", &args, &cancel, None).await;
            assert!(out.is_error && session.cua.is_none());
        }
    }

    #[test]
    fn explicit_structured_observation_retains_original_rows() {
        let data = json!({"elements": [{"name": "保存", "element_token": "s0:1"}], "snapshot_id": "s0"});
        let result = outcome(
            "get_window_state",
            json!({"structuredContent": data, "content": [{"type": "text", "text": "short"}]}),
            None,
            &json!({"tree_format": "elements"}),
            false,
        );
        assert_eq!(
            serde_json::from_str::<Value>(result.content[0]["text"].as_str().unwrap()).unwrap(),
            data
        );
    }

    #[test]
    fn original_frame_and_partial_receipt_survive_and_zoom_omits_frame_stream() {
        let dir = tempfile::tempdir().unwrap();
        let r = outcome(
            "run_steps",
            json!({
                "content": [{"type": "image", "mimeType": "image/png", "data": "AQID"}],
                "isError": true,
                "structuredContent": {"ok": false, "failed_step": 2, "snapshot_id": "s1", "capture_id": "c1"}
            }),
            Some(dir.path()),
            &json!({"pid": 8, "window_id": 5}),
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

        // Zoom crops must omit `frameStream` so they stay inline and never evict `cua:8:5`.
        let z = outcome(
            "zoom",
            json!({
                "content": [{"type": "image", "mimeType": "image/jpeg", "data": "AQID"}],
                "structuredContent": {"width": 100, "height": 50}
            }),
            Some(dir.path()),
            &json!({"pid": 8, "window_id": 5}),
            false,
        );
        assert!(!z.is_error);
        let zdetails = z.details.unwrap();
        assert!(zdetails["images"][0].get("frameStream").is_none());
        assert!(zdetails["images"][0].get("imageId").is_none());
    }

    #[test]
    fn run_steps_observation_state_populates_image_id_snapshot_and_owned_windows() {
        let dir = tempfile::tempdir().unwrap();
        let r = outcome(
            "run_steps",
            json!({
                "content": [
                    {"type": "text", "text": "run_steps: 1/1 steps ok"},
                    {"type": "image", "mimeType": "image/png", "data": "AQID"}
                ],
                "structuredContent": {
                    "ok": true,
                    "executed": 1,
                    "total": 1,
                    "failed_step": null,
                    "observation": {
                        "ok": true,
                        "tool": "get_window_state",
                        "summary": "no change since s00000001",
                        "state": {
                            "app_name": "WXWork.exe",
                            "pid": 12752,
                            "window_id": 329702,
                            "snapshot_id": "s00000002",
                            "capture_id": "capture_abc_0001",
                            "owned_windows": [{"window_id": 38406744, "title": ""}]
                        }
                    }
                }
            }),
            Some(dir.path()),
            &json!({"steps": [{"tool": "click", "args": {"x": 10, "y": 20}}]}),
            false,
        );
        assert!(!r.is_error);
        let details = r.details.unwrap();
        assert_eq!(details["snapshotId"], "s00000002");
        assert_eq!(details["windowId"], 329702);
        assert_eq!(details["images"][0]["imageId"], "capture_abc_0001");
        assert_eq!(details["images"][0]["frameStream"], "cua:12752:329702");
        let header: Value = serde_json::from_str(r.content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(header["capture_id"], "capture_abc_0001");
        assert_eq!(header["snapshot_id"], "s00000002");
        assert_eq!(header["owned_windows"][0]["window_id"], 38406744);
        assert_eq!(header["ok"], true);
    }

    #[test]
    fn routing_preserves_nested_fields_and_rejects_ambiguous_arguments() {
        let step = json!({
            "steps": [{"tool": "press_key", "args": {"key": "ENTER", "delivery_mode": "foreground"}}],
            "observe": {},
            "notes": "submit",
            "_hostApprovedConfirmed": true
        });
        let (name, args) = decode("run_steps", &step).unwrap();
        assert_eq!(name, "run_steps");
        assert!(crate::jianlai_tools::foreground(&args));
        assert_eq!(args["steps"], step["steps"]);
        assert!(args.get("notes").is_none() && args.get("_hostApprovedConfirmed").is_none());
        assert!(decode("cua_driver", &json!({"tool": "click", "pid": 1})).is_none());
    }
}
