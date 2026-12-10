//! Shared browser protocol types, URL/upload guards, and CDP key mapping.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub(crate) const PAGE_RUNTIME: &str = include_str!("page_runtime.js");

/// Deterministic 24-hex SHA-256 fingerprint of `page_runtime.js` used for both WS cache
/// negotiation and isolated-world hot-upgrade detection (replaces static `v === 8`).
pub(crate) fn runtime_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(PAGE_RUNTIME.as_bytes());
        digest.iter().take(12).map(|b| format!("{b:02x}")).collect()
    })
}

/// `page_runtime.js` stamped with its live `runtime_hash()` so any edit automatically
/// invalidates stale isolated worlds on already-attached tabs.
pub(crate) fn stamped_page_runtime() -> &'static str {
    static STAMPED: OnceLock<String> = OnceLock::new();
    STAMPED.get_or_init(|| PAGE_RUNTIME.replace("__NOVA_RUNTIME_HASH__", runtime_hash()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TabInfo {
    pub tag: String,
    pub title: String,
    pub url: String,
    pub active: bool,
    #[serde(default)]
    pub incognito: bool,
    #[serde(default)]
    pub loading: bool,
    #[serde(default = "default_true")]
    pub controllable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener_tag: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewOptions {
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub max_items: Option<u32>,
    #[serde(default)]
    pub max_text_chars: Option<u32>,
    #[serde(default = "default_true")]
    pub screenshot: bool,
    /// When true, the backend observes DOM first and only captures a screenshot if a visual
    /// trigger fires (first frame, URL/overlay change, canvas, low DOM coverage, authGate, error).
    #[serde(default)]
    pub screenshot_auto: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_url: Option<String>,
    #[serde(default)]
    pub prev_overlay: bool,
    #[serde(default)]
    pub has_prev_shot: bool,
    #[serde(default = "default_true")]
    pub annotate: bool,
    /// Optional crop in CSS coordinates `(x, y, width, height)` or element `id` to zoom.
    #[serde(default)]
    pub zoom_id: Option<u32>,
    #[serde(default)]
    pub zoom_rect: Option<[f64; 4]>,
    /// Zero-focus background mode: never activate/focus window or steal user's active tab.
    #[serde(default)]
    pub background: bool,
    /// Explicit window focus alignment for cross-stack Jianlai screen coordinate projection.
    #[serde(default)]
    pub focus_window: bool,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            scope: None,
            query: None,
            max_items: None,
            max_text_chars: None,
            screenshot: true,
            screenshot_auto: false,
            prev_url: None,
            prev_overlay: false,
            has_prev_shot: false,
            annotate: true,
            zoom_id: None,
            zoom_rect: None,
            background: false,
            focus_window: false,
        }
    }
}

/// Late-bound semantic/CSS locator resolved live mid-batch (e.g. for menus/modals opened by a prior step).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StepTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
}

/// Raw result returned by either Headless Direct CDP or Real Chrome Extension WebSocket.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawView {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub ready_state: String,
    /// `[cssWidth, cssHeight, devicePixelRatio]`
    pub viewport: [f64; 3],
    /// Physical OS screen rectangle `[screenX, screenY, physWidth, physHeight, dpr]` of the CSS viewport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_screen_rect: Option<[f64; 5]>,
    /// `[scrollX, scrollY, scrollWidth, scrollHeight]`
    #[serde(default)]
    pub scroll: [f64; 4],
    #[serde(default)]
    pub scroll_info: Option<Value>,
    #[serde(default)]
    pub cursor: Option<[f64; 2]>,
    #[serde(default)]
    pub focused: Option<Value>,
    #[serde(default)]
    pub overlay: Option<Value>,
    #[serde(default)]
    pub items: Vec<Value>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub observe_ms: u64,
    #[serde(default)]
    pub screenshot_b64: Option<String>,
    /// Raw JPEG bytes delivered over binary WS frames (skips base64 encode/decode & JSON string clones).
    #[serde(skip)]
    pub screenshot_bytes: Option<Vec<u8>>,
    #[serde(default)]
    pub screenshot_error: Option<String>,
    /// If zoom_id/zoom_rect was requested and still needs Rust-side crop, CSS rect `[x, y, w, h]`.
    #[serde(default)]
    pub zoom_css: Option<[f64; 4]>,
    /// Present when GPU `clip.scale` already captured an optical crop `[x, y, w, h]` directly.
    #[serde(default)]
    pub zoom_clipped: Option<[f64; 4]>,
    /// Present when pinch-zoom (`visualViewport.scale > 1`) shifts/scales the captured CSS viewport.
    #[serde(default)]
    pub visual_viewport: Option<[f64; 4]>,
    /// Present when a native JS dialog (`alert`/`confirm`/`prompt`/`beforeunload`) is blocking the page.
    #[serde(default)]
    pub dialog: Option<Value>,
    /// Present when CDP intercepted a native file chooser dialog (`Page.fileChooserOpened`).
    #[serde(default)]
    pub file_chooser: Option<Value>,
    /// Read-only detection of login/CAPTCHA/2FA gates so models hand off gracefully instead of looping.
    #[serde(default)]
    pub auth_gate: Option<Value>,
    /// SPA loading / active XHR / skeleton indicator.
    #[serde(default)]
    pub loading_hint: Option<Value>,
    /// Virtual scroll table / grid metadata when detected.
    #[serde(default)]
    pub virtual_grid: Option<Value>,
    /// Embedded PDF viewer detection metadata.
    #[serde(default)]
    pub pdf_info: Option<Value>,
    /// Observable sub-frames (`[{frameId, url, title}]`) usable by `browser_eval(frameId=...)`.
    #[serde(default)]
    pub frames: Vec<Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawActResult {
    pub ok: bool,
    #[serde(default)]
    pub completed: usize,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub opened_tabs: Vec<TabInfo>,
    #[serde(default)]
    pub view: Option<RawView>,
    #[serde(default)]
    pub action_ms: u64,
    #[serde(default)]
    pub dialog: Option<Value>,
    #[serde(default)]
    pub file_chooser: Option<Value>,
    #[serde(default)]
    pub recent_errors: Option<Value>,
    /// Inline `expect` assertion summary (`Some(true)` all passed, `Some(false)` failed).
    #[serde(default)]
    pub verified: Option<bool>,
    #[serde(default)]
    pub expect_results: Vec<Value>,
    /// Result payload from `collect_list` step(s).
    #[serde(default)]
    pub collected: Option<Value>,
    /// Deterministic in-page captured clipboard payload (`{ text, bytes }`) from Ctrl+C/Cmd+C/Ctrl+X.
    #[serde(default)]
    pub clipboard: Option<Value>,
    /// True when post-action settle timed out (~1.2s) because a native OS modal (`window.print()`, etc.) froze Blink.
    #[serde(default)]
    pub renderer_frozen: bool,
    /// Optional status from `op="dismiss"` (`Some(false)` when no safe inert blank point existed or overlay remained open).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed: Option<bool>,
    /// Per-action factual receipts (`preparation` / `targetInput` / `evidence`), mirroring Jianlai.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_receipts: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Step {
    Click {
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        clicks: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    Type {
        text: String,
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        clear: Option<bool>,
        #[serde(default)]
        submit: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    Hover {
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    Drag {
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        x1: Option<f64>,
        #[serde(default)]
        y1: Option<f64>,
        #[serde(default)]
        x2: Option<f64>,
        #[serde(default)]
        y2: Option<f64>,
        #[serde(default, alias = "toX", rename = "toX")]
        to_x: Option<f64>,
        #[serde(default, alias = "toY", rename = "toY")]
        to_y: Option<f64>,
        #[serde(default, alias = "fromId", rename = "fromId")]
        from_id: Option<u32>,
        #[serde(default, alias = "toId", rename = "toId")]
        to_id: Option<u32>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default, alias = "durationMs", rename = "durationMs")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    Scroll {
        #[serde(default)]
        dy: i32,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        axis: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    Press {
        key: String,
    },
    Wait {
        ms: u64,
    },
    WaitUntil {
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default, alias = "goneText", rename = "goneText")]
        gone_text: Option<String>,
        #[serde(default, alias = "urlContains", rename = "urlContains")]
        url_contains: Option<String>,
        #[serde(default, alias = "networkIdle", rename = "networkIdle")]
        network_idle: Option<bool>,
        #[serde(default, alias = "timeoutMs", rename = "timeoutMs")]
        timeout_ms: Option<u64>,
    },
    Expect {
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default, alias = "goneText", rename = "goneText")]
        gone_text: Option<String>,
        #[serde(default, alias = "urlContains", rename = "urlContains")]
        url_contains: Option<String>,
        #[serde(default)]
        id: Option<u32>,
        #[serde(default)]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
    },
    CollectList {
        #[serde(default, alias = "containerSelector", rename = "containerSelector")]
        container_selector: Option<String>,
        #[serde(default, alias = "itemSelector", rename = "itemSelector")]
        item_selector: Option<String>,
        #[serde(default)]
        id: Option<u32>,
        #[serde(default, alias = "maxItems", rename = "maxItems")]
        max_items: Option<u32>,
        #[serde(default, alias = "maxScrolls", rename = "maxScrolls")]
        max_scrolls: Option<u32>,
        #[serde(default, alias = "scrollStep", rename = "scrollStep")]
        scroll_step: Option<i32>,
    },
    Upload {
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        id: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<StepTarget>,
        files: Vec<String>,
    },
    Dialog {
        #[serde(default)]
        accept: Option<bool>,
        #[serde(default, alias = "promptText", rename = "promptText")]
        prompt_text: Option<String>,
    },
    Dismiss,
}

pub(crate) fn normalized_url(raw: &str) -> Result<tauri::Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("请输入网址".into());
    }
    let value = if raw.contains("://") {
        raw.to_string()
    } else if raw.starts_with("localhost")
        || raw.starts_with("127.0.0.1")
        || raw.starts_with("[::1]")
    {
        format!("http://{raw}")
    } else {
        format!("https://{raw}")
    };
    let url = tauri::Url::parse(&value).map_err(|_| "网址无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("仅支持不含凭据的 HTTP(S) 网址".into());
    }
    Ok(url)
}

pub(crate) fn upload_files(root: &Path, files: &[String]) -> Result<Vec<String>, String> {
    upload_files_with_allowlist(root, files, &[], &[])
}

/// Validates upload file paths strictly against:
/// 1) `<cwd>` (`root`),
/// 2) explicitly allowlisted session directories (e.g. `<config_dir>/headless-downloads`),
/// 3) exact canonical file paths downloaded during this session (never broad `~/Downloads`).
pub(crate) fn upload_files_with_allowlist(
    root: &Path,
    files: &[String],
    extra_dirs: &[PathBuf],
    extra_files: &[PathBuf],
) -> Result<Vec<String>, String> {
    if files.is_empty() || files.len() > 16 {
        return Err("upload 需要 1–16 个文件".into());
    }
    let root = dunce::canonicalize(root).map_err(|e| format!("上传目录不可用：{e}"))?;
    let canon_dirs: Vec<PathBuf> = extra_dirs
        .iter()
        .filter_map(|d| dunce::canonicalize(d).ok())
        .filter(|d| d.is_dir())
        .collect();
    let canon_files: Vec<PathBuf> = extra_files
        .iter()
        .filter_map(|f| dunce::canonicalize(f).ok())
        .filter(|f| f.is_file())
        .collect();
    files
        .iter()
        .map(|file| {
            let trimmed = file.trim();
            if trimmed.is_empty() {
                return Err("上传路径不能为空".into());
            }
            let candidate = Path::new(trimmed);
            let joined = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                root.join(candidate)
            };
            let path = dunce::canonicalize(&joined)
                .map_err(|e| format!("上传文件不可用：{e}"))?;
            let allowed = path.is_file()
                && (path.starts_with(&root)
                    || canon_dirs.iter().any(|d| path.starts_with(d))
                    || canon_files.iter().any(|f| *f == path));
            if !allowed {
                return Err("只能上传当前工作目录、无头下载目录或本会话已下载的普通文件".into());
            }
            std::fs::File::open(&path).map_err(|e| format!("上传文件不可读：{e}"))?;
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| "上传路径必须为有效 Unicode".into())
        })
        .collect()
}

/// `"Ctrl+Shift+ArrowDown"`, `"/"`, `"Ctrl++"` -> `(key, DOM code, virtualKeyCode, CDP modifiers, editing command)`.
pub(crate) fn key_spec(name: &str) -> Option<(String, String, i32, i32, Option<&'static str>)> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Preserve trailing '+' for combinations like "Ctrl++" or literal "+"
    let (mod_parts, base): (Vec<&str>, &str) = if trimmed == "+" {
        (Vec::new(), "+")
    } else if let Some(prefix) = trimmed.strip_suffix("++") {
        (prefix.split('+').collect(), "+")
    } else {
        let mut parts: Vec<&str> = trimmed.split('+').collect();
        let last = parts.pop()?.trim();
        (parts, last)
    };
    let mut modifiers = 0;
    for m in mod_parts {
        modifiers |= match m.trim() {
            "Alt" | "Option" => 1,
            "Control" | "Ctrl" => 2,
            "Meta" | "Cmd" | "Command" => 4,
            "Shift" => 8,
            _ => return None,
        };
    }
    let named = |k: &str, vk| Some((k.to_string(), k.to_string(), vk));
    let (key, code, vk) = match base {
        "Enter" | "Return" => named("Enter", 13),
        "Tab" => named("Tab", 9),
        "Escape" | "Esc" => named("Escape", 27),
        "Backspace" => named("Backspace", 8),
        "Delete" | "Del" => named("Delete", 46),
        "Home" => named("Home", 36),
        "End" => named("End", 35),
        "PageUp" => named("PageUp", 33),
        "PageDown" => named("PageDown", 34),
        "ArrowLeft" | "Left" => named("ArrowLeft", 37),
        "ArrowUp" | "Up" => named("ArrowUp", 38),
        "ArrowRight" | "Right" => named("ArrowRight", 39),
        "ArrowDown" | "Down" => named("ArrowDown", 40),
        "Space" | " " => Some((" ".into(), "Space".into(), 32)),
        f if f.len() <= 3 && f.starts_with('F') => {
            let n: i32 = f[1..].parse().ok().filter(|n| (1..=12).contains(n))?;
            named(f, 111 + n)
        }
        c if c.len() == 1 && c.as_bytes()[0].is_ascii_alphanumeric() => {
            let b = c.as_bytes()[0];
            let upper = c.to_ascii_uppercase();
            let key = if modifiers & 8 != 0 {
                upper.clone()
            } else if modifiers & 7 != 0 {
                c.to_ascii_lowercase()
            } else {
                c.to_string()
            };
            let code = if b.is_ascii_digit() {
                format!("Digit{upper}")
            } else {
                format!("Key{upper}")
            };
            Some((key, code, upper.as_bytes()[0] as i32))
        }
        c if c.len() == 1 => {
            let (code, vk, implicit_shift) = match c.as_bytes()[0] {
                b'-' => ("Minus", 189, false),
                b'_' => ("Minus", 189, true),
                b'=' => ("Equal", 187, false),
                b'+' => ("Equal", 187, true),
                b'[' => ("BracketLeft", 219, false),
                b'{' => ("BracketLeft", 219, true),
                b']' => ("BracketRight", 221, false),
                b'}' => ("BracketRight", 221, true),
                b'\\' => ("Backslash", 220, false),
                b'|' => ("Backslash", 220, true),
                b';' => ("Semicolon", 186, false),
                b':' => ("Semicolon", 186, true),
                b'\'' => ("Quote", 222, false),
                b'"' => ("Quote", 222, true),
                b',' => ("Comma", 188, false),
                b'<' => ("Comma", 188, true),
                b'.' => ("Period", 190, false),
                b'>' => ("Period", 190, true),
                b'/' => ("Slash", 191, false),
                b'?' => ("Slash", 191, true),
                b'`' => ("Backquote", 192, false),
                b'~' => ("Backquote", 192, true),
                b'!' => ("Digit1", 49, true),
                b'@' => ("Digit2", 50, true),
                b'#' => ("Digit3", 51, true),
                b'$' => ("Digit4", 52, true),
                b'%' => ("Digit5", 53, true),
                b'^' => ("Digit6", 54, true),
                b'&' => ("Digit7", 55, true),
                b'*' => ("Digit8", 56, true),
                b'(' => ("Digit9", 57, true),
                b')' => ("Digit0", 48, true),
                _ => return None,
            };
            if implicit_shift {
                modifiers |= 8;
            }
            Some((c.to_string(), code.to_string(), vk))
        }
        _ => None,
    }?;
    // CDP synthetic key events need explicit editing commands for clipboard, selectAll, and undo/redo.
    let command = if modifiers == 2 || modifiers == 4 {
        match vk {
            65 => Some("selectAll"),
            67 => Some("copy"),
            88 => Some("cut"),
            86 => Some("paste"),
            90 => Some("undo"),
            89 => Some("redo"),
            _ => None,
        }
    } else if (modifiers == (2 | 8) || modifiers == (4 | 8)) && vk == 90 {
        Some("redo")
    } else {
        None
    };
    Some((key, code, vk, modifiers, command))
}

/// Computes the `kChar` `text` payload needed by Chromium `Input.dispatchKeyEvent` (`keyDown`)
/// so `Enter` activates focused `<a href>` / inserts `<textarea>` newlines and single printable
/// keys generate native `keypress`/`char` events (omitted when Alt/Ctrl/Meta shortcut modifiers are held).
pub(crate) fn key_char_text(key: &str, vk: i32, modifiers: i32) -> Option<String> {
    if (modifiers & 7) != 0 {
        return None;
    }
    if vk == 13 {
        return Some("\r".to_string());
    }
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        if (0x20..=0x7E).contains(&b) {
            return Some(key.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_specs_cover_shortcuts_and_editing_commands() {
        assert_eq!(key_spec("Ctrl+A").unwrap().4, Some("selectAll"));
        assert_eq!(key_spec("Ctrl+C").unwrap().4, Some("copy"));
        assert_eq!(key_spec("Cmd+V").unwrap().4, Some("paste"));
        assert_eq!(key_spec("Ctrl+Z").unwrap().4, Some("undo"));
        assert_eq!(key_spec("Cmd+Shift+Z").unwrap().4, Some("redo"));
        assert_eq!(key_spec("Ctrl+Y").unwrap().4, Some("redo"));
        let enter = key_spec("Enter").unwrap();
        assert_eq!(enter.2, 13);
        assert_eq!(key_char_text(&enter.0, enter.2, enter.3).as_deref(), Some("\r"));
        let shift_enter = key_spec("Shift+Enter").unwrap();
        assert_eq!(key_char_text(&shift_enter.0, shift_enter.2, shift_enter.3).as_deref(), Some("\r"));
        let ctrl_enter = key_spec("Ctrl+Enter").unwrap();
        assert!(key_char_text(&ctrl_enter.0, ctrl_enter.2, ctrl_enter.3).is_none());
        let ch_a = key_spec("a").unwrap();
        assert_eq!(key_char_text(&ch_a.0, ch_a.2, ch_a.3).as_deref(), Some("a"));
        assert_eq!(key_spec("Shift+ArrowDown").unwrap().3, 8);
        assert_eq!(ch_a.1, "KeyA");
        assert_eq!(key_spec("/").unwrap().1, "Slash");
        assert_eq!(key_spec("?").unwrap().3, 8);
        assert_eq!(key_spec("Ctrl+/").unwrap().2, 191);
        assert_eq!(key_spec("Ctrl++").unwrap().1, "Equal");
        assert!(key_spec("NotARealKey").is_none());
    }

    #[test]
    fn normalized_url_blocks_unsafe_schemes() {
        assert_eq!(normalized_url("localhost:5173").unwrap().scheme(), "http");
        assert_eq!(normalized_url("example.com").unwrap().scheme(), "https");
        assert!(normalized_url("file:///C:/a").is_err());
        assert!(normalized_url("javascript:alert(1)").is_err());
        assert!(normalized_url("https://u:p@example.com").is_err());
    }

    #[test]
    fn upload_allowlist_permits_cwd_headless_downloads_and_exact_downloaded_file_only() {
        let cwd = tempfile::tempdir().unwrap();
        let dl_dir = tempfile::tempdir().unwrap();
        let user_dl = tempfile::tempdir().unwrap();
        let cwd_file = cwd.path().join("a.txt");
        let headless_file = dl_dir.path().join("report.pdf");
        let exact_dl_file = user_dl.path().join("invoice.csv");
        let other_dl_file = user_dl.path().join("secret.key");
        std::fs::write(&cwd_file, b"cwd").unwrap();
        std::fs::write(&headless_file, b"pdf").unwrap();
        std::fs::write(&exact_dl_file, b"csv").unwrap();
        std::fs::write(&other_dl_file, b"secret").unwrap();

        let ok = upload_files_with_allowlist(
            cwd.path(),
            &[
                "a.txt".into(),
                headless_file.to_string_lossy().into_owned(),
                exact_dl_file.to_string_lossy().into_owned(),
            ],
            &[dl_dir.path().to_path_buf()],
            &[exact_dl_file.clone()],
        );
        assert_eq!(ok.unwrap().len(), 3);

        // Unrelated sibling file in user_dl must still be refused!
        let denied = upload_files_with_allowlist(
            cwd.path(),
            &[other_dl_file.to_string_lossy().into_owned()],
            &[dl_dir.path().to_path_buf()],
            &[exact_dl_file],
        );
        assert!(denied.is_err(), "sibling file outside exact downloaded allowlist must be rejected");
    }

    #[test]
    fn stamped_page_runtime_injects_sha256_hash_marker() {
        let hash = runtime_hash();
        assert_eq!(hash.len(), 24);
        let stamped = stamped_page_runtime();
        assert!(stamped.contains(hash));
        assert!(!stamped.contains("__NOVA_RUNTIME_HASH__"));
    }
}
