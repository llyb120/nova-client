//! User-initiated attachment to an existing browser. No process ownership, port
//! scanning, automatic reconnection, cookie transfer, or profile seeding.
use super::cdp_direct::CdpClient;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};

const INSTRUCTIONS: &str = "请在 Chrome 144+ 打开 chrome://inspect/#remote-debugging，开启远程调试，再到「设置 → 剑来」连接并在浏览器中确认。";
const INVALID_ENDPOINT: &str = "仅接受本机 127.0.0.1 的浏览器级 CDP WebSocket 端点";

/// Connection-scoped IDs never overlap with managed H<n> tags.
pub(super) fn is_tag(tag: &str) -> bool {
    tag.starts_with("CD-")
}

#[derive(Default)]
pub(super) struct Scope {
    // Empty until Chrome identifies the default (non-incognito) context.
    pub context: OnceLock<String>,
    nonce: OnceLock<String>,
    // Never adopt pre-existing incognito windows. This context is created
    // only after the user opts in and expires with the debugging session.
    pub allow_private: bool,
    pub private: tokio::sync::OnceCell<String>,
}

impl Scope {
    pub fn tag(&self, n: u64) -> String {
        let nonce = self
            .nonce
            .get_or_init(|| uuid::Uuid::new_v4().simple().to_string());
        format!("CD-{}-{n}", &nonce[..12])
    }

    pub fn is_private(&self, info: &Value) -> bool {
        self.private
            .get()
            .is_some_and(|id| info["browserContextId"].as_str() == Some(id.as_str()))
    }

    pub fn accepts(&self, info: &Value) -> bool {
        self.context.get().is_some_and(|id| {
            (info["browserContextId"].as_str() == Some(id.as_str()) || self.is_private(info))
                && info["type"] == "page"
                && info["subtype"].as_str().is_none_or(str::is_empty)
                && info["url"].as_str().is_some_and(|url| {
                    url == "about:blank"
                        || url.starts_with("https://")
                        || url.starts_with("http://")
                })
        })
    }
}

/// M144 supports approval mode but omits defaultBrowserContextId. Chrome
/// resolves a hidden target without a browserContextId through
/// BrowserHandler::FindBrowserContext -> GetDefaultBrowserContext. Probe only
/// our own blank target, never a user's tab. Hidden targets have socket lifetime.
pub(super) async fn default_context(client: &CdpClient) -> Result<String, String> {
    const UNKNOWN: &str = "浏览器未提供可验证的默认上下文，已停止连接";
    let contexts = client
        .call("Target.getBrowserContexts", json!({}), None)
        .await?;
    if let Some(id) = contexts["defaultBrowserContextId"]
        .as_str()
        .filter(|id| !id.is_empty())
    {
        return Ok(id.to_owned());
    }
    let other_ids = contexts["browserContextIds"].as_array().ok_or(UNKNOWN)?;
    let created = client
        .call(
            "Target.createTarget",
            json!({
                "url": "about:blank", "hidden": true, "background": true
            }),
            None,
        )
        .await?;
    let target = created["targetId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(UNKNOWN)?;
    let params = json!({"targetId": target});
    let info = client
        .call("Target.getTargetInfo", params.clone(), None)
        .await;
    let closed = client.call("Target.closeTarget", params, None).await?;
    let info = &info?["targetInfo"];
    if closed["success"] != true
        || info["targetId"] != target
        || info["url"] != "about:blank"
        || other_ids.contains(&info["browserContextId"])
    {
        return Err(UNKNOWN.into());
    }
    info["browserContextId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| UNKNOWN.into())
}

fn endpoint(port: &str, path: &str) -> Result<String, String> {
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or(INVALID_ENDPOINT)?;
    if path != "/devtools/browser"
        && !path.strip_prefix("/devtools/browser/").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(INVALID_ENDPOINT.into());
    }
    Ok(format!("ws://127.0.0.1:{port}{path}"))
}

pub(super) fn read_endpoint(dir: &Path) -> Result<String, String> {
    let path = dir.join("DevToolsActivePort");
    let meta = path.symlink_metadata().map_err(|_| INSTRUCTIONS)?;
    if !meta.is_file() || meta.len() > 512 {
        return Err(INVALID_ENDPOINT.into());
    }
    let mut raw = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(513).read_to_string(&mut raw))
        .map_err(|_| INSTRUCTIONS)?;
    let mut lines = raw.lines();
    match (lines.next(), lines.next(), lines.next()) {
        (Some(port), Some(path), None) => endpoint(port, path),
        _ => Err(INVALID_ENDPOINT.into()),
    }
}

fn chrome_dir(chromium: bool) -> Option<PathBuf> {
    #[cfg(windows)]
    let (base, chrome, other) = (
        std::env::var_os("LOCALAPPDATA"),
        "Google/Chrome/User Data",
        "Chromium/User Data",
    );
    #[cfg(target_os = "macos")]
    let (base, chrome, other) = (
        std::env::var_os("HOME"),
        "Library/Application Support/Google/Chrome",
        "Library/Application Support/Chromium",
    );
    #[cfg(all(unix, not(target_os = "macos")))]
    let (base, chrome, other) = (
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .or_else(|| {
                std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config").into_os_string())
            }),
        "google-chrome",
        "chromium",
    );
    Some(PathBuf::from(base?).join(if chromium { other } else { chrome }))
}

fn manual_endpoint(ws: &str) -> Result<String, String> {
    let (port, path) = ws
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|s| s.split_once('/'))
        .ok_or(INVALID_ENDPOINT)?;
    endpoint(port, &format!("/{path}"))
}

pub(super) const OFFLINE: &str =
    "未连接 Chrome CDP。当前仅可使用无头模式。请在本机「设置 → 剑来」连接 Chrome。";

#[derive(Clone)]
struct Session {
    id: String,
    name: String,
    port: u16,
    client: CdpClient,
    // Only new background tabs explicitly opened in this mode enter the sidebar.
    // Never register the rest of the user's open tabs as Nova-owned.
    shared_tabs: Option<Arc<Mutex<HashMap<String, String>>>>,
}

#[derive(Clone)]
pub(super) struct LoginSync {
    pub client: CdpClient,
    owners: Arc<Mutex<HashMap<String, String>>>,
}

impl LoginSync {
    pub fn track(&self, app: &AppHandle, thread_id: &str, tag: &str) {
        self.owners
            .lock()
            .unwrap()
            .insert(tag.to_owned(), thread_id.to_owned());
        super::cdp_direct::mark_active_tab_for_thread(app, thread_id, tag);
        let _ = app.emit("headless:opened", json!({"threadId":thread_id}));
    }

    pub fn owns(&self, thread_id: &str, tag: &str) -> bool {
        self.owners
            .lock()
            .unwrap()
            .get(tag)
            .is_some_and(|id| id == thread_id)
            && self.client.has_tab(tag)
    }

    pub fn tabs(&self, thread_id: &str) -> Vec<super::protocol::TabInfo> {
        let mut owners = self.owners.lock().unwrap();
        owners.retain(|tag, _| self.client.has_tab(tag));
        self.client
            .list_tabs()
            .into_iter()
            .filter(|tab| !tab.incognito && owners.get(&tab.tag).is_some_and(|id| id == thread_id))
            .collect()
    }

    pub fn release(&self, thread_id: &str) {
        self.owners.lock().unwrap().retain(|_, id| id != thread_id);
    }
}

/// Keep Chrome's own origin, cookie, partition and storage semantics. No browser
/// login credentials are exported or serialized to implement synchronization.
pub(super) fn login_sync(app: &AppHandle) -> Option<LoginSync> {
    sessions(app).into_iter().find_map(|s| {
        Some(LoginSync {
            client: s.client,
            owners: s.shared_tabs?,
        })
    })
}

#[derive(Default)]
pub(super) struct Attachment {
    // The last explicitly selected connection is used for new real tabs.
    sessions: Mutex<Vec<Session>>,
    connecting: tokio::sync::Mutex<()>,
}

fn sessions(app: &AppHandle) -> Vec<Session> {
    let Some(state) = app.try_state::<Attachment>() else {
        return Vec::new();
    };
    let mut list = state.sessions.lock().unwrap();
    list.retain(|s| s.client.is_alive());
    list.clone()
}

pub(super) fn named_clients(app: &AppHandle) -> Vec<(String, CdpClient)> {
    sessions(app)
        .into_iter()
        .rev()
        .map(|s| (s.name, s.client))
        .collect()
}

pub(super) fn clients(app: &AppHandle) -> Vec<CdpClient> {
    sessions(app).into_iter().rev().map(|s| s.client).collect()
}

pub(super) fn current(app: &AppHandle) -> Option<CdpClient> {
    sessions(app).pop().map(|s| s.client)
}

pub(super) fn for_tab(app: &AppHandle, tag: &str) -> Result<CdpClient, String> {
    clients(app).into_iter().find(|c| c.has_tab(tag)).ok_or_else(||
        format!("CDP 标签 {tag} 已关闭、失效或调试已断开。请检查连接并用 browser_tabs(action=\"list\") 重新选择标签。"))
}

pub(super) fn status(app: &AppHandle) -> Value {
    let active = sessions(app);
    let connected = !active.is_empty();
    let browsers: Vec<_> = active
        .iter()
        .map(|s| {
            json!({
                "id": s.id, "name":s.name, "allowPrivate":s.client.private_allowed()
            })
        })
        .collect();
    json!({
        "connected":connected,"realConnected":connected,"cdpConnected":connected,
        "headlessConnected":super::cdp_direct::current_client(app).is_some(),
        "browser":active.last().map(|s| &s.name),
        "primary":active.last().map(|s| &s.id),
        "loginSyncId":active.iter().find(|s|s.shared_tabs.is_some()).map(|s|&s.id),
        "incognitoAllowed":active.last().is_some_and(|s| s.client.private_allowed()),
        "browsers":browsers
    })
}

fn broadcast(app: &AppHandle) {
    let _ = app.emit_to("main", "browser:cdp-status", status(app));
}

/// Only reachable from the local main webview. Status never reads a file,
/// opens a socket or reveals the browser's WebSocket address.
pub(super) async fn control(
    app: &AppHandle,
    operation: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<Attachment>();
    let mut stop_preview = None;
    match operation {
        "cdp_status" => return Ok(status(app)),
        "cdp_tabs" => {
            let mut groups = Vec::new();
            for session in sessions(app) {
                session.client.refresh_targets().await?;
                let tabs: Vec<_> = session
                    .client
                    .list_tabs()
                    .into_iter()
                    .map(|t| {
                        json!({
                            "tag": t.tag, "title": t.title, "incognito": t.incognito,
                            "controlled": session.client.is_attached_tab(&t.tag)
                        })
                    })
                    .collect();
                groups.push(json!({"id":session.id,"name":session.name,"tabs":tabs}));
            }
            let mut result = status(app);
            result["groups"] = json!(groups);
            return Ok(result);
        }
        "cdp_focus" => {
            let tag = args["tab"].as_str().ok_or("请选择标签")?;
            for_tab(app, tag)?.select_tab(tag).await?;
            return Ok(status(app));
        }
        "cdp_sync_login" | "cdp_stop_sync" => {
            let _guard = state
                .connecting
                .try_lock()
                .map_err(|_| "正在等待 Chrome 授权")?;
            let mut list = state.sessions.lock().unwrap();
            let i = list
                .iter()
                .position(|s| args["id"] == s.id && s.client.is_alive())
                .ok_or("请选择已连接的 Chrome 实例")?;
            if operation == "cdp_sync_login" {
                if list
                    .iter()
                    .any(|s| s.client.is_alive() && s.shared_tabs.is_some() && args["id"] != s.id)
                {
                    return Err("请先取消其他实例的登录态同步".into());
                }
                list[i].shared_tabs.get_or_insert_with(Default::default);
            } else if list[i].shared_tabs.take().is_some() {
                stop_preview = Some(list[i].client.clone());
            }
        }
        "cdp_select" | "cdp_disconnect" => {
            let _guard = state
                .connecting
                .try_lock()
                .map_err(|_| "正在等待 Chrome 授权")?;
            let mut list = state.sessions.lock().unwrap();
            if operation == "cdp_disconnect" && args["id"].is_null() {
                for s in list.drain(..) {
                    s.client.disconnect();
                }
            } else {
                let i = list
                    .iter()
                    .position(|s| args["id"] == s.id)
                    .ok_or("该连接已断开")?;
                let session = list.remove(i);
                if operation == "cdp_select" {
                    list.push(session);
                } else {
                    session.client.disconnect();
                }
            }
        }
        "cdp_connect" => {
            let _guard = state
                .connecting
                .try_lock()
                .map_err(|_| "正在等待 Chrome 允许连接")?;
            let endpoint = match args["source"].as_str() {
                Some("chrome" | "chromium") => {
                    let dir = chrome_dir(args["source"] == "chromium").ok_or(INSTRUCTIONS)?;
                    tokio::task::spawn_blocking(move || read_endpoint(&dir))
                        .await
                        .map_err(|_| INSTRUCTIONS)??
                }
                Some("manual") => {
                    manual_endpoint(args["endpoint"].as_str().unwrap_or_default().trim())?
                }
                _ => return Err("请选择 Chrome 或 Chromium".into()),
            };
            let port = tauri::Url::parse(&endpoint)
                .ok()
                .and_then(|u| u.port_or_known_default())
                .ok_or(INVALID_ENDPOINT)?;
            if sessions(app).iter().any(|s| s.port == port) {
                return Err("此浏览器已连接。更改无痕授权需先断开此连接。".into());
            }
            let client = tokio::time::timeout(
                Duration::from_secs(60),
                CdpClient::connect_attached(
                    &endpoint,
                    args["allowPrivate"] == true,
                    Some(app.clone()),
                ),
            )
            .await
            .map_err(|_| "等待 Chrome 授权超时，请手动重新连接")?
            .map_err(|e| format!("连接失败（{e}）。{INSTRUCTIONS}"))?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            let default_name = if args["source"] == "chromium" {
                "Chromium"
            } else {
                "Chrome"
            };
            let name = args["name"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|s| s.chars().take(32).collect())
                .unwrap_or_else(|| format!("{default_name} · {}", &id[..4]));
            state.sessions.lock().unwrap().push(Session {
                id,
                name,
                port,
                client: client.clone(),
                shared_tabs: None,
            });
            let handle = app.clone();
            // Observe socket loss without reconnecting, repeating a prompt or replaying a command.
            tauri::async_runtime::spawn(async move {
                while client.is_alive() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                broadcast(&handle);
            });
        }
        _ => return Err("未知 CDP 操作".into()),
    }
    if let Some(client) = stop_preview {
        client.stop_screencast(true).await;
    }
    broadcast(app);
    Ok(status(app))
}

/// Project DOM CSS coordinates onto the desktop. engine.rs additionally
/// calibrates against the native Chrome render widget on Windows.
pub(super) fn viewport_rect(metrics: &Value) -> Option<[f64; 5]> {
    let [x, y, outer_w, outer_h, w, h, scale]: [f64; 7] =
        serde_json::from_value(metrics.clone()).ok()?;
    if [outer_w, outer_h, w, h, scale].iter().any(|n| *n <= 0.0) {
        return None;
    }
    let border = ((outer_w - w) / 2.0).max(0.0);
    let toolbar = (outer_h - h - border).max(0.0);
    Some([
        ((x + border) * scale).round(),
        ((y + toolbar) * scale).round(),
        (w * scale).round(),
        (h * scale).round(),
        scale,
    ])
}

/// Chrome may report a suggested name but omit the final path. Only a completed
/// browser event for a download we observed on an attached page may grant access.
pub(super) fn record_download(
    items: &mut std::collections::VecDeque<Value>,
    method: &str,
    params: &Value,
) {
    let Some(id) = params["guid"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    if method.ends_with(".downloadWillBegin") {
        if items.iter().any(|d| d["id"] == id) {
            return;
        }
        items.push_back(json!({
            "id":id, "url":params["url"].as_str().unwrap_or_default().chars().take(4096).collect::<String>(),
            "suggestedFilename":params["suggestedFilename"], "state":"in_progress",
            "startedAtMs":chrono::Utc::now().timestamp_millis()
        }));
        if items.len() > 100 {
            items.pop_front();
        }
    } else if let Some(item) = items.iter_mut().rev().find(|d| d["id"] == id) {
        if params["state"] == "completed" && method == "Browser.downloadProgress" {
            if let Some(path) = params["filePath"]
                .as_str()
                .map(Path::new)
                .filter(|p| p.is_absolute() && p.is_file() && !p.is_symlink())
            {
                item["path"] = json!(path);
                item["exists"] = json!(true);
            }
        }
        if item["state"] != "in_progress" {
            return;
        }
        item["state"] = json!(match params["state"].as_str() {
            Some("completed") => "complete",
            Some("canceled") => "canceled",
            _ => "in_progress",
        });
        item["bytesReceived"] = params["receivedBytes"].clone();
        item["totalBytes"] = params["totalBytes"].clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_completed_browser_download_can_grant_an_upload_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("fixture.txt");
        std::fs::write(&file, "fixture").unwrap();
        let mut items = std::collections::VecDeque::new();
        let end = json!({"guid":"test","state":"completed","filePath":file});
        record_download(&mut items, "Browser.downloadProgress", &end);
        assert!(items.is_empty());
        record_download(
            &mut items,
            "Page.downloadWillBegin",
            &json!({"guid":"test"}),
        );
        record_download(&mut items, "Page.downloadProgress", &end);
        assert!(items[0]["path"].is_null());
        record_download(
            &mut items,
            "Browser.downloadProgress",
            &json!({"guid":"test","state":"completed"}),
        );
        assert!(items[0]["path"].is_null());
        record_download(&mut items, "Browser.downloadProgress", &end);
        assert_eq!(items[0]["path"], json!(file));
        assert_eq!(items[0]["state"], "complete");
    }

    #[test]
    fn direct_endpoint_is_strictly_local_and_browser_only() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_endpoint(dir.path()).is_err());
        let path = dir.path().join("DevToolsActivePort");
        std::fs::write(&path, "45321\r\n/devtools/browser/a-b-c\r\n").unwrap();
        assert_eq!(
            read_endpoint(dir.path()).unwrap(),
            "ws://127.0.0.1:45321/devtools/browser/a-b-c"
        );
        for bad in [
            "0\n/devtools/browser/test",
            "65536\n/devtools/browser/test",
            "42\n@host/devtools/browser/test",
            "42\n/devtools/page/id",
            "42\n/devtools/browser/test\nmore",
            "42\n/devtools/browser/../x",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(read_endpoint(dir.path()).is_err());
        }
        for bad in [
            "ws://example.com:9222/devtools/browser/test",
            "ws://127.0.0.1:9222@other/devtools/browser/id",
            "ws://127.0.0.1:9222/devtools/browser/id?q",
            "http://127.0.0.1:9222/json/version",
        ] {
            assert!(manual_endpoint(bad).is_err());
        }
        assert!(manual_endpoint("ws://127.0.0.1:9222/devtools/browser").is_ok());
    }

    #[tokio::test]
    async fn denied_handshake_stops_without_retry_or_endpoint_disclosure() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            drop(socket);
            assert!(
                tokio::time::timeout(Duration::from_millis(250), listener.accept())
                    .await
                    .is_err()
            );
        });
        let result = CdpClient::connect_attached(
            &format!("ws://{addr}/devtools/browser/test-nonce"),
            false,
            None,
        )
        .await;
        let err = result.err().expect("403 must end this attempt");
        assert!(!err.contains("test-nonce"));
        server.await.unwrap();
    }

    #[test]
    fn direct_targets_require_the_identified_default_context() {
        let scope = Scope::default();
        let mut info = json!({"browserContextId":"main","type":"page","url":"https://example.com"});
        assert!(!scope.accepts(&info));
        scope.context.set("main".into()).unwrap();
        assert!(scope.accepts(&info));
        for other in [json!("private"), Value::Null] {
            info["browserContextId"] = other;
            assert!(!scope.accepts(&info));
        }
        info["browserContextId"] = json!("main");
        for url in [
            "file:///tmp/example",
            "chrome://settings",
            "devtools://devtools/",
            "chrome-extension://x/y",
        ] {
            info["url"] = json!(url);
            assert!(!scope.accepts(&info));
        }
        assert_ne!(scope.tag(1), Scope::default().tag(1));
    }
}
