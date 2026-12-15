//! User-initiated attachment to an existing browser. No process ownership, port
//! scanning, automatic reconnection, cookie transfer, or profile seeding.
use super::cdp_direct::CdpClient;
use serde_json::{json, Value};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Manager};

const INSTRUCTIONS: &str = "请在 Chrome 144+ 打开 chrome://inspect/#remote-debugging，开启远程调试，再到「设置 → 剑来」连接并在浏览器中确认。";
const INVALID_ENDPOINT: &str = "仅接受本机 127.0.0.1 的浏览器级 CDP WebSocket 端点";

/// Keep this namespace disjoint from both H<n> and the extension's C<n>-<client>.
pub(super) fn is_tag(tag: &str) -> bool {
    tag.starts_with("CD-")
}

#[derive(Default)]
pub(super) struct Scope {
    // Empty until Chrome identifies the default (non-incognito) context.
    pub context: OnceLock<String>,
    nonce: OnceLock<String>,
}

impl Scope {
    pub fn tag(&self, n: u64) -> String {
        let nonce = self
            .nonce
            .get_or_init(|| uuid::Uuid::new_v4().simple().to_string());
        format!("CD-{}-{n}", &nonce[..12])
    }

    pub fn accepts(&self, info: &Value) -> bool {
        self.context.get().is_some_and(|id| {
            info["browserContextId"].as_str() == Some(id.as_str())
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

#[derive(Default)]
pub(super) struct Attachment {
    client: Mutex<Option<CdpClient>>,
    connecting: tokio::sync::Mutex<()>,
}

pub(super) fn current(app: &AppHandle) -> Option<CdpClient> {
    let managed = app.try_state::<Attachment>()?;
    let mut slot = managed.client.lock().unwrap();
    if slot.as_ref().is_some_and(|c| !c.is_alive()) {
        *slot = None;
    }
    slot.clone()
}

pub(super) fn for_tab(app: &AppHandle, tag: &str) -> Result<CdpClient, String> {
    current(app).filter(|c| c.has_tab(tag)).ok_or_else(|| {
        format!("CDP 标签 {tag} 已关闭、失效或调试已断开。请检查连接并用 browser_tabs(action=\"list\") 重新选择标签。")
    })
}

/// Only reachable from chrome_cdp_connection after its main-webview check. Status
/// never reads a file or initiates a handshake. Do not expose the browser URL.
pub(super) async fn control(
    app: &AppHandle,
    operation: &str,
    args: &Value,
) -> Result<Value, String> {
    let state = app.state::<Attachment>();
    match operation {
        "cdp_status" => {}
        "cdp_disconnect" => {
            let _guard = state
                .connecting
                .try_lock()
                .map_err(|_| "正在连接，请在 Chrome 中取消授权")?;
            if let Some(client) = state.client.lock().unwrap().take() {
                client.disconnect();
            }
        }
        "cdp_connect" => {
            let _guard = state
                .connecting
                .try_lock()
                .map_err(|_| "正在等待 Chrome 允许连接")?;
            if current(app).is_some() {
                return Err("已连接，请先断开再切换浏览器".into());
            }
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
            let client = tokio::time::timeout(
                Duration::from_secs(60),
                CdpClient::connect_attached(&endpoint),
            )
            .await
            .map_err(|_| "等待 Chrome 授权超时，请手动重新连接")?
            .map_err(|e| format!("连接失败（{e}）。{INSTRUCTIONS}"))?;
            *state.client.lock().unwrap() = Some(client);
        }
        _ => return Err("未知 CDP 操作".into()),
    }
    Ok(json!({"connected": current(app).is_some()}))
}

/// Match the extension's CSS-to-screen projection. engine.rs additionally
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

/// Page events are scoped to an attached tab. Never grant upload access to
/// the suggested filename or change the browser's global download policy.
pub(super) fn record_download(
    items: &mut std::collections::VecDeque<Value>,
    method: &str,
    params: &Value,
) {
    let Some(id) = params["guid"].as_str().filter(|s| !s.is_empty()) else {
        return;
    };
    if method == "Page.downloadWillBegin" {
        items.push_back(json!({
            "id": id, "url": params["url"].as_str().unwrap_or_default().chars().take(4096).collect::<String>(),
            "suggestedFilename": params["suggestedFilename"], "state": "in_progress",
            "startedAtMs": chrono::Utc::now().timestamp_millis()
        }));
        if items.len() > 100 {
            items.pop_front();
        }
    } else if let Some(item) = items.iter_mut().rev().find(|d| d["id"] == id) {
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
        let result =
            CdpClient::connect_attached(&format!("ws://{addr}/devtools/browser/test-nonce")).await;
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
