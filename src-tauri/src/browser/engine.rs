//! Unified pointer-driven browser engine shared by Headless Chrome (direct CDP WS)
//! and Real Chrome (user-authorized CDP or extension persistent WS).
use crate::browser::{
    annotate::{
        process_screenshot_bytes_with_guard_cursors, process_screenshot_with_guard_cursors,
        ShotMapping, SomBox,
    },
    cdp_attached, cdp_direct, ext_ws,
    protocol::{
        key_spec, normalized_url, upload_files, upload_files_with_allowlist, RawActResult, RawView,
        Step, TabInfo, ViewOptions,
    },
    tools,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Listener, Manager};

#[cfg(all(test, target_os = "linux"))]
#[path = "cdp_attached_test.rs"]
mod cdp_attached_test;

static APP: OnceLock<AppHandle> = OnceLock::new();
const SNAPSHOT_MAX: usize = 64;
const SNAPSHOT_PER_OWNER_MAX: usize = 8;
const ZOOM_HISTORY_PER_TAB_MAX: usize = 8;
const SNAPSHOT_TTL: Duration = Duration::from_secs(180);
const ACTIVE_TABS_MAX: usize = 256;
const EVAL_SPILL_BYTES: usize = 65_536;
const LIST_SPILL_BYTES: usize = 32_768;
const WAIT_BEFORE_WAIT_UNTIL_HEAD_START_MS: u64 = 250;
const WAIT_UNTIL_DEFAULT_TIMEOUT_MS: u64 = 10_000;
const WAIT_UNTIL_MAX_TIMEOUT_MS: u64 = 60_000;
const WAIT_UNTIL_CONFLICT_PHASE1_CAP_MS: u64 = 600;

/// Detects logically contradictory `text` + `goneText` predicates in `op="wait_until"`
/// (e.g. `text="Loading", goneText="Loading"` or overlapping substrings such as `"Loading"` vs
/// `"Loading..."` where simultaneous `hasText && !hasText` would deadlock for `timeoutMs`),
/// while keeping valid negation pairs like `text="Done", goneText="Not Done"` simultaneous.
pub(crate) fn wait_until_text_conflicts(text: Option<&str>, gone_text: Option<&str>) -> bool {
    let (Some(t), Some(g)) = (text, gone_text) else {
        return false;
    };
    let t_norm = t.trim().to_lowercase();
    let g_norm = g.trim().to_lowercase();
    if t_norm.is_empty() || g_norm.is_empty() {
        return false;
    }
    if t_norm == g_norm || t_norm.contains(&g_norm) {
        return true;
    }
    if let Some(idx) = g_norm.find(&t_norm) {
        let prefix = g_norm[..idx].trim_end();
        let is_negation = matches!(
            prefix,
            "not" | "no" | "non" | "non-" | "un" | "in" | "dis" | "未" | "不" | "无" | "非"
        ) || prefix.ends_with(" not")
            || prefix.ends_with(" no");
        if !is_negation {
            return true;
        }
    }
    false
}

/// Returns the bounded Phase-1 appear-watch budget (`<= min(600ms, timeout_ms / 4)`) when
/// `text` and `gone_text` conflict and must execute as a two-phase sequential wait.
pub(crate) fn wait_until_conflict_phase1_ms(
    text: Option<&str>,
    gone_text: Option<&str>,
    timeout_ms: u64,
) -> Option<u64> {
    wait_until_text_conflicts(text, gone_text)
        .then(|| (timeout_ms / 4).min(WAIT_UNTIL_CONFLICT_PHASE1_CAP_MS))
}

/// Folds blind `Step::Wait { ms }` runs that immediately precede `Step::WaitUntil` into a tiny
/// `<= 250ms` settle head-start and adds the remaining budget into `wait_until.timeout_ms`, so
/// `wait_until` polls immediately and exits as soon as the condition is satisfied instead of
/// burning multi-second blind sleeps first. Idempotent across Rust engine + extension worker.
fn fold_wait_before_wait_until(steps: &mut [Step]) {
    let mut i = 0;
    while i < steps.len() {
        if !matches!(steps[i], Step::Wait { .. }) {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < steps.len() && matches!(steps[i], Step::Wait { .. }) {
            i += 1;
        }
        if i < steps.len() && matches!(steps[i], Step::WaitUntil { .. }) {
            let mut head_budget = WAIT_BEFORE_WAIT_UNTIL_HEAD_START_MS;
            let mut folded_rem: u64 = 0;
            for st in &mut steps[run_start..i] {
                if let Step::Wait { ms } = st {
                    let clamped = (*ms).min(10_000);
                    let keep = clamped.min(head_budget);
                    head_budget = head_budget.saturating_sub(keep);
                    folded_rem = folded_rem.saturating_add(clamped.saturating_sub(keep));
                    *ms = keep;
                }
            }
            if folded_rem > 0 {
                if let Step::WaitUntil { timeout_ms, .. } = &mut steps[i] {
                    let base = timeout_ms.unwrap_or(WAIT_UNTIL_DEFAULT_TIMEOUT_MS);
                    *timeout_ms = Some(base.saturating_add(folded_rem).min(WAIT_UNTIL_MAX_TIMEOUT_MS));
                }
            }
        }
    }
}

/// Decides whether an act trajectory should taint the turn's auto-recorded experience trail so
/// errors, `user_intervened`, frozen renderers, failed assertions, or a `dismiss` step that
/// unexpectedly navigated the page away (`urlChanged: true`) never pollute `experienceHint`.
#[allow(clippy::too_many_arguments)]
fn should_taint_auto_trail(
    act_ok: bool,
    has_error: bool,
    status: Option<&str>,
    verified: Option<bool>,
    renderer_frozen: bool,
    steps: &[Step],
    completed: usize,
    url_changed: bool,
) -> bool {
    if !act_ok || has_error || renderer_frozen || verified == Some(false) {
        return true;
    }
    if status == Some("user_intervened") {
        return true;
    }
    if url_changed {
        let executed = &steps[..completed.min(steps.len())];
        if let Some(last_dismiss) = executed.iter().rposition(|s| matches!(s, Step::Dismiss)) {
            let has_post_dismiss_nav = executed[last_dismiss + 1..].iter().any(|s| match s {
                Step::Click { .. } => true,
                Step::Type { submit: Some(true), .. } => true,
                Step::Press { key } => key.eq_ignore_ascii_case("Enter") || key.eq_ignore_ascii_case("Return"),
                _ => false,
            });
            if !has_post_dismiss_nav {
                return true;
            }
        }
    }
    false
}

fn is_chromium_browser_process(summary: &Value) -> bool {
    let exe = summary["exe"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !exe.is_empty() {
        return matches!(
            exe.as_str(),
            "chrome"
                | "msedge"
                | "chromium"
                | "brave"
                | "arc"
                | "vivaldi"
                | "opera"
                | "chrome_beta"
                | "chrome_dev"
                | "chrome_canary"
        );
    }
    let app = summary["app"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    !app.is_empty()
        && !app.contains("nova")
        && ["chrome", "edge", "chromium", "brave", "arc", "vivaldi", "opera"]
            .iter()
            .any(|kw| app.contains(kw))
}

fn is_native_os_dialog(summary: &Value) -> bool {
    let class = summary["class"].as_str().unwrap_or_default().trim();
    if class == "#32770"
        || class.eq_ignore_ascii_case("Credential Dialog Xaml Host")
        || class.eq_ignore_ascii_case("Shell_Dialog")
        || class.eq_ignore_ascii_case("NUIDialog")
    {
        return true;
    }
    let exe = summary["exe"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(exe.as_str(), "credentialuibroker" | "consent")
}

fn is_chrome_browser_window(summary: &Value) -> bool {
    is_chromium_browser_process(summary) && !is_native_os_dialog(summary)
}

fn desktop_observation(window: &Value, id: u64) -> Value {
    if let Some(pid) = window["pid"].as_u64().filter(|&v| v > 0 && id > 0) {
        json!({"tool": "get_window_state", "arguments": {"pid": pid, "window_id": id}})
    } else {
        json!({"tool": "list_windows", "arguments": {}})
    }
}

fn detect_chrome_handoff(
    before: Option<&Value>,
    after: Option<&Value>,
    self_pid: u32,
) -> Option<Value> {
    let after = after?;
    let after_hwnd = after["hwnd"].as_u64().filter(|&id| id > 0)?;
    let after_pid = after["pid"].as_u64().unwrap_or(0) as u32;
    if self_pid != 0 && after_pid == self_pid {
        return None;
    }
    if is_chrome_browser_window(after) {
        return None;
    }
    let before_hwnd = before.and_then(|b| b["hwnd"].as_u64()).filter(|&id| id > 0);
    let after_is_dialog = is_native_os_dialog(after);
    // Allow same-HWND handoff when foreground is ALREADY an active Chromium native OS dialog (#32770 Print/Save/Open, C-01)!
    if before_hwnd == Some(after_hwnd) && !(after_is_dialog && is_chromium_browser_process(after)) {
        return None;
    }
    let before_is_chrome = before.is_some_and(is_chrome_browser_window);
    let before_is_self = self_pid != 0
        && before.is_some_and(|b| b["pid"].as_u64().unwrap_or(0) as u32 == self_pid);
    // Only emit handoff when foreground genuinely transitioned away from Chrome (or from Nova via Chrome)
    // or into a Chromium-owned native OS dialog (e.g. #32770 Open/Save/Print).
    if !before_is_chrome && !before_is_self && !(after_is_dialog && is_chromium_browser_process(after))
    {
        return None;
    }

    let app = after["app"].as_str().unwrap_or_default();
    let class = after["class"].as_str().unwrap_or_default();
    let title = after["title"].as_str().unwrap_or_default();
    let reason = if class == "#32770" {
        "动作后弹出系统原生对话框（文件/保存/打印/确认框），浏览器 DOM 无法直接操作，请切用剑来接管".to_string()
    } else if after_is_dialog {
        "动作后弹出系统身份认证/安全对话框，请切用剑来查看并按需交由用户处理".to_string()
    } else {
        let label = if !title.trim().is_empty() { title } else { app };
        format!("动作后前台已从浏览器切换至外部桌面窗口「{label}」（{app}），请切用剑来接管")
    };
    Some(json!({
        "target": "jianlai",
        "reason": reason,
        "windowId": after_hwnd,
        "app": app,
        "class": class,
        "title": title,
        "suggestedCall": desktop_observation(after, after_hwnd)
    }))
}

fn extract_browser_pid(fg: Option<&Value>) -> Option<u32> {
    let summary = fg?;
    if !is_chromium_browser_process(summary) {
        return None;
    }
    summary["pid"]
        .as_u64()
        .filter(|&p| p > 0)
        .and_then(|p| u32::try_from(p).ok())
}

/// Calibrates extension-estimated `viewportScreenRect` (`[sx, sy, pw, ph, dpr]`) against `<0.2ms`
/// Win32 Per-Monitor DPI v2 `Chrome_RenderWidgetHostHWND` bounds `[sx, sy, pw, ph, dpi]`.
/// Eliminates secondary-monitor `window.screenX` DPI virtualization and custom bookmark-bar/chrome
/// height skew while preserving `ext_vsr` if docked DevTools alters outer client dimensions.
fn calibrate_viewport_screen_rect(
    ext_vsr: Option<[f64; 5]>,
    viewport: [f64; 3],
    win32_rect: Option<[i32; 5]>,
) -> Option<[f64; 5]> {
    let Some([sx, sy, pw, ph, dpi]) = win32_rect else {
        return ext_vsr;
    };
    if pw <= 0 || ph <= 0 {
        return ext_vsr;
    }
    let css_w = viewport[0].max(1.0);
    let css_h = viewport[1].max(1.0);
    let os_scale = (dpi.max(1) as f64) / 96.0;
    let ref_dpr = if viewport[2].is_finite() && viewport[2] > 0.0 {
        viewport[2]
    } else {
        os_scale
    };
    let exp_pw = css_w * ref_dpr;
    let exp_ph = css_h * ref_dpr;
    if (pw as f64 - exp_pw).abs() <= 64.0 && (ph as f64 - exp_ph).abs() <= 96.0 {
        let calibrated_dpr = ((pw as f64 / css_w) * 10_000.0).round() / 10_000.0;
        let eff_dpr = if calibrated_dpr > 0.0 {
            calibrated_dpr
        } else {
            ref_dpr
        };
        return Some([sx as f64, sy as f64, pw as f64, ph as f64, eff_dpr]);
    }
    if ext_vsr.is_none() {
        return Some([
            sx as f64,
            sy as f64,
            exp_pw.min(pw as f64).round(),
            exp_ph.min(ph as f64).round(),
            ref_dpr,
        ]);
    }
    ext_vsr
}

fn enrich_headed_raw_view(
    raw: &mut RawView,
    headless: bool,
    is_background: bool,
    browser_pid_hint: Option<u32>,
) {
    if headless || is_background {
        return;
    }
    let pid = browser_pid_hint.or_else(|| {
        let fg = crate::jianlai::foreground_window_summary();
        extract_browser_pid(fg.as_ref())
    });
    let win32_rect =
        crate::jianlai::browser_render_widget_screen_rect(pid, Some(raw.title.as_str()));
    raw.viewport_screen_rect =
        calibrate_viewport_screen_rect(raw.viewport_screen_rect, raw.viewport, win32_rect);
}

fn should_scan_native_overlays(
    renderer_frozen: bool,
    act_ok: bool,
    dom_or_visual_changed: bool,
    existing_handoff: bool,
    fg_before: Option<&Value>,
    fg_after: Option<&Value>,
) -> bool {
    if renderer_frozen || !act_ok || !dom_or_visual_changed || existing_handoff {
        return true;
    }
    if let Some(after) = fg_after {
        if is_native_os_dialog(after) {
            return true;
        }
        let b_hwnd = fg_before.and_then(|b| b["hwnd"].as_u64()).filter(|&h| h > 0);
        let a_hwnd = after["hwnd"].as_u64().filter(|&h| h > 0);
        if a_hwnd.is_some() && b_hwnd != a_hwnd {
            return true;
        }
    }
    false
}

/// Enriches an existing `detect_chrome_handoff` with 2–6ms UIA overlay bounds/controls, or promotes
/// a blocking/stalled Chromium native overlay (`file_or_print_dialog`, `security_dialog`, or
/// same-PID `Chrome_WidgetWin_*` `browser_bubble`) into an actionable `jianlai` handoff.
fn enrich_or_promote_overlay_handoff(
    handoff: &mut Option<Value>,
    overlays: &[Value],
    blocking_or_stalled: bool,
    fg_after: Option<&Value>,
) {
    if overlays.is_empty() {
        return;
    }
    if let Some(ref mut h) = handoff {
        let h_wid = h["windowId"].as_u64().unwrap_or(0);
        if let Some(ov) = overlays
            .iter()
            .find(|o| o["windowId"].as_u64() == Some(h_wid))
            .or_else(|| overlays.first())
        {
            if let Some(obj) = h.as_object_mut() {
                if let Some(kind) = ov.get("kind") {
                    obj.entry("kind").or_insert_with(|| kind.clone());
                }
                if let Some(rect) = ov.get("screenRect") {
                    obj.entry("screenRect").or_insert_with(|| rect.clone());
                }
                if let Some(ctrls) = ov.get("controls").filter(|c| c.as_array().is_some_and(|a| !a.is_empty())) {
                    obj.entry("controls").or_insert_with(|| ctrls.clone());
                }
            }
        }
        return;
    }

    let fg_wid = fg_after.and_then(|f| f["hwnd"].as_u64()).unwrap_or(0);
    let candidate = overlays.iter().find(|ov| {
        let kind = ov["kind"].as_str().unwrap_or_default();
        let wid = ov["windowId"].as_u64().unwrap_or(0);
        if wid == 0 {
            return false;
        }
        match kind {
            "file_or_print_dialog" | "security_dialog" => true,
            "browser_bubble" => blocking_or_stalled || (fg_wid != 0 && wid == fg_wid),
            "native_menu" => blocking_or_stalled && fg_wid != 0 && wid == fg_wid,
            _ => false,
        }
    });
    let Some(ov) = candidate else {
        return;
    };
    let wid = ov["windowId"].as_u64().unwrap_or(0);
    let kind = ov["kind"].as_str().unwrap_or("browser_bubble");
    let class = ov["class"].as_str().unwrap_or_default();
    let title = ov["title"].as_str().unwrap_or_default();
    let reason = match kind {
        "file_or_print_dialog" => "检测到系统原生文件/保存/打印对话框，浏览器 DOM 无法直接操作，请切用桌面工具接管",
        "security_dialog" => "检测到系统身份认证/WebAuthn 安全对话框，请切用桌面工具查看并按需交由用户处理",
        "browser_bubble" => "检测到浏览器原生权限/认证/密码气泡弹窗（DOM 不可见），请用 get_window_state 观察对应窗口后按控件处理",
        _ => "检测到浏览器原生弹出菜单接管输入焦点，请切用桌面工具处理",
    };
    let mut h = json!({
        "target": "jianlai",
        "reason": reason,
        "kind": kind,
        "windowId": wid,
        "class": class,
        "title": title,
        "suggestedCall": desktop_observation(ov, wid)
    });
    if let Some(rect) = ov.get("screenRect") {
        h["screenRect"] = rect.clone();
    }
    if let Some(ctrls) = ov.get("controls").filter(|c| c.as_array().is_some_and(|a| !a.is_empty())) {
        h["controls"] = ctrls.clone();
    }
    *handoff = Some(h);
}

async fn scan_native_overlays_async(browser_pid: Option<u32>) -> Vec<Value> {
    tokio::task::spawn_blocking(move || crate::jianlai::scan_browser_native_overlays(browser_pid))
        .await
        .unwrap_or_default()
}

#[derive(Clone)]
struct ActiveTabBinding {
    tag: String,
    headless_epoch: u64,
    last_used: Instant,
}

#[derive(Clone, Debug)]
struct ZoomShotEntry {
    snapshot_id: String,
    image_id: String,
    mapping: ShotMapping,
    captured: Instant,
}

#[derive(Clone, Debug, PartialEq)]
struct ButtonState {
    id: Option<u32>,
    role: String,
    name: String,
    norm_name: String,
    disabled: bool,
    rect: [f64; 4],
    doc_y: f64,
}

struct FormattedView {
    out: Value,
    shot_unchanged: bool,
    enabled_actions: Vec<String>,
}

fn normalize_control_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for part in name.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for ch in part.chars() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn normalize_button_role(role: &str) -> String {
    let low = role.trim().to_ascii_lowercase();
    if low == "submit" {
        "button".to_string()
    } else {
        low
    }
}

fn same_origin_pathname_and_query(prev_url: &str, curr_url: &str) -> bool {
    if prev_url.is_empty() || curr_url.is_empty() {
        return false;
    }
    if let (Ok(a), Ok(b)) = (tauri::Url::parse(prev_url), tauri::Url::parse(curr_url)) {
        return a.origin().ascii_serialization() == b.origin().ascii_serialization()
            && a.path() == b.path()
            && a.query() == b.query();
    }
    fn strip_hash(u: &str) -> &str {
        u.split('#').next().unwrap_or(u)
    }
    strip_hash(prev_url) == strip_hash(curr_url)
}

fn parse_rect4(val: &Value) -> Option<[f64; 4]> {
    let arr = val.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    Some([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

fn extract_button_states(items: &[Value], scroll_y: f64) -> Vec<ButtonState> {
    let mut buttons = Vec::new();
    let mut seen_ids: HashSet<u32> = HashSet::new();
    for it in items {
        let role = normalize_button_role(it["role"].as_str().unwrap_or_default());
        if role != "button" {
            continue;
        }
        let id = it["id"].as_u64().and_then(|n| u32::try_from(n).ok());
        if id.is_some_and(|i| seen_ids.contains(&i)) {
            continue;
        }
        let Some(rect) = parse_rect4(&it["rect"]) else {
            continue;
        };
        let name = it["name"].as_str().unwrap_or_default().to_string();
        let norm_name = normalize_control_name(&name);
        let doc_y = rect[1] + scroll_y;
        let dup = buttons.iter().any(|b: &ButtonState| {
            b.role == role
                && b.norm_name == norm_name
                && (b.rect[0] - rect[0]).abs() <= 4.0
                && (b.doc_y - doc_y).abs() <= 4.0
        });
        if dup {
            continue;
        }
        if let Some(id_val) = id {
            seen_ids.insert(id_val);
        }
        buttons.push(ButtonState {
            id,
            role,
            name,
            norm_name,
            disabled: it["disabled"].as_bool().unwrap_or(false),
            rect,
            doc_y,
        });
    }
    buttons
}

fn same_button_identity(a: &ButtonState, b: &ButtonState) -> bool {
    if a.id.is_some() && a.id == b.id {
        return true;
    }
    if a.role != b.role {
        return false;
    }
    if !a.norm_name.is_empty() && !b.norm_name.is_empty() {
        return a.norm_name == b.norm_name
            && (a.rect[0] - b.rect[0]).abs() <= 64.0
            && (a.doc_y - b.doc_y).abs() <= 64.0;
    }
    if a.norm_name.is_empty() && b.norm_name.is_empty() {
        return (a.rect[0] - b.rect[0]).abs() <= 16.0
            && (a.doc_y - b.doc_y).abs() <= 16.0
            && (a.rect[2] - b.rect[2]).abs() <= 12.0
            && (a.rect[3] - b.rect[3]).abs() <= 12.0;
    }
    false
}

/// Factual, zero-wordlist `disabled: true -> false` button transitions on the same URL (`origin+pathname+query`).
fn collect_enabled_actions(
    prev_url: &str,
    prev_buttons: &[ButtonState],
    curr_url: &str,
    curr_buttons: &[ButtonState],
) -> Vec<String> {
    if !same_origin_pathname_and_query(prev_url, curr_url) {
        return Vec::new();
    }
    let mut enabled = Vec::new();
    let mut matched_prev: HashSet<usize> = HashSet::new();
    for curr in curr_buttons.iter().filter(|b| !b.disabled) {
        let Some((p_idx, _)) = prev_buttons
            .iter()
            .enumerate()
            .find(|(idx, p)| p.disabled && !matched_prev.contains(idx) && same_button_identity(p, curr))
        else {
            continue;
        };
        matched_prev.insert(p_idx);
        let label = match curr.id {
            Some(id) => format!("[{id}] {} {} (was disabled)", curr.role, json!(curr.name)),
            None => format!("{} {} (was disabled)", curr.role, json!(curr.name)),
        };
        enabled.push(label);
    }
    enabled
}

fn build_overlay_hint(ov: &Value) -> Option<String> {
    if ov["kind"].as_str() == Some("tooltip") || ov["hasConfirm"] != false {
        return None;
    }
    if let Some(pt) = ov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
        Some(format!("无确认弹层：选完用 op=\"dismiss\" 或点 @({},{}) 收起", pt[0], pt[1]))
    } else {
        Some("无确认弹层：选完用 op=\"dismiss\" 收起".to_string())
    }
}

#[derive(Clone)]
struct TabSnapshot {
    owner_key: String,
    id: String,
    url: String,
    captured: Instant,
    last_used: Instant,
    viewport: [f64; 3],
    scroll: [f64; 4],
    cursor: Option<[f64; 2]>,
    overlay_open: bool,
    overlay_sig: Option<(String, [i32; 4])>,
    item_sig: u64,
    text_sig: u64,
    compact_turns: u8,
    /// Full-viewport parent coordinate mapping (preserved across zoom crops and `screenshot: false`
    /// whenever viewport width/height stay unchanged).
    mapping: Option<ShotMapping>,
    mapping_snapshot_id: Option<String>,
    mapping_image_id: Option<String>,
    /// True when this snapshot entry was produced by a `zoom` call (default coordinates still use `mapping`).
    is_zoomed: bool,
    /// Bounded per-tab zoom crop history (newest-first, TTL `SNAPSHOT_TTL`), used ONLY when the
    /// caller explicitly passes a zoomed `snapshotId` or `imageId`.
    zoom_history: Vec<ZoomShotEntry>,
    items: Vec<Value>,
    item_lines: Vec<(u32, String)>,
    /// Observed interactive button states from `items` for factual `delta.enabledActions` diffs.
    buttons: Vec<ButtonState>,
    delivered: Option<crate::visual_guard::Delivered>,
}

pub(crate) struct EngineState {
    started_ms: i64,
    /// Fine-grained per-`(mode, tab)` async mutexes replacing global serialization.
    tab_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `"{owner}:{root}" -> active tab binding (with headless epoch + LRU timestamp)`
    active_tabs: Mutex<HashMap<String, ActiveTabBinding>>,
    /// `"{owner}:{root}:{tag}" -> latest TabSnapshot` (true LRU <= 64, <= 8 per owner, TTL 180s)
    snapshots: Mutex<HashMap<String, TabSnapshot>>,
    /// Per-thread handoff target (`thread_id -> real Chrome tabTag "C..."`) recorded when the user
    /// clicks "切到有头" in the headless preview panel so the next `browser_*` call automatically
    /// controls the newly opened Real Chrome tab.
    thread_handoffs: Mutex<HashMap<String, String>>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            started_ms: chrono::Utc::now().timestamp_millis(),
            tab_locks: Mutex::new(HashMap::new()),
            active_tabs: Mutex::new(HashMap::new()),
            snapshots: Mutex::new(HashMap::new()),
            thread_handoffs: Mutex::new(HashMap::new()),
        }
    }
}

impl EngineState {
    fn lock_for(&self, mode: &str, tab_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let key = format!("{mode}:{tab_key}");
        let mut locks = self.tab_locks.lock().unwrap();
        if locks.len() > 256 {
            locks.retain(|_, v| Arc::strong_count(v) > 1);
        }
        locks
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// True-LRU read: updates `last_used` so frequently read snapshots stay warm.
    fn get_snapshot(&self, key: &str) -> Option<TabSnapshot> {
        let mut snaps = self.snapshots.lock().unwrap();
        let expired = snaps.get(key).is_some_and(|s| s.captured.elapsed() > SNAPSHOT_TTL);
        if expired {
            snaps.remove(key);
            return None;
        }
        let snap = snaps.get_mut(key)?;
        snap.last_used = Instant::now();
        Some(snap.clone())
    }

    fn insert_snapshot(&self, key: String, snap: TabSnapshot) {
        let owner_key = snap.owner_key.clone();
        let mut snaps = self.snapshots.lock().unwrap();
        snaps.insert(key, snap);
        snaps.retain(|_, v| v.captured.elapsed() <= SNAPSHOT_TTL);
        // Per-owner quota prevents one chat/subagent from starving all others.
        loop {
            let owner_count = snaps.values().filter(|v| v.owner_key == owner_key).count();
            if owner_count <= SNAPSHOT_PER_OWNER_MAX {
                break;
            }
            let oldest_owner = snaps
                .iter()
                .filter(|(_, v)| v.owner_key == owner_key)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest_owner {
                snaps.remove(&k);
            } else {
                break;
            }
        }
        // Global true-LRU eviction by `last_used`
        while snaps.len() > SNAPSHOT_MAX {
            let oldest = snaps
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                snaps.remove(&k);
            } else {
                break;
            }
        }
    }

    fn migrate_snapshot(&self, old_key: &str, new_key: &str) {
        if old_key == new_key {
            return;
        }
        let mut snaps = self.snapshots.lock().unwrap();
        if let Some(snap) = snaps.remove(old_key) {
            snaps.entry(new_key.to_string()).or_insert(snap);
        }
    }
}

fn key_matches_thread(key: &str, thread_id: &str) -> bool {
    key == thread_id
        || key.starts_with(&format!("ui:{thread_id}:"))
        || key.starts_with(&format!("{thread_id}:"))
}

fn key_matches_root_prefix(key: &str, root: &str) -> bool {
    if root.is_empty() {
        return false;
    }
    let sep = std::path::MAIN_SEPARATOR;
    key == root
        || key.starts_with(&format!("{root}:"))
        || key.strip_prefix(root).is_some_and(|rest| rest.starts_with(sep))
}

fn key_matches_thread_or_roots(key: &str, thread_id: &str, roots: &[String]) -> bool {
    key_matches_thread(key, thread_id) || roots.iter().any(|r| key_matches_root_prefix(key, r))
}

pub(crate) fn bind_thread_to_real_tab(app: &AppHandle, thread_id: &str, real_tag: &str) {
    if thread_id.trim().is_empty() || real_tag.trim().is_empty() {
        return;
    }
    let Some(state) = app.try_state::<EngineState>() else { return };
    let roots = cdp_direct::thread_roots(app, thread_id);
    {
        let mut active = state.active_tabs.lock().unwrap();
        let now = Instant::now();
        for (k, binding) in active.iter_mut() {
            if key_matches_thread_or_roots(k, thread_id, &roots) {
                binding.tag = real_tag.to_string();
                binding.headless_epoch = 0;
                binding.last_used = now;
            }
        }
    }
    state
        .thread_handoffs
        .lock()
        .unwrap()
        .insert(thread_id.to_string(), real_tag.to_string());
}

pub(crate) fn release_thread(app: &AppHandle, thread_id: &str) {
    if thread_id.trim().is_empty() {
        return;
    }
    let Some(state) = app.try_state::<EngineState>() else { return };
    state.active_tabs.lock().unwrap().retain(|k, _| !key_matches_thread(k, thread_id));
    state.snapshots.lock().unwrap().retain(|k, _| !key_matches_thread(k, thread_id));
    state.thread_handoffs.lock().unwrap().remove(thread_id);
}

fn extract_overlay_sig(ov: Option<&Value>) -> Option<(String, [i32; 4])> {
    let ov = ov?;
    let kind = ov["kind"].as_str().unwrap_or("popover").to_string();
    let r = ov["rect"].as_array().filter(|a| a.len() == 4)?;
    let rect = [
        r[0].as_f64().unwrap_or(0.0).round() as i32,
        r[1].as_f64().unwrap_or(0.0).round() as i32,
        r[2].as_f64().unwrap_or(0.0).round() as i32,
        r[3].as_f64().unwrap_or(0.0).round() as i32,
    ];
    Some((kind, rect))
}

fn overlay_sig_changed(
    prev_open: bool,
    prev_sig: Option<&(String, [i32; 4])>,
    after_open: bool,
    after_sig: Option<&(String, [i32; 4])>,
) -> bool {
    if prev_open != after_open {
        return true;
    }
    if let (Some((pk, pr)), Some((ak, ar))) = (prev_sig, after_sig) {
        if pk != ak {
            return true;
        }
        for i in 0..4 {
            if (pr[i] - ar[i]).abs() > 24 {
                return true;
            }
        }
    }
    false
}

/// Reconciles a trailing `op="dismiss"` false-negative log entry (`(dismissed: false)`) when the
/// post-action `observe()` confirms the overlay finished closing during settle/transition.
/// Serves as defense-in-depth alongside worker.js / cdp_direct.rs (e.g. fallback screenshot view).
fn reconcile_trailing_dismiss_log(
    steps: &[Step],
    completed: usize,
    actions: &mut [String],
    dismissed: &mut Option<bool>,
    prev_overlay_open: bool,
    prev_overlay_sig: Option<&(String, [i32; 4])>,
    after_overlay_open: bool,
    after_overlay_sig: Option<&(String, [i32; 4])>,
) -> bool {
    if completed == 0 || completed > steps.len() || actions.len() != completed {
        return false;
    }
    let executed = &steps[..completed];
    let mut idx = executed.len();
    while idx > 0 && matches!(executed[idx - 1], Step::Wait { .. } | Step::WaitUntil { .. }) {
        idx -= 1;
    }
    if idx == 0 || !matches!(executed[idx - 1], Step::Dismiss) {
        return false;
    }
    let dismiss_idx = idx - 1;
    let entry = &actions[dismiss_idx];
    if !entry.contains("(dismissed: false)") {
        return false;
    }
    let confirmed_was_open = entry.starts_with("dismiss: overlay remained open") || prev_overlay_open;
    if !confirmed_was_open {
        return false;
    }
    let closed_now = if !after_overlay_open {
        true
    } else {
        // Only infer target overlay switched to a different overlay from `prev_overlay_sig` when
        // no earlier mutating step in this batch could have opened a brand-new overlay.
        let no_prior_mutation = executed[..dismiss_idx]
            .iter()
            .all(|s| matches!(s, Step::Wait { .. } | Step::WaitUntil { .. } | Step::Expect { .. }));
        no_prior_mutation
            && prev_overlay_open
            && overlay_sig_changed(prev_overlay_open, prev_overlay_sig, after_overlay_open, after_overlay_sig)
    };
    if closed_now {
        actions[dismiss_idx] = cdp_direct::DISMISS_RECONCILED_LOG.to_string();
        *dismissed = Some(true);
        return true;
    }
    false
}

fn page_text_signature(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn compact_repeat_text(prev: &TabSnapshot, text: &str, url: &str, scroll: &[f64; 4]) -> bool {
    prev.url == url && !prev.is_zoomed && !prev.overlay_open && prev.compact_turns < 2
        && text.len() >= 480 && prev.scroll[..2] == scroll[..2]
        && prev.text_sig == page_text_signature(text)
}

fn items_signature(items: &[Value]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    items.len().hash(&mut h);
    for it in items {
        it["role"].as_str().unwrap_or_default().hash(&mut h);
        it["name"].as_str().unwrap_or_default().hash(&mut h);
        it["val"].as_str().unwrap_or_default().hash(&mut h);
        it["disabled"].as_bool().hash(&mut h);
        it["checked"].as_bool().hash(&mut h);
        it["expanded"].as_bool().hash(&mut h);
        it["inOverlay"].as_bool().hash(&mut h);
    }
    h.finish()
}

pub(crate) fn init(app: &AppHandle) {
    app.manage(EngineState::default());
    app.manage(cdp_attached::Attachment::default());
    ext_ws::init(app);
    cdp_direct::init_headless(app);
    let enabled = app
        .state::<crate::AppState>()
        .settings
        .lock()
        .unwrap()
        .headless_browser_enabled;
    ext_ws::set_prefer_headless(app, enabled);
    let _ = APP.set(app.clone());
    // Dismiss any active virtual mouse cursor only when the task/turn finishes, cancels, or errors
    // (never mid-task while another turn is actively driving the browser).
    let cleanup_app = app.clone();
    app.listen(crate::acp::EV_TURN, move |e| {
        let Ok(v) = serde_json::from_str::<Value>(e.payload()) else { return };
        if v["running"].as_bool().unwrap_or(false) {
            return;
        }
        let ended_tid = v["threadId"].as_str().map(str::to_owned);
        let app_handle = cleanup_app.clone();
        tauri::async_runtime::spawn(async move {
            let another_running = app_handle.try_state::<crate::AppState>().is_some_and(|st| {
                st.store.lock().ok().is_some_and(|store| {
                    store.threads.iter().any(|t| {
                        ended_tid.as_deref() != Some(t.id.as_str()) && crate::is_running(&st, t)
                    })
                })
            });
            if another_running {
                return;
            }
            cdp_direct::dismiss_headless_cursor(&app_handle, None).await;
            if let Some(client) = cdp_attached::current(&app_handle) {
                client.dismiss_cursor(None).await;
            }
            if ext_ws::is_connected(&app_handle) {
                let _ = ext_ws::request(&app_handle, "cursor_hide", json!({})).await;
            }
        });
    });
}

fn app_handle() -> Result<&'static AppHandle, String> {
    APP.get().ok_or_else(|| "浏览器工具仅在 Nova 桌面应用内可用".into())
}

fn normalize_tool_root(root: &Path) -> String {
    if let Ok(canon) = dunce::canonicalize(root) {
        return canon.display().to_string();
    }
    // Canonicalize the longest existing ancestor and append the remaining lexical components so
    // drive casing, 8.3 short paths, and `/` vs `\` separators match `dunce::canonicalize(root)`
    // identically even when `root` (e.g. a purged `%TEMP%\Nova-scratch\...` dir) is recreated later!
    let cleaned: PathBuf = root.components().collect();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = Some(cleaned.as_path());
    while let Some(p) = cur {
        if let Ok(canon) = dunce::canonicalize(p) {
            let mut joined = canon;
            for part in tail.into_iter().rev() {
                joined.push(part);
            }
            return joined.display().to_string();
        }
        if let Some(name) = p.file_name() {
            tail.push(name.to_os_string());
            cur = p.parent();
        } else {
            break;
        }
    }
    if cleaned.as_os_str().is_empty() {
        root.to_string_lossy().into_owned()
    } else {
        cleaned.to_string_lossy().into_owned()
    }
}

pub(crate) fn tool_owner(root: &Path, owner: &str) -> Result<String, String> {
    if owner.trim().is_empty() || owner.len() > 4096 {
        return Err("缺少有效会话标识".into());
    }
    Ok(format!("{owner}:{}", normalize_tool_root(root)))
}

fn session_key(root: &Path, owner: &str) -> Result<String, String> {
    tool_owner(root, owner)
}

fn shot_dir(app: &AppHandle, owner: &str) -> PathBuf {
    let dir = crate::jianlai::shot_folder(owner, "browser-shots");
    let _ = std::fs::create_dir_all(&dir);
    if dir.is_dir() {
        dir
    } else {
        let fallback = app.state::<crate::AppState>().config_dir.join("browser-shots");
        let _ = std::fs::create_dir_all(&fallback);
        fallback
    }
}

fn bind_tab(state: &EngineState, skey: &str, tag: &str, headless_epoch: u64) {
    let mut active = state.active_tabs.lock().unwrap();
    if active.len() >= ACTIVE_TABS_MAX && !active.contains_key(skey) {
        if let Some(oldest_key) = active
            .iter()
            .min_by_key(|(_, b)| b.last_used)
            .map(|(k, _)| k.clone())
        {
            active.remove(&oldest_key);
        }
    }
    active.insert(
        skey.to_string(),
        ActiveTabBinding {
            tag: tag.to_string(),
            headless_epoch: if tag.starts_with('H') { headless_epoch } else { 0 },
            last_used: Instant::now(),
        },
    );
}

fn bound_tab_for(
    state: &EngineState,
    skey: &str,
    current_headless_epoch: Option<u64>,
) -> Option<String> {
    let active = state.active_tabs.lock().unwrap();
    let binding = active.get(skey)?;
    if let Some(cur_ep) = current_headless_epoch {
        if binding.tag.starts_with('H')
            && binding.headless_epoch != 0
            && cur_ep != 0
            && binding.headless_epoch != cur_ep
        {
            return None;
        }
    }
    Some(binding.tag.clone())
}

fn resolve_tab(
    state: &EngineState,
    skey: &str,
    explicit: Option<&str>,
    current_headless_epoch: Option<u64>,
) -> Result<String, String> {
    if let Some(tag) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if tag.strip_prefix('C').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            let active = state.active_tabs.lock().unwrap();
            let (_, client) = active
                .get(skey)
                .and_then(|b| b.tag.strip_prefix('C'))
                .and_then(|t| t.split_once('-'))
                .filter(|(n, id)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !id.is_empty())
                .ok_or_else(|| format!("短标签 {tag} 缺少浏览器标识；请调用 browser_tabs(action=\"list\") 并使用返回的完整 tag，无需重新打开网页"))?;
            return Ok(format!("{tag}-{client}"));
        }
        return Ok(tag.to_string());
    }
    let mut active = state.active_tabs.lock().unwrap();
    if let Some(binding) = active.get_mut(skey) {
        if let Some(cur_ep) = current_headless_epoch {
            if binding.tag.starts_with('H') && binding.headless_epoch != 0 && cur_ep != 0 && binding.headless_epoch != cur_ep {
                let stale_tag = binding.tag.clone();
                active.remove(skey);
                drop(active);
                state.snapshots.lock().unwrap().remove(&format!("{skey}:{stale_tag}"));
                return Err("无头浏览器进程已重启，原标签页上下文已失效；请重新调用 browser_tabs(action=\"open\", url=...) 或 browser_tabs(action=\"list\") 打开页面".into());
            }
        }
        binding.last_used = Instant::now();
        return Ok(binding.tag.clone());
    }
    Err("尚未绑定标签页；请先调用 browser_tabs(action=\"list\") 查找或 browser_tabs(action=\"open\", url=...) 打开网页".into())
}

fn viewport_dims_match(a: [f64; 3], b: [f64; 3]) -> bool {
    (a[0] - b[0]).abs() <= 1.0 && (a[1] - b[1]).abs() <= 1.0
}

fn mapping_matches_viewport(
    m: &ShotMapping,
    prev_vp: [f64; 3],
    curr_vp: [f64; 3],
    full_css: (f64, f64, f64, f64),
) -> bool {
    viewport_dims_match(prev_vp, curr_vp)
        && (m.css_x - full_css.0).abs() <= 1.0
        && (m.css_y - full_css.1).abs() <= 1.0
        && (m.css_width - full_css.2).abs() <= 1.0
        && (m.css_height - full_css.3).abs() <= 1.0
}

/// Resolves the coordinate `ShotMapping` for `browser_view(zoom=...)` and `browser_act(x, y)`:
/// - When `snapshotId` and `imageId` are omitted, ALWAYS returns the tab's full-viewport parent
///   mapping (`snap.mapping`), never a zoomed crop.
/// - When `snapshotId` or `imageId` is explicitly passed, checks the bounded per-tab `zoom_history`
///   first (newest-first, TTL-checked), then the full-viewport parent mapping, and errors clearly
///   if no matching non-expired mapping exists.
fn resolve_mapping_for_snapshot(
    snap: Option<&TabSnapshot>,
    req_sid: Option<&str>,
    req_img: Option<&str>,
) -> Result<Option<ShotMapping>, String> {
    let sid = req_sid.map(str::trim).filter(|s| !s.is_empty());
    let img = req_img.map(str::trim).filter(|s| !s.is_empty());
    let Some(snap) = snap else {
        if sid.is_some() || img.is_some() {
            return Err("未找到指定的 snapshotId/imageId 坐标映射（可能已过期或不属于当前标签页）；请先调用 browser_view(screenshot=true)".into());
        }
        return Ok(None);
    };
    if sid.is_none() && img.is_none() {
        return Ok(snap.mapping.clone());
    }
    for entry in &snap.zoom_history {
        if entry.captured.elapsed() > SNAPSHOT_TTL {
            continue;
        }
        let sid_ok = sid.is_none_or(|s| entry.snapshot_id == s);
        let img_ok = img.is_none_or(|i| entry.image_id == i);
        if sid_ok && img_ok {
            return Ok(Some(entry.mapping.clone()));
        }
    }
    if let Some(ref m) = snap.mapping {
        let sid_ok = sid.is_none_or(|s| {
            snap.mapping_snapshot_id.as_deref() == Some(s) || (!snap.is_zoomed && snap.id == s)
        });
        let img_ok = img.is_none_or(|i| snap.mapping_image_id.as_deref() == Some(i));
        if sid_ok && img_ok {
            return Ok(Some(m.clone()));
        }
    }
    Err("未找到指定的 snapshotId/imageId 坐标映射（可能已过期或已被新视图替换）；请省略 snapshotId 使用全视口坐标，或重新调用 browser_view".into())
}

struct MergedShotMappings {
    /// Stored on `TabSnapshot.mapping` (ALWAYS full-viewport parent mapping).
    parent_mapping: Option<ShotMapping>,
    parent_snapshot_id: Option<String>,
    parent_image_id: Option<String>,
    /// Bounded per-tab zoom crop history (newest-first).
    zoom_history: Vec<ZoomShotEntry>,
    /// Optional zoom metadata emitted on zoomed responses.
    zoom_notice: Option<String>,
    parent_rect: Option<[i32; 4]>,
    zoom_parent_snapshot_id: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn merge_snapshot_mappings(
    prev_snap: Option<&TabSnapshot>,
    snap_id: &str,
    image_id: &str,
    shot_mapping: Option<ShotMapping>,
    is_zoomed: bool,
    raw_url: &str,
    raw_viewport: [f64; 3],
    raw_scroll: [f64; 4],
    full_viewport_css: (f64, f64, f64, f64),
    now: Instant,
) -> MergedShotMappings {
    let same_dims_prev = prev_snap.filter(|ps| viewport_dims_match(ps.viewport, raw_viewport));
    let same_page_prev = same_dims_prev.filter(|ps| {
        ps.url == raw_url
            && (ps.scroll[0] - raw_scroll[0]).abs() <= 2.0
            && (ps.scroll[1] - raw_scroll[1]).abs() <= 2.0
    });
    let preserved_parent = prev_snap.and_then(|ps| {
        let m = ps.mapping.as_ref()?;
        mapping_matches_viewport(m, ps.viewport, raw_viewport, full_viewport_css).then(|| {
            (
                m.clone(),
                ps.mapping_snapshot_id.clone().or_else(|| (!ps.is_zoomed).then(|| ps.id.clone())),
                ps.mapping_image_id.clone(),
            )
        })
    });

    if is_zoomed {
        let (parent_mapping, parent_snapshot_id, parent_image_id) = match preserved_parent {
            Some((m, pid, pimg)) => (Some(m), pid, pimg),
            None => (None, None, None),
        };
        let mut zoom_history: Vec<ZoomShotEntry> = same_dims_prev
            .map(|ps| {
                ps.zoom_history
                    .iter()
                    .filter(|z| z.captured.elapsed() <= SNAPSHOT_TTL && z.snapshot_id != snap_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut zoom_notice = None;
        let mut parent_rect = None;
        let mut zoom_parent_snapshot_id = None;
        if let Some(zm) = shot_mapping {
            if let Some(ref pm) = parent_mapping {
                let (px0, py0) = pm.css_to_image(zm.css_x, zm.css_y);
                let (px1, py1) = pm.css_to_image(zm.css_x + zm.css_width, zm.css_y + zm.css_height);
                let pr = [px0, py0, (px1 - px0).max(1), (py1 - py0).max(1)];
                parent_rect = Some(pr);
                zoom_parent_snapshot_id = parent_snapshot_id.clone();
                let pid_str = parent_snapshot_id.as_deref().unwrap_or("parent");
                zoom_notice = Some(format!(
                    "ZOOM CROP {}x{} (parentRect=[{},{},{},{}] in {}x{} parent snapshotId=\"{}\") — omit snapshotId to stay in {}x{} full-viewport coords, or pass snapshotId=\"{}\" for 0..{}, 0..{} zoom-crop coords",
                    zm.pixel_width, zm.pixel_height,
                    pr[0], pr[1], pr[2], pr[3],
                    pm.pixel_width, pm.pixel_height, pid_str,
                    pm.pixel_width, pm.pixel_height,
                    snap_id, zm.pixel_width, zm.pixel_height,
                ));
            } else {
                zoom_notice = Some(format!(
                    "ZOOM CROP {}x{} — pass snapshotId=\"{}\" for 0..{}, 0..{} zoom-crop coords",
                    zm.pixel_width, zm.pixel_height, snap_id, zm.pixel_width, zm.pixel_height,
                ));
            }
            zoom_history.insert(
                0,
                ZoomShotEntry {
                    snapshot_id: snap_id.to_string(),
                    image_id: image_id.to_string(),
                    mapping: zm,
                    captured: now,
                },
            );
            if zoom_history.len() > ZOOM_HISTORY_PER_TAB_MAX {
                zoom_history.truncate(ZOOM_HISTORY_PER_TAB_MAX);
            }
        }
        return MergedShotMappings {
            parent_mapping,
            parent_snapshot_id,
            parent_image_id,
            zoom_history,
            zoom_notice,
            parent_rect,
            zoom_parent_snapshot_id,
        };
    }

    let zoom_history: Vec<ZoomShotEntry> = same_page_prev
        .map(|ps| {
            ps.zoom_history
                .iter()
                .filter(|z| z.captured.elapsed() <= SNAPSHOT_TTL)
                .take(ZOOM_HISTORY_PER_TAB_MAX)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if let Some(m) = shot_mapping {
        MergedShotMappings {
            parent_mapping: Some(m),
            parent_snapshot_id: Some(snap_id.to_string()),
            parent_image_id: Some(image_id.to_string()),
            zoom_history,
            zoom_notice: None,
            parent_rect: None,
            zoom_parent_snapshot_id: None,
        }
    } else if let Some((m, pid, pimg)) = preserved_parent {
        // `screenshot: false` / `screenshot: "auto"` skipped capture: keep the valid full-viewport
        // coordinate map intact whenever viewport width/height did not change!
        MergedShotMappings {
            parent_mapping: Some(m),
            parent_snapshot_id: pid,
            parent_image_id: pimg,
            zoom_history,
            zoom_notice: None,
            parent_rect: None,
            zoom_parent_snapshot_id: None,
        }
    } else {
        MergedShotMappings {
            parent_mapping: None,
            parent_snapshot_id: None,
            parent_image_id: None,
            zoom_history: Vec::new(),
            zoom_notice: None,
            parent_rect: None,
            zoom_parent_snapshot_id: None,
        }
    }
}

/// Selects the best live tab to auto-bind when a tool omits `tab` and the session has no bound tab yet:
/// prefers a live active controllable tab, then a sole controllable tab, then a sole tab overall.
fn pick_auto_bind_tab(tabs: &[TabInfo]) -> Option<&TabInfo> {
    let controllable: Vec<&TabInfo> = tabs.iter().filter(|t| t.controllable).collect();
    if let Some(active) = controllable.iter().copied().find(|t| t.active) {
        return Some(active);
    }
    if controllable.len() == 1 {
        return Some(controllable[0]);
    }
    if controllable.is_empty() && tabs.len() == 1 {
        return Some(&tabs[0]);
    }
    None
}

fn is_stale_tab_error(err: &str) -> bool {
    err.contains("不存在或已关闭")
}

fn tab_prefix_and_client(tag: &str) -> Option<(&str, &str)> {
    let rest = tag.strip_prefix('C').or_else(|| tag.strip_prefix('c'))?;
    let (num, client) = rest.split_once('-')?;
    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) && !client.is_empty() {
        Some((&tag[..1 + num.len()], client))
    } else {
        None
    }
}

fn normalize_open_url(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(u) if u.eq_ignore_ascii_case("about:blank") => Ok(Some("about:blank".to_string())),
        Some(u) => Ok(Some(normalized_url(u)?.to_string())),
    }
}

#[derive(Debug)]
struct FilteredTabList {
    tabs: Vec<TabInfo>,
    rebound_from: Option<String>,
    include_all_tabs: bool,
}

fn filter_tabs_with_query(
    all_tabs: &[TabInfo],
    query: &str,
    prev_url_for_stale: Option<&str>,
) -> FilteredTabList {
    let q = query.trim();
    if q.is_empty() {
        return FilteredTabList {
            tabs: all_tabs.to_vec(),
            rebound_from: None,
            include_all_tabs: false,
        };
    }
    let ql = q.to_lowercase();
    let matched: Vec<TabInfo> = all_tabs
        .iter()
        .filter(|t| {
            t.tag.to_lowercase().contains(&ql)
                || t.title.to_lowercase().contains(&ql)
                || t.url.to_lowercase().contains(&ql)
        })
        .cloned()
        .collect();
    if !matched.is_empty() {
        return FilteredTabList {
            tabs: matched,
            rebound_from: None,
            include_all_tabs: false,
        };
    }
    if tab_prefix_and_client(q).is_some() {
        // Never recover an extension tag to a different transport by URL.
        let extension_tabs: Vec<_> = all_tabs.iter()
            .filter(|t| tab_prefix_and_client(&t.tag).is_some())
            .cloned()
            .collect();
        if let StaleTabRecovery::Resolved(new_tag) =
            recover_stale_tab(q, prev_url_for_stale, &extension_tabs, true)
        {
            if let Some(rebound) = all_tabs.iter().find(|t| t.tag == new_tag).cloned() {
                return FilteredTabList {
                    tabs: vec![rebound],
                    rebound_from: Some(q.to_string()),
                    include_all_tabs: false,
                };
            }
        }
        return FilteredTabList {
            tabs: Vec::new(),
            rebound_from: None,
            include_all_tabs: true,
        };
    }
    FilteredTabList {
        tabs: Vec::new(),
        rebound_from: None,
        include_all_tabs: false,
    }
}

fn same_url_origin(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (tauri::Url::parse(a), tauri::Url::parse(b)) else {
        return false;
    };
    ua.origin() == ub.origin()
}

#[derive(Debug, PartialEq, Eq)]
enum StaleTabRecovery {
    Resolved(String),
    NotFound(String),
}

fn format_stale_tab_error(stale_tag: &str, live_tabs: &[TabInfo]) -> String {
    if live_tabs.is_empty() {
        return format!(
            "标签 {stale_tag} 不存在或已关闭（当前无打开标签页；可调用 browser_tabs(action=\"open\", url=...) 新建）"
        );
    }
    let summary = serde_json::to_string(&compact_tabs(live_tabs)).unwrap_or_else(|_| "[]".into());
    format!("标签 {stale_tag} 不存在或已关闭；当前打开标签：{summary}")
}

/// Attempts unambiguous stale-tab recovery (e.g. after a Chrome extension reload rotated the tag
/// client suffix `C1-2fd12e51` -> `C1-23d293a0` while keeping the same URL or numeric `C1-` prefix).
/// Falls back to a rich error embedding the live tab list so callers never need an extra `list` turn.
fn recover_stale_tab(
    stale_tag: &str,
    prev_url: Option<&str>,
    live_tabs: &[TabInfo],
    allow_auto_resolve: bool,
) -> StaleTabRecovery {
    if allow_auto_resolve {
        if let Some(exact) = live_tabs.iter().find(|t| t.tag.eq_ignore_ascii_case(stale_tag)) {
            return StaleTabRecovery::Resolved(exact.tag.clone());
        }
        let prev_http = prev_url
            .map(str::trim)
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
        let stale_parts = tab_prefix_and_client(stale_tag);
        let client_rotated = stale_parts.is_some_and(|(_, old_client)| {
            !live_tabs.is_empty()
                && !live_tabs
                    .iter()
                    .any(|t| tab_prefix_and_client(&t.tag).is_some_and(|(_, c)| c.eq_ignore_ascii_case(old_client)))
        });

        // 1. Exact URL match against a live controllable tab.
        if let Some(url) = prev_http {
            let url_hits: Vec<&TabInfo> = live_tabs
                .iter()
                .filter(|t| t.controllable && t.url == url)
                .collect();
            if url_hits.len() == 1 {
                return StaleTabRecovery::Resolved(url_hits[0].tag.clone());
            }
            if url_hits.len() > 1 {
                if let Some((prefix, _)) = stale_parts.filter(|_| client_rotated) {
                    let prefix_hits: Vec<&TabInfo> = url_hits
                        .iter()
                        .copied()
                        .filter(|t| tab_prefix_and_client(&t.tag).is_some_and(|(p, _)| p.eq_ignore_ascii_case(prefix)))
                        .collect();
                    if prefix_hits.len() == 1 {
                        return StaleTabRecovery::Resolved(prefix_hits[0].tag.clone());
                    }
                }
            }
        }

        // 2. Post-extension-reload same numeric `C<n>-` prefix when clientId rotated cleanly.
        if client_rotated {
            if let Some((prefix, _)) = stale_parts {
                let prefix_hits: Vec<&TabInfo> = live_tabs
                    .iter()
                    .filter(|t| {
                        t.controllable
                            && tab_prefix_and_client(&t.tag).is_some_and(|(p, _)| p.eq_ignore_ascii_case(prefix))
                    })
                    .collect();
                if prefix_hits.len() == 1 {
                    let candidate = prefix_hits[0];
                    let origin_compatible = match prev_http {
                        None => true,
                        Some(old_u) => same_url_origin(&candidate.url, old_u),
                    };
                    if origin_compatible {
                        return StaleTabRecovery::Resolved(candidate.tag.clone());
                    }
                }
            }
        }
    }
    StaleTabRecovery::NotFound(format_stale_tab_error(stale_tag, live_tabs))
}

/// A CD- tag must never fall through to the extension (even after disconnect),
/// and a headless tag must retain the existing per-session ownership check.
async fn direct_for_tab(
    app: &AppHandle, owner: &str, headless: bool, tag: &str,
) -> Result<cdp_direct::CdpClient, String> {
    if !headless {
        return cdp_attached::for_tab(app, tag);
    }
    let client = cdp_direct::ensure_headless(app).await?;
    cdp_direct::verify_headless_tab_access(app, owner, tag)?;
    Ok(client)
}

async fn fetch_live_tabs(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    current_headless_epoch: Option<u64>,
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<TabInfo>, String> {
    if headless {
        let Some(client) = cdp_direct::current_client(app) else {
            return Ok(Vec::new());
        };
        let preferred = bound_tab_for(state, skey, current_headless_epoch);
        return Ok(cdp_direct::list_tabs_for_owner(app, &client, owner, preferred.as_deref()));
    }
    if let Some(client) = cdp_attached::current(app) {
        client.refresh_targets().await?;
        return Ok(client.list_tabs());
    }
    let res = ext_ws::request_cancellable(app, "tabs", json!({}), cancelled).await?;
    serde_json::from_value(res["tabs"].clone()).map_err(|e| format!("无法解析 Chrome 标签列表：{e}"))
}

#[allow(clippy::too_many_arguments)]
async fn resolve_or_auto_bind_tab(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    explicit: Option<&str>,
    current_headless_epoch: Option<u64>,
    allow_auto_bind: bool,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    match resolve_tab(state, skey, explicit, current_headless_epoch) {
        Ok(tag) => {
            if headless {
                cdp_direct::verify_headless_tab_access(app, owner, &tag)?;
            }
            Ok(tag)
        }
        Err(err) => {
            let omitted = explicit.map(str::trim).is_none_or(str::is_empty);
            if !allow_auto_bind || !omitted || !err.starts_with("尚未绑定标签页") {
                return Err(err);
            }
            let live_tabs = fetch_live_tabs(app, state, skey, owner, headless, current_headless_epoch, cancelled).await?;
            if let Some(picked) = pick_auto_bind_tab(&live_tabs) {
                let ep = if headless {
                    current_headless_epoch.unwrap_or(0)
                } else {
                    0
                };
                bind_tab(state, skey, &picked.tag, ep);
                if headless {
                    cdp_direct::claim_tab(app, owner, &picked.tag);
                    cdp_direct::mark_active_tab(app, owner, &picked.tag);
                }
                return Ok(picked.tag.clone());
            }
            if !live_tabs.is_empty() {
                let summary = serde_json::to_string(&compact_tabs(&live_tabs))
                    .unwrap_or_else(|_| "[]".into());
                return Err(format!(
                    "尚未绑定可操作的网页标签页；当前打开标签：{summary}；请调用 browser_tabs(action=\"open\", url=...) 打开网页"
                ));
            }
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn try_recover_stale_tab(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    stale_tag: &str,
    err: String,
    allow_auto_resolve: bool,
    cancelled: Option<&AtomicBool>,
) -> Result<String, String> {
    if !is_stale_tab_error(&err) || cdp_attached::is_tag(stale_tag) {
        return Err(err);
    }
    let prev_url = state
        .get_snapshot(&format!("{skey}:{stale_tag}"))
        .map(|s| s.url);
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let live_tabs = if headless {
        fetch_live_tabs(app, state, skey, owner, true, cur_epoch, cancelled).await?
    } else {
        // Extension recovery may rotate C<n>-<client> only within that transport.
        let res = ext_ws::request_cancellable(app, "tabs", json!({}), cancelled).await?;
        serde_json::from_value(res["tabs"].clone()).map_err(|_| err)?
    };
    match recover_stale_tab(stale_tag, prev_url.as_deref(), &live_tabs, allow_auto_resolve) {
        StaleTabRecovery::Resolved(new_tag) => {
            let ep = if headless {
                cdp_direct::headless_epoch(app)
            } else {
                0
            };
            bind_tab(state, skey, &new_tag, ep);
            if headless {
                cdp_direct::claim_tab(app, owner, &new_tag);
                cdp_direct::mark_active_tab(app, owner, &new_tag);
            }
            state.migrate_snapshot(
                &format!("{skey}:{stale_tag}"),
                &format!("{skey}:{new_tag}"),
            );
            Ok(new_tag)
        }
        StaleTabRecovery::NotFound(rich_err) => {
            state
                .active_tabs
                .lock()
                .unwrap()
                .retain(|k, b| !(k == skey && b.tag == stale_tag));
            Err(rich_err)
        }
    }
}

fn parse_screenshot_arg(val: Option<&Value>, default_bool: bool) -> (bool, bool) {
    match val {
        Some(Value::Bool(b)) => (*b, false),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("auto") => (true, true),
        _ => (default_bool, false),
    }
}

fn extract_raw_view(mut val: Value, binary: Option<Vec<u8>>, nested_key: Option<&str>) -> Option<RawView> {
    let view_val = match nested_key {
        Some(k) => val.as_object_mut()?.remove(k)?,
        None => val,
    };
    let mut raw: RawView = serde_json::from_value(view_val).ok()?;
    if binary.is_some() {
        raw.screenshot_bytes = binary;
    }
    Some(raw)
}

fn strip_coords_tail(line: &str) -> &str {
    line.rsplit_once(" @(").map(|(head, _)| head).unwrap_or(line)
}

struct ParsedElementLine {
    role: String,
    name: String,
    norm_name: String,
    disabled: bool,
    coords: Option<(f64, f64)>,
}

fn parse_element_line(line: &str) -> Option<ParsedElementLine> {
    let (head, coords_part) = match line.rsplit_once(" @(") {
        Some((h, tail)) => (h, Some(tail.trim_end_matches(')'))),
        None => (line, None),
    };
    let coords = coords_part.and_then(|c| {
        let (xs, ys) = c.split_once(',')?;
        Some((xs.trim().parse::<f64>().ok()?, ys.trim().parse::<f64>().ok()?))
    });
    let after_id = head.strip_prefix('[')?.split_once("] ")?.1;
    let (role, after_role) = after_id.split_once(' ')?;
    let mut de = serde_json::Deserializer::from_str(after_role).into_iter::<String>();
    let name = de.next()?.ok()?;
    let flags = &after_role[de.byte_offset()..];
    let disabled = flags.split_whitespace().any(|tok| tok == "disabled");
    Some(ParsedElementLine {
        role: normalize_button_role(role),
        norm_name: normalize_control_name(&name),
        name,
        disabled,
        coords,
    })
}

#[cfg(test)]
fn compute_elements_diff(prev: &[(u32, String)], curr: &[(u32, String)]) -> Option<String> {
    compute_elements_diff_with_scroll(prev, curr, 0.0, 0.0)
}

fn compute_elements_diff_with_scroll(
    prev: &[(u32, String)],
    curr: &[(u32, String)],
    prev_scroll_y: f64,
    curr_scroll_y: f64,
) -> Option<String> {
    let prev_map: HashMap<u32, &str> = prev.iter().map(|(id, l)| (*id, l.as_str())).collect();
    let curr_ids: HashSet<u32> = curr.iter().map(|(id, _)| *id).collect();
    let mut pinned: Vec<String> = Vec::new();
    let mut matched_old: HashSet<u32> = HashSet::new();
    let mut matched_new: HashSet<u32> = HashSet::new();

    // Detect cross-ID remounted `disabled: true -> false` transitions matching `(role, name, ~coords)`
    // and pin them at the very top before the 40-line cap so SPA remounts are never buried or split.
    let removed_disabled: Vec<(u32, ParsedElementLine)> = prev
        .iter()
        .filter(|(id, _)| !curr_ids.contains(id))
        .filter_map(|(id, line)| {
            let p = parse_element_line(line)?;
            p.disabled.then_some((*id, p))
        })
        .collect();
    for (new_id, line) in curr {
        if prev_map.contains_key(new_id) {
            continue;
        }
        let Some(new_p) = parse_element_line(line) else {
            continue;
        };
        if new_p.disabled || new_p.norm_name.is_empty() {
            continue;
        }
        let best = removed_disabled
            .iter()
            .filter(|(old_id, old_p)| {
                !matched_old.contains(old_id)
                    && old_p.role == new_p.role
                    && old_p.norm_name == new_p.norm_name
            })
            .filter_map(|(old_id, old_p)| {
                let (ox, oy) = old_p.coords?;
                let (nx, ny) = new_p.coords?;
                let dx = (ox - nx).abs();
                let dy = ((oy + prev_scroll_y) - (ny + curr_scroll_y)).abs();
                (dx <= 32.0 && dy <= 32.0).then_some((*old_id, dx * dx + dy * dy))
            })
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        if let Some((old_id, _)) = best {
            matched_old.insert(old_id);
            matched_new.insert(*new_id);
            let tail = new_p
                .coords
                .map(|(x, y)| format!(" @({},{})", x.round() as i32, y.round() as i32))
                .unwrap_or_default();
            pinned.push(format!(
                "~ [{new_id}] {} {} (was [{old_id}] disabled){tail}",
                new_p.role,
                json!(new_p.name)
            ));
        }
    }

    let mut diffs: Vec<String> = Vec::new();
    for (id, line) in curr {
        if matched_new.contains(id) {
            continue;
        }
        match prev_map.get(id) {
            None => diffs.push(format!("+ {line}")),
            Some(old_line) => {
                if strip_coords_tail(old_line) != strip_coords_tail(line) {
                    let was_disabled_flip = match (parse_element_line(old_line), parse_element_line(line)) {
                        (Some(op), Some(np)) if op.disabled && !np.disabled => {
                            let tail = np
                                .coords
                                .map(|(x, y)| format!(" @({},{})", x.round() as i32, y.round() as i32))
                                .unwrap_or_default();
                            pinned.push(format!(
                                "~ [{id}] {} {} (was disabled){tail}",
                                np.role,
                                json!(np.name)
                            ));
                            true
                        }
                        _ => false,
                    };
                    if !was_disabled_flip {
                        diffs.push(format!("~ {line}"));
                    }
                }
            }
        }
    }
    for (id, old_line) in prev {
        if !curr_ids.contains(id) && !matched_old.contains(id) {
            let short = strip_coords_tail(old_line);
            let clipped: String = short.chars().take(80).collect();
            diffs.push(format!("- {clipped}"));
        }
    }
    let mut combined = Vec::with_capacity(pinned.len() + diffs.len());
    combined.extend(pinned);
    combined.extend(diffs);
    if combined.is_empty() {
        return None;
    }
    let total = combined.len();
    if total > 40 {
        combined.truncate(40);
        combined.push(format!("... (+{} more changes)", total - 40));
    }
    Some(combined.join("\n"))
}

fn spill_json_file(app: &AppHandle, owner: &str, prefix: &str, json_text: &str) -> Result<String, String> {
    let dir = shot_dir(app, owner);
    let path = dir.join(format!("{prefix}-{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&path, json_text.as_bytes()).map_err(|e| format!("写入临时结果文件失败：{e}"))?;
    Ok(path.to_string_lossy().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineRoute {
    Headless,
    Real,
    DualList,
}

#[allow(clippy::too_many_arguments)]
fn decide_browser_engine(
    dual_enabled: bool,
    headed_locked: bool,
    real_connected: bool,
    headless_running: bool,
    tool: &str,
    action: Option<&str>,
    explicit_mode: Option<&str>,
    explicit_tab: Option<&str>,
    bound_tab: Option<&str>,
    incognito: bool,
) -> Result<EngineRoute, String> {
    let tab = explicit_tab.map(str::trim).filter(|s| !s.is_empty());
    let tab_is_real = tab.is_some_and(|t| t.starts_with('C'));
    let tab_is_headless = tab.is_some_and(|t| t.starts_with('H'));
    let mode = explicit_mode.map(str::trim).filter(|s| !s.is_empty());

    match mode {
        Some("real") => {
            if tab_is_headless {
                return Err(format!(
                    "mode=\"real\" 与无头标签 {} 冲突；请省略 mode 或传入真实 Chrome 标签（C*）",
                    tab.unwrap_or_default()
                ));
            }
            return Ok(EngineRoute::Real);
        }
        Some("headless") => {
            if !dual_enabled {
                return Err(
                    "无头浏览器已关闭；请在界面打开「无头浏览器」开关后再使用 mode=\"headless\"，或改用真实 Chrome（mode=\"real\"）"
                        .into(),
                );
            }
            if tab_is_real {
                return Err(format!(
                    "mode=\"headless\" 与真实 Chrome 标签 {} 冲突；请省略 mode 或传入无头标签（H*）",
                    tab.unwrap_or_default()
                ));
            }
            return Ok(EngineRoute::Headless);
        }
        _ => {}
    }

    // Explicit tab prefix always routes straight to its owning engine.
    if tab_is_real {
        return Ok(EngineRoute::Real);
    }
    if tab_is_headless {
        if !dual_enabled {
            return Err(format!(
                "无头浏览器已关闭，无法操作无头标签 {}；请打开「无头浏览器」开关或切换到真实 Chrome 标签",
                tab.unwrap_or_default()
            ));
        }
        return Ok(EngineRoute::Headless);
    }

    if !dual_enabled {
        return Ok(EngineRoute::Real);
    }

    if tool == "browser_tabs" {
        match action {
            Some("list") => return Ok(EngineRoute::DualList),
            Some("open") => {
                if headed_locked || incognito {
                    return Ok(EngineRoute::Real);
                }
                if bound_tab.is_some_and(|t| t.starts_with('C')) && real_connected {
                    return Ok(EngineRoute::Real);
                }
                return Ok(EngineRoute::Headless);
            }
            _ => {}
        }
    }

    // Follow active tab binding for stateful operations.
    if let Some(bt) = bound_tab {
        if bt.starts_with('C') {
            return Ok(EngineRoute::Real);
        }
        if bt.starts_with('H') {
            return Ok(EngineRoute::Headless);
        }
    }

    if headed_locked {
        return Ok(EngineRoute::Real);
    }
    if real_connected && !headless_running {
        return Ok(EngineRoute::Real);
    }
    Ok(EngineRoute::Headless)
}

pub(crate) fn is_headless_for(owner: &str) -> bool {
    APP.get().is_some_and(|app| {
        ext_ws::prefers_headless_for(app, owner) && !cdp_direct::requires_headed(app, owner)
    })
}

/// Public entry point for Lyra tool execution (delegates to cancellable variant).
pub(crate) async fn execute_tool(root: &Path, name: &str, args: &Value, owner: &str) -> Result<Value, String> {
    execute_tool_cancellable(root, name, args, owner, None).await
}

/// Cancellable entry point for Wave 2 visual tool cancellation propagation.
pub(crate) async fn execute_tool_cancellable(
    root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err("操作已取消".into());
    }
    let checked = tools::validate(name, args)?;
    let app = app_handle()?;
    let skey = session_key(root, owner)?;

    if name == "browser_experience" {
        return execute_experience(app, &skey, &checked).await;
    }

    let state = app.state::<EngineState>();
    // Apply pending one-click handoff from headless preview ("切到有头") to this session.
    if let Some(tid) = cdp_direct::thread_id_for_owner(app, owner) {
        let pending_real = state.thread_handoffs.lock().unwrap().remove(&tid);
        if let Some(rt) = pending_real {
            bind_tab(&state, &skey, &rt, 0);
        }
    }

    let dual_enabled = ext_ws::prefers_headless_for(app, owner);
    let headed_locked = cdp_direct::requires_headed(app, owner);
    let attached = cdp_attached::current(app);
    let real_connected = attached.is_some() || ext_ws::is_connected(app);
    let headless_running = cdp_direct::current_client(app).is_some();
    let cur_epoch = headless_running.then(|| cdp_direct::headless_epoch(app));
    let bound_tab = bound_tab_for(&state, &skey, cur_epoch);

    if name == "browser_debug" && checked["kind"].as_str() == Some("status") {
        let mut status = crate::browser::extension_status_summary(app).await;
        status["cdpConnected"] = json!(attached.is_some());
        status["realConnected"] = json!(real_connected);
        status["dualEngineEnabled"] = json!(dual_enabled);
        status["headlessPreferred"] = json!(dual_enabled && !headed_locked);
        status["headlessRunning"] = json!(headless_running);
        status["activeTab"] = json!(bound_tab);
        return Ok(status);
    }

    let route = decide_browser_engine(
        dual_enabled,
        headed_locked,
        real_connected,
        headless_running,
        name,
        (name == "browser_tabs").then(|| checked["action"].as_str().unwrap_or("list")),
        checked["mode"].as_str(),
        checked["tab"].as_str(),
        bound_tab.as_deref(),
        checked["incognito"] == true,
    )?;
    let headless = matches!(route, EngineRoute::Headless);
    if checked["incognito"] == true && !matches!(checked["action"].as_str(), Some("list" | "open")) {
        return Err("incognito 仅适用于列出或新建标签".into());
    }
    if checked["incognito"] == true && attached.is_some() && !ext_ws::is_connected(app) {
        return Err("CDP 直连只操作默认上下文的普通标签。无痕操作需要已获无痕权限的 Nova Chrome 扩展。".into());
    }

    let mutating = name == "browser_act"
        || (name == "browser_eval" && checked["view"] == true)
        || (name == "browser_tabs" && checked["action"].as_str() != Some("list"));
    let is_background = checked["background"].as_bool().unwrap_or(false);

    // Chrome automation runs via isolated CDP inside the tab without taking over the user's
    // physical mouse/keyboard, so OS user input elsewhere MUST NEVER interrupt browser_* tools.
    // Explicit turn cancellation (`cancelled`) still aborts immediately.
    let lease = if matches!(route, EngineRoute::Real) && mutating && !is_background {
        Some(
            crate::jianlai::acquire_physical_desktop_lock(
                "chrome",
                Duration::from_secs(10),
                cancelled.clone(),
            )
            .await?,
        )
    } else {
        None
    };

    let cancel_ref = cancelled.as_deref();

    let mut result = match name {
        "browser_tabs" => {
            let dual = matches!(route, EngineRoute::DualList);
            if dual || (!headless && attached.is_some() && checked["action"] == "list") {
                drop(lease);
                exec_tabs_combined_list(app, &state, &skey, owner, &checked, cancel_ref, dual).await?
            } else {
                exec_tabs(app, &state, &skey, owner, headless, &checked, cancel_ref, lease).await?
            }
        }
        "browser_view" => {
            drop(lease);
            exec_view(app, &state, &skey, owner, headless, &checked, cancel_ref).await?
        }
        "browser_act" => exec_act(app, &state, &skey, root, owner, headless, &checked, cancel_ref, lease).await?,
        "browser_eval" => {
            let out = exec_eval(app, &state, &skey, owner, headless, &checked, cancel_ref).await;
            drop(lease);
            out?
        }
        "browser_debug" => {
            drop(lease);
            exec_debug(app, &state, &skey, owner, headless, &checked, cancel_ref).await?
        }
        _ => return Err(format!("未知浏览器工具：{name}")),
    };

    if headless && real_connected {
        if let Some(ag) = result.get_mut("authGate").and_then(Value::as_object_mut) {
            ag.insert(
                "hint".into(),
                json!("检测到登录/人机校验拦截（当前为无头浏览器，真实 Chrome 已连接）。严禁绕过验证码；若该站点已在真实 Chrome 登录，可直接调用 browser_tabs(action=\"open\", url=..., mode=\"real\") 切换有头复用登录态，或提示用户在侧栏点击「切到有头」接管控制"),
            );
        }
    }

    // Attach site experience hints automatically when first landing on a site.
    if let Some(url) = result["url"].as_str() {
        if let Ok(parsed) = tauri::Url::parse(url) {
            let origin = parsed.origin().ascii_serialization();
            if let Some(hint) = crate::tool_experience::hint(&crate::tool_experience::dir(), "chrome", &skey, &origin) {
                result["experienceHint"] = hint;
            }
        }
    }
    Ok(result)
}

async fn exec_tabs_combined_list(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    args: &Value,
    cancelled: Option<&AtomicBool>,
    include_headless: bool,
) -> Result<Value, String> {
    let with_view = args["view"].as_bool().unwrap_or(true);
    let is_background = args["background"].as_bool().unwrap_or(false);
    let view_opts = ViewOptions {
        background: is_background,
        ..ViewOptions::default()
    };
    let want_incognito = args["incognito"].as_bool();

    let mut all_tabs: Vec<TabInfo> = Vec::new();
    let direct = cdp_attached::current(app);
    let mut real_connected = direct.is_some() || ext_ws::is_connected(app);
    let mode = if include_headless { "dual" } else { "real" };
    if let Some(client) = direct.as_ref().filter(|_| want_incognito != Some(true)) {
        client.refresh_targets().await?;
        all_tabs.extend(client.list_tabs());
    }
    let mut incognito_allowed: Option<Value> = None;

    // 1. Collect Real Chrome tabs when the extension is connected (non-fatal if offline).
    if ext_ws::is_connected(app) {
        let filter = want_incognito.map_or_else(|| json!({}), |v| json!({ "incognito": v }));
        match ext_ws::request_cancellable(app, "tabs", filter, cancelled).await {
            Ok(res) => {
                if let Ok(real_tabs) = serde_json::from_value::<Vec<TabInfo>>(res["tabs"].clone()) {
                    all_tabs.extend(real_tabs);
                }
                if !res["incognitoAllowed"].is_null() {
                    incognito_allowed = Some(res["incognitoAllowed"].clone());
                }
            }
            Err(_) => {
                real_connected = direct.is_some() || ext_ws::is_connected(app);
            }
        }
    }

    // 2. Collect this session's Headless Chrome tabs ONLY if headless is already running
    //    (never cold-launch headless just to answer a tab list!).
    let headless_client = cdp_direct::current_client(app);
    let headless_running = headless_client.is_some();
    let cur_epoch = headless_running.then(|| cdp_direct::headless_epoch(app));
    if let (Some(client), Some(epoch)) = (headless_client, cur_epoch) {
        if include_headless && want_incognito != Some(true) {
            state.active_tabs.lock().unwrap().retain(|_, b| {
                !(b.tag.starts_with('H') && b.headless_epoch != 0 && b.headless_epoch != epoch)
            });
            let preferred = bound_tab_for(state, skey, Some(epoch));
            let headless_tabs =
                cdp_direct::list_tabs_for_owner(app, &client, owner, preferred.as_deref());
            all_tabs.extend(headless_tabs);
        }
    }

    if let Some(q) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let prev_url = state.get_snapshot(&format!("{skey}:{q}")).map(|s| s.url);
        let filtered = filter_tabs_with_query(&all_tabs, q, prev_url.as_deref());
        if filtered.tabs.len() == 1 && filtered.tabs[0].controllable {
            let tag = filtered.tabs[0].tag.clone();
            let is_headless_tab = tag.starts_with('H');
            let mode_str = if is_headless_tab { "headless" } else { "real" };
            let tab_mutex = state.lock_for(mode_str, &tag);
            let guard = tab_mutex.lock().await;
            if is_headless_tab {
                let epoch = cur_epoch.unwrap_or(0);
                bind_tab(state, skey, &tag, epoch);
                cdp_direct::mark_active_tab(app, owner, &tag);
            } else {
                bind_tab(state, skey, &tag, 0);
            }
            if let Some(ref old_q) = filtered.rebound_from {
                state.migrate_snapshot(&format!("{skey}:{old_q}"), &format!("{skey}:{tag}"));
            }
            let mut out = json!({
                "tab": tag,
                "tabs": compact_tabs(&filtered.tabs),
                "mode": mode_str,
                "realConnected": real_connected,
                "headlessRunning": headless_running,
            });
            if let Some(ref old_q) = filtered.rebound_from {
                out["reboundFrom"] = json!(old_q);
            }
            let raw_opt = if with_view {
                if is_headless_tab {
                    if let Some(client) = cdp_direct::current_client(app) {
                        client.view_cancellable(&tag, &view_opts, cancelled).await.ok()
                    } else {
                        None
                    }
                } else if cdp_attached::is_tag(&tag) {
                    cdp_attached::for_tab(app, &tag)?.view_cancellable(&tag, &view_opts, cancelled).await.ok()
                } else {
                    ext_ws::request_with_binary_cancellable(
                        app,
                        "view",
                        json!({ "tabTag": tag, "viewOpts": view_opts }),
                        cancelled,
                    )
                    .await
                    .ok()
                    .and_then(|(val, bin)| extract_raw_view(val, bin, None))
                }
            } else {
                None
            };
            drop(guard);
            if let Some(mut raw) = raw_opt {
                if !is_headless_tab {
                    enrich_headed_raw_view(&mut raw, false, is_background, None);
                }
                let (formatted, _) =
                    format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false)
                        .await?;
                merge_object(&mut out, formatted);
            }
            return Ok(out);
        }
        let mut out = json!({
            "tabs": compact_tabs(&filtered.tabs),
            "mode": mode,
            "realConnected": real_connected,
            "headlessRunning": headless_running,
        });
        if let Some(inc) = incognito_allowed {
            out["incognitoAllowed"] = inc;
        }
        if let Some(old_q) = filtered.rebound_from {
            out["reboundFrom"] = json!(old_q);
        }
        if filtered.include_all_tabs {
            out["allTabs"] = json!(compact_tabs(&all_tabs));
        }
        return Ok(out);
    }

    let mut out = json!({
        "tabs": compact_tabs(&all_tabs),
        "mode": mode,
        "realConnected": real_connected,
        "headlessRunning": headless_running,
    });
    if let Some(inc) = incognito_allowed {
        out["incognitoAllowed"] = inc;
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn exec_tabs<L>(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
    lease: Option<L>,
) -> Result<Value, String> {
    let action = args["action"].as_str().unwrap_or("list");
    let with_view = args["view"].as_bool().unwrap_or(true);
    let is_background = args["background"].as_bool().unwrap_or(false);
    let view_opts = ViewOptions {
        background: is_background,
        ..ViewOptions::default()
    };
    let mode = if headless { "headless" } else { "real" };
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let lock_key = match action {
        "list" | "open" => "_tabs".to_string(),
        _ => resolve_tab(state, skey, args["tab"].as_str(), cur_epoch).unwrap_or_else(|_| "_tabs".to_string()),
    };
    let tab_mutex = state.lock_for(mode, &lock_key);
    let guard = tab_mutex.lock().await;

    let attached = if headless || args["incognito"] == true {
        None
    } else if action == "open" {
        cdp_attached::current(app)
    } else if cdp_attached::is_tag(&lock_key) {
        Some(cdp_attached::for_tab(app, &lock_key)?)
    } else if lock_key == "_tabs" && action != "list" {
        cdp_attached::current(app)
    } else {
        None
    };
    if headless || attached.is_some() {
        let client = match attached {
            Some(client) => client,
            None => cdp_direct::ensure_headless(app).await?,
        };
        let epoch = if headless { cdp_direct::headless_epoch(app) } else { 0 };
        let session_tabs = |preferred: Option<&str>| {
            if headless {
                cdp_direct::list_tabs_for_owner(app, &client, owner, preferred)
            } else {
                client.list_tabs()
            }
        };
        let bind = |tag: &str, claim: bool| {
            bind_tab(state, skey, tag, epoch);
            if headless {
                if claim { cdp_direct::claim_tab(app, owner, tag); }
                cdp_direct::mark_active_tab(app, owner, tag);
            }
        };
        match action {
            "list" => {
                // Purge stale active bindings from an older crashed headless epoch
                state.active_tabs.lock().unwrap().retain(|_, b| {
                    !(b.tag.starts_with('H') && b.headless_epoch != 0 && b.headless_epoch != epoch)
                });
                let preferred = bound_tab_for(state, skey, Some(epoch));
                let all_tabs = cdp_direct::list_tabs_for_owner(app, &client, owner, preferred.as_deref());
                if let Some(q) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let prev_url = state.get_snapshot(&format!("{skey}:{q}")).map(|s| s.url);
                    let filtered = filter_tabs_with_query(&all_tabs, q, prev_url.as_deref());
                    if filtered.tabs.len() == 1 && filtered.tabs[0].controllable {
                        let tag = filtered.tabs[0].tag.clone();
                        bind_tab(state, skey, &tag, epoch);
                        cdp_direct::mark_active_tab(app, owner, &tag);
                        if let Some(ref old_q) = filtered.rebound_from {
                            state.migrate_snapshot(&format!("{skey}:{old_q}"), &format!("{skey}:{tag}"));
                        }
                        let mut out = json!({ "tab": tag, "tabs": compact_tabs(&filtered.tabs) });
                        if let Some(ref old_q) = filtered.rebound_from {
                            out["reboundFrom"] = json!(old_q);
                        }
                        let raw_opt = if with_view { client.view_cancellable(&tag, &view_opts, cancelled).await.ok() } else { None };
                        drop(guard);
                        if let Some(raw) = raw_opt {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        return Ok(out);
                    }
                    let mut out = json!({ "tabs": compact_tabs(&filtered.tabs), "mode": "headless" });
                    if let Some(old_q) = filtered.rebound_from {
                        out["reboundFrom"] = json!(old_q);
                    }
                    if filtered.include_all_tabs {
                        out["allTabs"] = json!(compact_tabs(&all_tabs));
                    }
                    return Ok(out);
                }
                Ok(json!({ "tabs": compact_tabs(&all_tabs), "mode": "headless" }))
            }
            "open" => {
                let norm_url = normalize_open_url(args["url"].as_str())?;
                let url = norm_url.as_deref().unwrap_or("about:blank");
                let tab = client.open_tab_with_options(url, !headless && is_background).await?;
                let tag = tab.tag.clone();
                bind(&tag, true);
                let session_tabs = session_tabs(Some(&tag));
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&session_tabs) });
                let view_res = if with_view && !url.eq_ignore_ascii_case("about:blank") {
                    Some(client.view_cancellable(&tag, &view_opts, cancelled).await)
                } else {
                    None
                };
                drop(guard);
                if let Some(res) = view_res {
                    match res {
                        Ok(raw) => {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        Err(e) => out["viewError"] = json!(e),
                    }
                }
                Ok(out)
            }
            "goto" | "switch" | "close" | "back" | "forward" | "reload" => {
                let explicit_tab = args["tab"].as_str();
                let resolved = resolve_or_auto_bind_tab(
                    app,
                    state,
                    skey,
                    owner,
                    headless,
                    explicit_tab,
                    headless.then_some(epoch),
                    action != "close",
                    cancelled,
                )
                .await;
                let mut tag = match resolved {
                    Ok(t) => t,
                    // Headless session calling `goto(url)` before owning any tab opens its own
                    // fresh tab instead of failing or hijacking another session's active tab.
                    Err(err)
                        if headless && action == "goto"
                            && explicit_tab.map(str::trim).is_none_or(str::is_empty)
                            && err.starts_with("尚未绑定标签页") =>
                    {
                        let url = args["url"].as_str().ok_or("goto 需要 url")?;
                        let tab = client.open_tab(url).await?;
                        let tag = tab.tag.clone();
                        bind(&tag, true);
                        let session_tabs = session_tabs(Some(&tag));
                        let mut out = json!({ "tab": tag, "tabs": compact_tabs(&session_tabs) });
                        let view_res = if with_view {
                            Some(client.view_cancellable(&tag, &view_opts, cancelled).await)
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some(res) = view_res {
                            match res {
                                Ok(raw) => {
                                    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                                    merge_object(&mut out, formatted);
                                }
                                Err(e) => out["viewError"] = json!(e),
                            }
                        }
                        return Ok(out);
                    }
                    Err(err) => return Err(err),
                };
                let mut retried = false;
                loop {
                    let op_res = match action {
                        "goto" => {
                            let url = args["url"].as_str().ok_or("goto 需要 url")?;
                            client.goto(&tag, url).await
                        }
                        "switch" if !headless && is_background && client.has_tab(&tag) => Ok(()),
                        "switch" => client.select_tab(&tag).await,
                        "close" => client.close_tab(&tag).await,
                        "back" => client.navigate_history(&tag, -1).await,
                        "forward" => client.navigate_history(&tag, 1).await,
                        "reload" => client.reload(&tag).await,
                        _ => unreachable!(),
                    };
                    match op_res {
                        Ok(()) => break,
                        Err(err) if !retried && is_stale_tab_error(&err) => {
                            retried = true;
                            tag = try_recover_stale_tab(
                                app,
                                state,
                                skey,
                                owner,
                                headless,
                                &tag,
                                err,
                                action != "close",
                                cancelled,
                            )
                            .await?;
                        }
                        Err(err) => return Err(err),
                    }
                }
                if action == "close" {
                    state.active_tabs.lock().unwrap().retain(|k, b| !(k == skey && b.tag == tag));
                    state.snapshots.lock().unwrap().remove(&format!("{skey}:{tag}"));
                    if headless { cdp_direct::release_tab(app, &tag); }
                    let remaining = session_tabs(None);
                    return Ok(json!({ "closed": tag, "tabs": compact_tabs(&remaining) }));
                }
                bind(&tag, false);
                let session_tabs = session_tabs(Some(&tag));
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&session_tabs) });
                let view_res = if with_view {
                    Some(client.view_cancellable(&tag, &view_opts, cancelled).await)
                } else {
                    None
                };
                drop(guard);
                if let Some(res) = view_res {
                    match res {
                        Ok(raw) => {
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        Err(e) => out["viewError"] = json!(e),
                    }
                }
                Ok(out)
            }
            _ => Err(format!("未知 action：{action}")),
        }
    } else {
        // Real Chrome via persistent WebSocket extension (supports binary screenshot frames!)
        match action {
            "list" => {
                let filter = args["incognito"].as_bool().map_or_else(|| json!({}), |v| json!({ "incognito": v }));
                let res = ext_ws::request_cancellable(app, "tabs", filter, cancelled).await?;
                let all_tabs: Vec<TabInfo> = serde_json::from_value(res["tabs"].clone())
                    .map_err(|e| format!("无法解析 Chrome 标签列表：{e}"))?;
                if let Some(q) = args["query"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let prev_url = state.get_snapshot(&format!("{skey}:{q}")).map(|s| s.url);
                    let filtered = filter_tabs_with_query(&all_tabs, q, prev_url.as_deref());
                    if filtered.tabs.len() == 1 && filtered.tabs[0].controllable {
                        let tag = filtered.tabs[0].tag.clone();
                        bind_tab(state, skey, &tag, 0);
                        if let Some(ref old_q) = filtered.rebound_from {
                            state.migrate_snapshot(&format!("{skey}:{old_q}"), &format!("{skey}:{tag}"));
                        }
                        let mut out = json!({ "tab": tag, "tabs": compact_tabs(&filtered.tabs) });
                        if let Some(ref old_q) = filtered.rebound_from {
                            out["reboundFrom"] = json!(old_q);
                        }
                        let raw_opt = if with_view {
                            ext_ws::request_with_binary_cancellable(app, "view", json!({ "tabTag": tag, "viewOpts": view_opts }), cancelled)
                                .await
                                .ok()
                                .and_then(|(val, bin)| extract_raw_view(val, bin, None))
                        } else {
                            None
                        };
                        drop(guard);
                        if let Some(mut raw) = raw_opt {
                            enrich_headed_raw_view(&mut raw, false, is_background, None);
                            let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                            merge_object(&mut out, formatted);
                        }
                        return Ok(out);
                    }
                    let mut out = json!({ "tabs": compact_tabs(&filtered.tabs), "incognitoAllowed": res["incognitoAllowed"] });
                    if let Some(old_q) = filtered.rebound_from {
                        out["reboundFrom"] = json!(old_q);
                    }
                    if filtered.include_all_tabs {
                        out["allTabs"] = json!(compact_tabs(&all_tabs));
                    }
                    return Ok(out);
                }
                Ok(json!({ "tabs": compact_tabs(&all_tabs), "incognitoAllowed": res["incognitoAllowed"] }))
            }
            "open" => {
                let url = normalize_open_url(args["url"].as_str())?;
                let is_blank = url.as_deref().is_none_or(|u| u.eq_ignore_ascii_case("about:blank"));
                let mut payload = json!({ "url": url, "incognito": args.get("incognito"), "background": is_background });
                if with_view && !is_blank {
                    payload["viewOpts"] = serde_json::to_value(&view_opts).unwrap();
                }
                let (val, bin) = ext_ws::request_with_binary_cancellable(app, "open", payload, cancelled).await?;
                drop(lease);
                let tag = val["tabTag"].as_str().ok_or("打开标签失败")?.to_string();
                bind_tab(state, skey, &tag, 0);
                let tabs: Vec<TabInfo> = serde_json::from_value(val["tabs"].clone()).unwrap_or_default();
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                if let Some(timings) = val.get("timings").filter(|v| v.is_object()) {
                    out["timings"] = timings.clone();
                }
                let raw_opt = extract_raw_view(val, bin, Some("view"));
                drop(guard);
                if let Some(mut raw) = raw_opt {
                    enrich_headed_raw_view(&mut raw, false, is_background, None);
                    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                    merge_object(&mut out, formatted);
                }
                Ok(out)
            }
            "goto" | "switch" | "close" | "back" | "forward" | "reload" => {
                let mut tag = resolve_or_auto_bind_tab(
                    app,
                    state,
                    skey,
                    owner,
                    false,
                    args["tab"].as_str(),
                    None,
                    action != "close",
                    cancelled,
                )
                .await?;
                let op = match action {
                    "switch" => "select_tab",
                    "close" => "close_tab",
                    other => other,
                };
                let mut payload = json!({ "tabTag": tag, "background": is_background });
                if action == "goto" {
                    let u = args["url"].as_str().ok_or("goto 需要 url")?;
                    payload["url"] = json!(normalized_url(u)?.to_string());
                }
                if action != "close" && with_view {
                    payload["viewOpts"] = serde_json::to_value(&view_opts).unwrap();
                }
                let (val, bin) = match ext_ws::request_with_binary_cancellable(app, op, payload.clone(), cancelled).await {
                    Ok(pair) => pair,
                    Err(err) if is_stale_tab_error(&err) => {
                        match try_recover_stale_tab(
                            app,
                            state,
                            skey,
                            owner,
                            false,
                            &tag,
                            err,
                            action != "close",
                            cancelled,
                        )
                        .await
                        {
                            Ok(new_tag) => {
                                tag = new_tag;
                                payload["tabTag"] = json!(tag);
                                ext_ws::request_with_binary_cancellable(app, op, payload, cancelled).await?
                            }
                            Err(rich_err) => {
                                drop(lease);
                                return Err(rich_err);
                            }
                        }
                    }
                    Err(err) => {
                        drop(lease);
                        return Err(err);
                    }
                };
                drop(lease);
                let tabs: Vec<TabInfo> = serde_json::from_value(val["tabs"].clone()).unwrap_or_default();
                if action == "close" {
                    state.active_tabs.lock().unwrap().retain(|k, b| !(k == skey && b.tag == tag));
                    state.snapshots.lock().unwrap().remove(&format!("{skey}:{tag}"));
                    return Ok(json!({ "closed": tag, "tabs": compact_tabs(&tabs) }));
                }
                bind_tab(state, skey, &tag, 0);
                let mut out = json!({ "tab": tag, "tabs": compact_tabs(&tabs) });
                let raw_opt = extract_raw_view(val, bin, Some("view"));
                drop(guard);
                if let Some(mut raw) = raw_opt {
                    enrich_headed_raw_view(&mut raw, false, is_background, None);
                    let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
                    merge_object(&mut out, formatted);
                }
                Ok(out)
            }
            _ => Err(format!("未知 action：{action}")),
        }
    }
}

async fn exec_view(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let mut tag = resolve_or_auto_bind_tab(
        app,
        state,
        skey,
        owner,
        headless,
        args["tab"].as_str(),
        cur_epoch,
        true,
        cancelled,
    )
    .await?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));

    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let (want_shot, is_auto) = parse_screenshot_arg(args.get("screenshot"), true);
    let diff_requested = args["diff"] == true;
    let req_sid = args["snapshotId"].as_str();
    let req_img = args["imageId"].as_str();

    let mut opts = ViewOptions {
        scope: args["scope"].as_str().map(str::to_string),
        query: args["query"].as_str().map(str::to_string),
        max_items: args["maxItems"].as_u64().map(|n| n as u32),
        max_text_chars: args["maxTextChars"].as_u64().map(|n| n as u32),
        screenshot: want_shot,
        screenshot_auto: is_auto,
        annotate: true,
        zoom_id: None,
        zoom_rect: None,
        prev_url: prev_snap.as_ref().map(|s| s.url.clone()),
        prev_overlay: prev_snap.as_ref().is_some_and(|s| s.overlay_open),
        has_prev_shot: prev_snap.as_ref().is_some_and(|s| s.mapping.is_some()),
        background: args["background"].as_bool().unwrap_or(false),
        focus_window: args["focusWindow"].as_bool().unwrap_or(false),
    };

    if let Some(zoom) = args.get("zoom").and_then(Value::as_object) {
        // Explicit zoom always requires a screenshot
        opts.screenshot = true;
        opts.screenshot_auto = false;
        if let Some(id) = zoom.get("id").and_then(Value::as_u64) {
            opts.zoom_id = Some(id as u32);
        } else if let (Some(x), Some(y), Some(w), Some(h)) = (
            zoom.get("x").and_then(Value::as_f64),
            zoom.get("y").and_then(Value::as_f64),
            zoom.get("width").and_then(Value::as_f64),
            zoom.get("height").and_then(Value::as_f64),
        ) {
            // Map image pixel zoom rect -> CSS coordinates using the parent full-viewport mapping
            // (or explicit zoomed `snapshotId`/`imageId` when supplied); never silent identity fallback!
            let Some(m) = resolve_mapping_for_snapshot(prev_snap.as_ref(), req_sid, req_img)? else {
                return Err("当前标签页缺少最新截图坐标映射（可能已过期或上次未截图），无法按像素区域 zoom；请先调用 browser_view(screenshot=true) 或改用 zoom.id".into());
            };
            let (cx0, cy0) = m.image_to_css(x, y)?;
            let (cx1, cy1) = m.image_to_css((x + w).min(m.pixel_width as f64), (y + h).min(m.pixel_height as f64))?;
            opts.zoom_rect = Some([cx0, cy0, (cx1 - cx0).max(1.0), (cy1 - cy0).max(1.0)]);
        }
    }

    let is_bg_view = opts.background;
    let mode = if headless { "headless" } else { "real" };
    let mut retried = false;
    let mut raw = loop {
        let tab_mutex = state.lock_for(mode, &tag);
        let attempt = {
            let _guard = tab_mutex.lock().await;
            if headless || cdp_attached::is_tag(&tag) {
                let client = direct_for_tab(app, owner, headless, &tag).await?;
                let epoch = cdp_direct::headless_epoch(app);
                let res = client.view_cancellable(&tag, &opts, cancelled).await;
                if headless && res.is_ok() {
                    bind_tab(state, skey, &tag, epoch);
                    cdp_direct::mark_active_tab(app, owner, &tag);
                }
                res
            } else {
                ext_ws::request_with_binary_cancellable(
                    app,
                    "view",
                    json!({ "tabTag": tag, "viewOpts": opts }),
                    cancelled,
                )
                .await
                .and_then(|(val, bin)| extract_raw_view(val, bin, None).ok_or_else(|| "解析页面视图失败".into()))
            }
        };
        match attempt {
            Ok(v) => break v,
            Err(err) if !retried && is_stale_tab_error(&err) => {
                retried = true;
                tag = try_recover_stale_tab(app, state, skey, owner, headless, &tag, err, true, cancelled).await?;
            }
            Err(err) => return Err(err),
        }
    };

    let fg_view = (!headless && !is_bg_view)
        .then(crate::jianlai::foreground_window_summary)
        .flatten();
    let view_bpid = extract_browser_pid(fg_view.as_ref());
    enrich_headed_raw_view(&mut raw, headless, is_bg_view, view_bpid);
    let view_overlays = if !headless && !is_bg_view {
        scan_native_overlays_async(view_bpid).await
    } else {
        Vec::new()
    };

    let track_stream = opts.query.as_deref().is_none_or(str::is_empty) && opts.zoom_id.is_none() && opts.zoom_rect.is_none();
    let shot_skipped = raw.screenshot_b64.is_none() && raw.screenshot_bytes.is_none();
    let use_diff = diff_requested || (is_auto && shot_skipped);
    let (mut formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, track_stream, use_diff).await?;
    if !view_overlays.is_empty() {
        let mut view_handoff = None;
        enrich_or_promote_overlay_handoff(&mut view_handoff, &view_overlays, false, fg_view.as_ref());
        formatted["nativeOverlays"] = json!(view_overlays);
        if let Some(h) = view_handoff {
            formatted["handoff"] = h;
        }
    }
    Ok(formatted)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_act_rpc(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    root: &Path,
    owner: &str,
    headless: bool,
    is_background: bool,
    tag: &str,
    chunk: &[Step],
    v_opts: Option<&ViewOptions>,
    expect_st: Option<&Value>,
    cancelled: Option<&AtomicBool>,
) -> Result<RawActResult, String> {
    if headless || cdp_attached::is_tag(tag) {
        let client = direct_for_tab(app, owner, headless, tag).await?;
        let res = client.act_with_options(tag, chunk, root, v_opts, expect_st, cancelled).await;
        if headless && res.is_ok() {
            bind_tab(state, skey, tag, cdp_direct::headless_epoch(app));
            cdp_direct::mark_active_tab(app, owner, tag);
        }
        res
    } else {
        let mut payload = json!({ "tabTag": tag, "steps": chunk, "background": is_background });
        if let Some(vo) = v_opts {
            payload["viewOpts"] = json!(vo);
        }
        if let Some(exp) = expect_st {
            payload["expectState"] = exp.clone();
        }
        let (val, bin) = ext_ws::request_with_binary_cancellable(app, "act", payload, cancelled).await?;
        let mut parsed: RawActResult =
            serde_json::from_value(val).map_err(|e| format!("解析动作结果失败：{e}"))?;
        if let (Some(bytes), Some(ref mut v)) = (bin, parsed.view.as_mut()) {
            v.screenshot_bytes = Some(bytes);
        }
        Ok(parsed)
    }
}

async fn fetch_raw_view_locked(
    app: &AppHandle,
    headless: bool,
    tag: &str,
    v_opts: &ViewOptions,
    cancelled: Option<&AtomicBool>,
) -> Option<RawView> {
    if headless {
        cdp_direct::ensure_headless(app)
            .await
            .ok()?
            .view_cancellable(tag, v_opts, cancelled)
            .await
            .ok()
    } else if cdp_attached::is_tag(tag) {
        cdp_attached::for_tab(app, tag).ok()?.view_cancellable(tag, v_opts, cancelled).await.ok()
    } else {
        ext_ws::request_with_binary_cancellable(
            app,
            "view",
            json!({ "tabTag": tag, "viewOpts": v_opts }),
            cancelled,
        )
        .await
        .ok()
        .and_then(|(val, bin)| extract_raw_view(val, bin, None))
    }
}

#[allow(clippy::too_many_arguments)]
async fn exec_act<L>(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    root: &Path,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
    lease: Option<L>,
) -> Result<Value, String> {
    let act_wall_started = Instant::now();
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let mut tag = resolve_or_auto_bind_tab(
        app,
        state,
        skey,
        owner,
        headless,
        args["tab"].as_str(),
        cur_epoch,
        true,
        cancelled,
    )
    .await?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));
    let is_background = args["background"].as_bool().unwrap_or(false);

    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let mapping_res = resolve_mapping_for_snapshot(
        prev_snap.as_ref(),
        args["snapshotId"].as_str(),
        args["imageId"].as_str(),
    );
    let resolve_act_point = |px: f64, py: f64| -> Result<(f64, f64), String> {
        let m = match &mapping_res {
            Ok(opt) => opt.as_ref(),
            Err(e) => return Err(e.clone()),
        };
        map_point(m, px, py)
    };

    let raw_steps = args["steps"].as_array().ok_or("缺少 steps")?;
    let mut steps: Vec<Step> = Vec::with_capacity(raw_steps.len());
    let mut uses_raw_coords = false;
    let mut needs_visual_step = false;
    for raw in raw_steps {
        let mut step: Step = serde_json::from_value(raw.clone())
            .map_err(|e| format!("动作步骤格式无效：{e}"))?;
        let is_hover = matches!(step, Step::Hover { .. });
        // Validate & map image-pixel coordinates -> CSS viewport coordinates!
        match &mut step {
            Step::Click { id, target, x, y, .. } | Step::Hover { id, target, x, y } => {
                if is_hover {
                    needs_visual_step = true;
                }
                if id.is_none() && target.is_none() {
                    uses_raw_coords = true;
                    let (px, py) = (x.ok_or("缺少 id、target 或 x/y 坐标")?, y.ok_or("缺少 id、target 或 x/y 坐标")?);
                    let (cx, cy) = resolve_act_point(px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Type { id, target, x, y, .. } => {
                if id.is_none() && target.is_none() && (x.is_some() || y.is_some()) {
                    uses_raw_coords = true;
                    let (px, py) = (x.ok_or("type 坐标缺少 x")?, y.ok_or("type 坐标缺少 y")?);
                    let (cx, cy) = resolve_act_point(px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Drag {
                id,
                from_id,
                to_id,
                target,
                x,
                y,
                x1,
                y1,
                to_x,
                to_y,
                x2,
                y2,
                ..
            } => {
                needs_visual_step = true;
                if from_id.is_none() && id.is_some() {
                    *from_id = *id;
                }
                if x1.is_none() && x.is_some() {
                    *x1 = *x;
                }
                if y1.is_none() && y.is_some() {
                    *y1 = *y;
                }
                if x2.is_none() && to_x.is_some() {
                    *x2 = *to_x;
                }
                if y2.is_none() && to_y.is_some() {
                    *y2 = *to_y;
                }
                if from_id.is_none() && target.is_none() {
                    if let (Some(px1), Some(py1)) = (*x1, *y1) {
                        uses_raw_coords = true;
                        let (cx1, cy1) = resolve_act_point(px1, py1)?;
                        *x1 = Some(cx1);
                        *y1 = Some(cy1);
                        *x = Some(cx1);
                        *y = Some(cy1);
                    }
                }
                if to_id.is_none() {
                    if let (Some(px2), Some(py2)) = (*x2, *y2) {
                        uses_raw_coords = true;
                        let (cx2, cy2) = resolve_act_point(px2, py2)?;
                        *x2 = Some(cx2);
                        *y2 = Some(cy2);
                        *to_x = Some(cx2);
                        *to_y = Some(cy2);
                    }
                }
            }
            Step::Scroll { id, target, x, y, .. } => {
                if id.is_none() && target.is_none() && (x.is_some() || y.is_some()) {
                    let (px, py) = (x.unwrap_or(640.0), y.unwrap_or(400.0));
                    let (cx, cy) = resolve_act_point(px, py)?;
                    *x = Some(cx);
                    *y = Some(cy);
                }
            }
            Step::Press { key } => {
                if key_spec(key).is_none() {
                    return Err(format!("不支持的按键：{key}"));
                }
            }
            Step::Upload { files, .. } => {
                // Fast path: workspace <cwd>. Fallback: strict session download allowlist (NEVER broad ~/Downloads!).
                match upload_files(root, files) {
                    Ok(ok_files) => *files = ok_files,
                    Err(err) if cdp_attached::is_tag(&tag) => return Err(err),
                    Err(_) => {
                        let mut extra_dirs: Vec<PathBuf> = Vec::new();
                        let mut extra_files: Vec<PathBuf> = Vec::new();
                        if headless {
                            let dl_dir = app.state::<crate::AppState>().config_dir.join("headless-downloads");
                            extra_dirs.push(dl_dir);
                            if let Some(c) = cdp_direct::current_client(app) {
                                extra_files.extend(c.completed_download_paths());
                            }
                        } else if let Ok(dl) = ext_ws::request_cancellable(
                            app,
                            "downloads",
                            json!({ "since": state.started_ms }),
                            cancelled,
                        )
                        .await
                        {
                            if let Some(arr) = dl["downloads"].as_array() {
                                for d in arr {
                                    if d["state"].as_str() == Some("complete") && d["exists"] != false {
                                        if let Some(p) = d["path"].as_str().filter(|s| !s.is_empty()) {
                                            extra_files.push(PathBuf::from(p));
                                        }
                                    }
                                }
                            }
                        }
                        *files = upload_files_with_allowlist(root, files, &extra_dirs, &extra_files)?;
                    }
                }
            }
            Step::Wait { .. }
            | Step::WaitUntil { .. }
            | Step::Expect { .. }
            | Step::CollectList { .. }
            | Step::Dismiss
            | Step::Dialog { .. } => {}
        }
        steps.push(step);
    }
    fold_wait_before_wait_until(&mut steps);

    let expect_state = if uses_raw_coords {
        prev_snap.as_ref().map(|s| {
            json!({
                "url": s.url,
                "scrollX": s.scroll[0],
                "scrollY": s.scroll[1],
                "vw": s.viewport[0],
                "vh": s.viewport[1],
            })
        })
    } else {
        None
    };

    let clipboard_before = if !headless && !is_background {
        crate::clipboard::sequence()
    } else {
        0
    };
    let (want_shot, mut is_auto) = parse_screenshot_arg(args.get("screenshot"), true);
    if is_auto && (uses_raw_coords || needs_visual_step) {
        is_auto = false;
    }
    let view_opts = ViewOptions {
        screenshot: want_shot,
        screenshot_auto: is_auto,
        prev_url: prev_snap.as_ref().map(|s| s.url.clone()),
        prev_overlay: prev_snap.as_ref().is_some_and(|s| s.overlay_open),
        has_prev_shot: prev_snap.as_ref().is_some_and(|s| s.mapping.is_some()),
        background: is_background,
        ..Default::default()
    };

    let mode = if headless { "headless" } else { "real" };
    // Probe foreground window (<0.2ms read-only Win32) before & after headed real-Chrome act
    // (including on timeout or frozen renderer!) to guarantee native OS dialog / Jianlai handoffs!
    let mut fg_before: Option<Value> = None;
    let mut fg_after: Option<Value> = None;
    let before_url_for_taint = prev_snap.as_ref().map(|s| s.url.as_str()).unwrap_or_default();
    let mut lease_slot = lease;
    let mut retried_stale = false;
    let mut act_res: RawActResult = loop {
        let tab_mutex = state.lock_for(mode, &tag);
        let _guard = tab_mutex.lock().await;
        if !headless && !is_background {
            fg_before = crate::jianlai::foreground_window_summary();
        }
        // Isolated CDP execution inside the tab: never abort on OS user mouse/keyboard activity
        // elsewhere on Windows; only explicit turn cancellation (`cancelled`) aborts in-flight RPC.
        // Clicks go directly to the requested target (no implicit pre-dismiss blank-click detour;
        // use explicit `op="dismiss"` when closing overlays).
        let attempt = dispatch_act_rpc(
            app, state, skey, root, owner, headless, is_background, &tag,
            &steps, Some(&view_opts), expect_state.as_ref(), cancelled,
        )
        .await;
        match attempt {
            Ok(parsed) => {
                // Release physical desktop lock immediately after act RPC completes so Jianlai can take over in 0ms!
                drop(lease_slot.take());
                if !headless && !is_background {
                    fg_after = crate::jianlai::foreground_window_summary();
                }
                break parsed;
            }
            Err(err) if !retried_stale && is_stale_tab_error(&err) => {
                // `resolveTag` runs before any step executes -> zero side effects; safely recover stale tag!
                retried_stale = true;
                drop(_guard);
                match try_recover_stale_tab(app, state, skey, owner, headless, &tag, err, true, cancelled).await {
                    Ok(new_tag) => {
                        tag = new_tag;
                        continue;
                    }
                    Err(rich_err) => {
                        drop(lease_slot.take());
                        crate::tool_experience::taint_trail("chrome", skey, before_url_for_taint);
                        return Err(rich_err);
                    }
                }
            }
            Err(err) => {
                drop(lease_slot.take());
                crate::tool_experience::taint_trail("chrome", skey, before_url_for_taint);
                // C-01 + SceneBus: Even if ext_ws timed out (e.g. renderer frozen by window.print() / native OS modal /
                // same-PID Chrome permission/WebAuthn sheet), probe foreground_window_summary() AND scan_browser_native_overlays()!
                if !headless && !is_background {
                    let fg_err = crate::jianlai::foreground_window_summary();
                    let b_pid = extract_browser_pid(fg_before.as_ref())
                        .or_else(|| extract_browser_pid(fg_err.as_ref()));
                    let overlays = scan_native_overlays_async(b_pid).await;
                    let mut h_opt = detect_chrome_handoff(
                        fg_before.as_ref(),
                        fg_err.as_ref(),
                        std::process::id(),
                    );
                    enrich_or_promote_overlay_handoff(
                        &mut h_opt,
                        &overlays,
                        true,
                        fg_err.as_ref(),
                    );
                    if let Some(h) = h_opt {
                        let mut frozen_out = json!({
                            "ok": false,
                            "tab": tag,
                            "completed": 0,
                            "rendererFrozen": true,
                            "error": format!("{err}（检测到系统原生窗口/浏览器气泡已接管，请切用剑来继续操作）"),
                            "handoff": h.clone(),
                            "delta": { "changed": true, "rendererFrozen": true, "handoff": h }
                        });
                        if !overlays.is_empty() {
                            frozen_out["nativeOverlays"] = json!(overlays.clone());
                            frozen_out["delta"]["nativeOverlays"] = json!(overlays);
                        }
                        return Ok(frozen_out);
                    }
                }
                return Err(err);
            }
        }
    };
    let browser_pid = extract_browser_pid(fg_before.as_ref())
        .or_else(|| extract_browser_pid(fg_after.as_ref()));
    let mut handoff = (!headless && !is_background)
        .then(|| detect_chrome_handoff(fg_before.as_ref(), fg_after.as_ref(), std::process::id()))
        .flatten();

    // Claim every popup tab spawned by this session's action so none can leak or orphan.
    if headless {
        for opened in &act_res.opened_tabs {
            cdp_direct::claim_tab(app, owner, &opened.tag);
        }
    }
    // If a single controllable popup tab opened, automatically bind the session to it!
    let final_tag = if act_res.opened_tabs.len() == 1 && act_res.opened_tabs[0].controllable {
        let new_tag = act_res.opened_tabs[0].tag.clone();
        let epoch = if headless { cdp_direct::headless_epoch(app) } else { 0 };
        bind_tab(state, skey, &new_tag, epoch);
        if headless {
            cdp_direct::mark_active_tab(app, owner, &new_tag);
        }
        new_tag
    } else {
        tag.clone()
    };

    let mut out = json!({
        "ok": act_res.ok,
        "tab": final_tag,
        "completed": act_res.completed,
        "actions": act_res.actions,
        "actionMs": act_res.action_ms,
    });
    if let Some(err) = act_res.error {
        out["error"] = json!(err);
    }
    if let Some(ref dlg) = act_res.dialog {
        out["dialog"] = dlg.clone();
    }
    if let Some(ref fc) = act_res.file_chooser {
        out["fileChooser"] = fc.clone();
    }
    if let Some(v) = act_res.verified {
        out["verified"] = json!(v);
    }
    if !act_res.expect_results.is_empty() {
        out["expectResults"] = json!(act_res.expect_results);
    }
    if let Some(coll) = act_res.collected.take() {
        let serialized = serde_json::to_string(&coll).unwrap_or_default();
        if serialized.len() > LIST_SPILL_BYTES {
            match spill_json_file(app, owner, "list", &serialized) {
                Ok(path) => {
                    let sample: Vec<Value> = coll["items"]
                        .as_array()
                        .map(|a| a.iter().take(10).cloned().collect())
                        .unwrap_or_default();
                    let scrolls_val = coll
                        .get("scrollsDone")
                        .or_else(|| coll.get("scrolls"))
                        .cloned()
                        .unwrap_or_else(|| json!(0));
                    out["collected"] = json!({
                        "totalCollected": coll["totalCollected"],
                        "scrolls": scrolls_val,
                        "scrollsDone": scrolls_val,
                        "reachedEnd": coll["reachedEnd"],
                        "truncated": true,
                        "bytes": serialized.len(),
                        "filePath": path,
                        "sample": sample,
                    });
                }
                Err(_) => out["collected"] = coll,
            }
        } else {
            out["collected"] = coll;
        }
    }
    if let Some(notes) = args.get("notes").filter(|v| !v.is_null()) {
        out["notes"] = notes.clone();
    }
    if !act_res.opened_tabs.is_empty() {
        out["openedTabs"] = json!(compact_tabs(&act_res.opened_tabs));
    }
    if act_res.renderer_frozen {
        out["rendererFrozen"] = json!(true);
    }
    if let Some(d) = act_res.dismissed {
        out["dismissed"] = json!(d);
    }
    if let Some(status) = act_res.action_receipts.iter().rev()
        .find_map(|r| r["inputVerification"].as_str())
    {
        out["inputVerification"] = json!(status);
        if status == "unconfirmed" {
            out["recoveryHint"] = json!("输入可能已生效，请先核对目标框和已完成步骤，勿重复输入或直接提交。");
        }
    }
    if !act_res.ok && !act_res.action_receipts.is_empty() {
        out["actionReceipts"] = json!(act_res.action_receipts);
    }
    if let Some(ref h) = handoff {
        out["handoff"] = h.clone();
    }
    if let Some(copied) = act_res
        .clipboard
        .take()
        .or_else(|| (!headless && !is_background).then(|| crate::clipboard::copied_since(clipboard_before)).flatten())
    {
        out["clipboard"] = copied;
    }

    // Record semantic steps into site experience auto-trail.
    let before_url = prev_snap.as_ref().map(|s| s.url.as_str()).unwrap_or_default();
    let trail_steps: Vec<String> = steps[..act_res.completed.min(steps.len())]
        .iter()
        .filter_map(|st| trail_step(prev_snap.as_ref().map(|s| s.items.as_slice()).unwrap_or(&[]), st))
        .collect();

    if let Some(mut raw_view) = act_res.view {
        enrich_headed_raw_view(&mut raw_view, headless, is_background, browser_pid);
        let after_url = raw_view.url.clone();
        let after_title = raw_view.title.clone();
        let after_overlay_open = raw_view.overlay.is_some();
        let after_overlay_sig = extract_overlay_sig(raw_view.overlay.as_ref());
        let after_focused = raw_view.focused.clone();
        let after_dialog = raw_view.dialog.clone().or_else(|| act_res.dialog.clone());
        let after_fc = raw_view.file_chooser.clone().or_else(|| act_res.file_chooser.clone());
        let after_item_sig = items_signature(&raw_view.items);
        let after_scroll_y = raw_view.scroll[1];
        let after_scroll_x = raw_view.scroll[0];
        let mut shot_taken = raw_view.screenshot_b64.is_some() || raw_view.screenshot_bytes.is_some();

        let url_changed = prev_snap.as_ref().is_some_and(|p| p.url != after_url);
        let scroll_changed = prev_snap.as_ref().is_some_and(|p| {
            (p.scroll[0] - after_scroll_x).abs() > 2.0 || (p.scroll[1] - after_scroll_y).abs() > 2.0
        });
        let overlay_changed = prev_snap.as_ref().is_some_and(|p| {
            overlay_sig_changed(
                p.overlay_open,
                p.overlay_sig.as_ref(),
                after_overlay_open,
                after_overlay_sig.as_ref(),
            )
        });
        let items_changed = prev_snap.as_ref().is_none_or(|p| p.item_sig != after_item_sig);
        let text_changed = prev_snap.as_ref().is_some_and(|p| p.text_sig != page_text_signature(&raw_view.text));

        // If screenshot="auto" skipped the shot, and the action failed, stalled, or assertion failed -> capture visual fallback!
        let pre_changed = url_changed
            || scroll_changed
            || overlay_changed
            || items_changed
            || text_changed
            || after_dialog.is_some()
            || after_fc.is_some()
            || handoff.is_some()
            || !act_res.opened_tabs.is_empty();
        if !act_res.renderer_frozen && is_auto && !shot_taken && (!act_res.ok || !pre_changed
            || act_res.verified == Some(false) || out["inputVerification"] == "unconfirmed")
        {
            let fallback_opts = ViewOptions { screenshot: true, background: is_background, ..Default::default() };
            let fallback_mutex = state.lock_for(mode, &final_tag);
            let fallback_view = {
                let _guard = fallback_mutex.lock().await;
                fetch_raw_view_locked(app, headless, &final_tag, &fallback_opts, cancelled).await
            };
            if let Some(mut fv) = fallback_view {
                enrich_headed_raw_view(&mut fv, headless, is_background, browser_pid);
                raw_view = fv;
                shot_taken = raw_view.screenshot_b64.is_some() || raw_view.screenshot_bytes.is_some();
            }
        }

        if act_res.ok
            && !act_res.renderer_frozen
            && act_res.opened_tabs.is_empty()
            && after_dialog.is_none()
            && raw_view.dialog.is_none()
        {
            let final_overlay_open = raw_view.overlay.is_some();
            let final_overlay_sig = extract_overlay_sig(raw_view.overlay.as_ref());
            let (prev_ov_open, prev_ov_sig) = prev_snap
                .as_ref()
                .map(|p| (p.overlay_open, p.overlay_sig.as_ref()))
                .unwrap_or((false, None));
            if reconcile_trailing_dismiss_log(
                &steps,
                act_res.completed,
                &mut act_res.actions,
                &mut act_res.dismissed,
                prev_ov_open,
                prev_ov_sig,
                final_overlay_open,
                final_overlay_sig.as_ref(),
            ) {
                out["actions"] = json!(act_res.actions);
                if let Some(d) = act_res.dismissed {
                    out["dismissed"] = json!(d);
                }
            }
        }

        let use_diff = is_auto && !shot_taken && act_res.ok && act_res.verified != Some(false)
            && out["inputVerification"] != "unconfirmed"
            && raw_view.loading_hint.is_none() && raw_view.overlay.is_none() && handoff.is_none()
            && raw_view.file_chooser.is_none() && raw_view.dialog.is_none() && !url_changed
            && !scroll_changed && !overlay_changed && act_res.opened_tabs.is_empty()
            && prev_snap.as_ref().is_some_and(|p| p.compact_turns < 2);
        let fv = format_view_opts_with_steps_async(
            app,
            state,
            skey,
            owner,
            &final_tag,
            raw_view,
            true,
            true,
            use_diff,
            true,
        )
        .await?;
        let shot_unchanged = fv.shot_unchanged;
        merge_object(&mut out, fv.out);

        // Structured post-action delta: when screenshot=false (shot_taken=false), never falsely claim visual_changed!
        let visual_changed = shot_taken && !shot_unchanged;
        let base_changed = url_changed
            || scroll_changed
            || overlay_changed
            || items_changed
            || text_changed
            || visual_changed
            || !fv.enabled_actions.is_empty()
            || after_dialog.is_some()
            || after_fc.is_some()
            || handoff.is_some()
            || !act_res.opened_tabs.is_empty();

        // SceneBus 2–6ms native overlay scan on Real Chrome when frozen, stalled/unchanged, or foreground/dialog shifted!
        let native_overlays = if !headless
            && !is_background
            && should_scan_native_overlays(
                act_res.renderer_frozen,
                act_res.ok,
                base_changed,
                handoff.is_some(),
                fg_before.as_ref(),
                fg_after.as_ref(),
            ) {
            let scanned = scan_native_overlays_async(browser_pid).await;
            enrich_or_promote_overlay_handoff(
                &mut handoff,
                &scanned,
                act_res.renderer_frozen || !act_res.ok || !base_changed,
                fg_after.as_ref(),
            );
            scanned
        } else {
            Vec::new()
        };

        let changed = base_changed || handoff.is_some() || !native_overlays.is_empty();
        let mut delta = json!({
            "changed": changed,
            "urlChanged": url_changed,
            "scrollChanged": scroll_changed,
            "overlayChanged": overlay_changed,
        });
        if act_res.renderer_frozen {
            delta["rendererFrozen"] = json!(true);
        }
        if text_changed { delta["textChanged"] = json!(true); }
        if let Some(f) = after_focused {
            delta["focus"] = f;
        }
        if let Some(d) = after_dialog {
            delta["dialog"] = d;
        }
        if let Some(fc) = after_fc {
            delta["fileChooser"] = fc;
        }
        if let Some(ref h) = handoff {
            out["handoff"] = h.clone();
            delta["handoff"] = h.clone();
        }
        if !native_overlays.is_empty() {
            out["nativeOverlays"] = json!(native_overlays.clone());
            delta["nativeOverlays"] = json!(native_overlays);
        }
        if !fv.enabled_actions.is_empty() {
            delta["enabledActions"] = json!(fv.enabled_actions);
        }
        if !act_res.ok || !changed {
            if let Some(ref errs) = act_res.recent_errors {
                delta["recentErrors"] = errs.clone();
            }
        }
        out["delta"] = delta;

        let has_error = out.get("error").is_some_and(|v| !v.is_null());
        let status_str = out.get("status").and_then(Value::as_str);
        if should_taint_auto_trail(
            act_res.ok,
            has_error || out["inputVerification"] == "unconfirmed",
            status_str,
            act_res.verified,
            act_res.renderer_frozen,
            &steps,
            act_res.completed,
            url_changed,
        ) {
            if !before_url.is_empty() {
                crate::tool_experience::taint_trail("chrome", skey, before_url);
            }
            if !after_url.is_empty() && after_url != before_url {
                crate::tool_experience::taint_trail("chrome", skey, &after_url);
            }
        } else if !trail_steps.is_empty() {
            crate::tool_experience::record("chrome", skey, before_url, &after_url, &after_title, trail_steps);
        }
    } else if !act_res.ok || handoff.is_some() || act_res.renderer_frozen {
        if !act_res.ok || act_res.renderer_frozen || out.get("error").is_some_and(|v| !v.is_null()) {
            crate::tool_experience::taint_trail("chrome", skey, before_url);
        }
        let native_overlays = if !headless && !is_background {
            let scanned = scan_native_overlays_async(browser_pid).await;
            enrich_or_promote_overlay_handoff(&mut handoff, &scanned, true, fg_after.as_ref());
            scanned
        } else {
            Vec::new()
        };
        let mut delta = json!({
            "changed": handoff.is_some() || act_res.renderer_frozen || !native_overlays.is_empty(),
        });
        if act_res.renderer_frozen {
            delta["rendererFrozen"] = json!(true);
        }
        if let Some(h) = handoff {
            out["handoff"] = h.clone();
            delta["handoff"] = h;
        }
        if !native_overlays.is_empty() {
            out["nativeOverlays"] = json!(native_overlays.clone());
            delta["nativeOverlays"] = json!(native_overlays);
        }
        if let Some(ref errs) = act_res.recent_errors {
            delta["recentErrors"] = errs.clone();
        }
        out["delta"] = delta;
    }

    let rust_ms = (act_wall_started.elapsed().as_millis() as u64).saturating_sub(act_res.action_ms);
    out["rustMs"] = json!(rust_ms);

    Ok(out)
}

async fn exec_eval(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let mut tag = resolve_or_auto_bind_tab(
        app,
        state,
        skey,
        owner,
        headless,
        args["tab"].as_str(),
        cur_epoch,
        true,
        cancelled,
    )
    .await?;
    bind_tab(state, skey, &tag, cur_epoch.unwrap_or(0));
    let code = args["code"].as_str().ok_or("缺少 code")?;
    let frame_id = args["frameId"].as_str();
    let element_id = args["elementId"].as_u64().map(|n| n as u32);
    let with_view = args["view"].as_bool().unwrap_or(false);
    let mode = if headless { "headless" } else { "real" };

    let mut retried = false;
    let (mut res, raw_opt) = loop {
        let tab_mutex = state.lock_for(mode, &tag);
        let attempt = {
            let _guard = tab_mutex.lock().await;
            if headless || cdp_attached::is_tag(&tag) {
                let client = direct_for_tab(app, owner, headless, &tag).await?;
                let epoch = cdp_direct::headless_epoch(app);
                let out = client
                    .eval_with_options(&tag, code, frame_id, element_id, with_view, cancelled)
                    .await
                    .map(|mut res| {
                        res["tab"] = json!(tag);
                        let raw_opt = res
                            .as_object_mut()
                            .and_then(|o| o.remove("rawView"))
                            .and_then(|v| serde_json::from_value::<RawView>(v).ok());
                        (res, raw_opt)
                    });
                if headless && out.is_ok() {
                    bind_tab(state, skey, &tag, epoch);
                    cdp_direct::mark_active_tab(app, owner, &tag);
                }
                out
            } else {
                let mut payload = json!({ "tabTag": tag, "code": code, "withView": with_view });
                if let Some(fid) = frame_id {
                    payload["frameId"] = json!(fid);
                }
                if let Some(eid) = element_id {
                    payload["elementId"] = json!(eid);
                }
                ext_ws::request_with_binary_cancellable(app, "eval", payload, cancelled)
                    .await
                    .map(|(mut res, bin)| {
                        res["tab"] = json!(tag);
                        let raw_opt = res
                            .as_object_mut()
                            .and_then(|o| o.remove("view"))
                            .and_then(|v| serde_json::from_value::<RawView>(v).ok())
                            .map(|mut rv| {
                                if bin.is_some() {
                                    rv.screenshot_bytes = bin;
                                }
                                rv
                            });
                        (res, raw_opt)
                    })
            }
        };
        match attempt {
            Ok(pair) => break pair,
            Err(err) if !retried && is_stale_tab_error(&err) => {
                retried = true;
                tag = try_recover_stale_tab(app, state, skey, owner, headless, &tag, err, true, cancelled).await?;
            }
            Err(err) => return Err(err),
        }
    };

    // Auto-spill large eval results (> 64KB) to a temp JSON file so LLM context never blows up!
    if res["ok"] == true {
        if let Some(val) = res.get("value") {
            let serialized = serde_json::to_string(val).unwrap_or_default();
            if serialized.len() > EVAL_SPILL_BYTES {
                if let Ok(path) = spill_json_file(app, owner, "eval", &serialized) {
                    let preview: String = serialized.chars().take(1000).collect();
                    if let Some(obj) = res.as_object_mut() {
                        obj.remove("value");
                        obj.remove("jsonBytes");
                        obj.insert("truncated".into(), json!(true));
                        obj.insert("bytes".into(), json!(serialized.len()));
                        obj.insert("filePath".into(), json!(path));
                        obj.insert("preview".into(), json!(preview));
                    }
                }
            } else if let Some(obj) = res.as_object_mut() {
                obj.remove("jsonBytes");
            }
        }
    }

    if let Some(mut raw) = raw_opt {
        enrich_headed_raw_view(&mut raw, headless, false, None);
        let (formatted, _) = format_view_opts_async(app, state, skey, owner, &tag, raw, true, true, false).await?;
        merge_object(&mut res, formatted);
    }
    Ok(res)
}

async fn exec_debug(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    headless: bool,
    args: &Value,
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let kind = args["kind"].as_str().unwrap_or("console");
    if kind == "downloads" {
        if headless {
            let client = cdp_direct::ensure_headless(app).await?;
            return Ok(client.list_downloads(args["downloadId"].as_str(), args["since"].as_i64()));
        }
        let bound = bound_tab_for(state, skey, None);
        let tag = args["tab"].as_str().or(bound.as_deref());
        if let Some(tag) = tag.filter(|t| cdp_attached::is_tag(t)) {
            let client = cdp_attached::for_tab(app, tag)?;
            return Ok(client.list_downloads(args["downloadId"].as_str(), args["since"].as_i64()));
        }
        if let Some(client) = cdp_attached::current(app).filter(|_| tag.is_none()) {
            return Ok(client.list_downloads(args["downloadId"].as_str(), args["since"].as_i64()));
        }
        return ext_ws::request_cancellable(
            app,
            "downloads",
            json!({ "downloadId": args.get("downloadId"), "since": args.get("since") }),
            cancelled,
        )
        .await;
    }
    let cur_epoch = headless.then(|| cdp_direct::headless_epoch(app));
    let mut tag = resolve_or_auto_bind_tab(
        app,
        state,
        skey,
        owner,
        headless,
        args["tab"].as_str(),
        cur_epoch,
        true,
        cancelled,
    )
    .await?;
    let mode = if headless { "headless" } else { "real" };
    let mut retried = false;
    loop {
        let tab_mutex = state.lock_for(mode, &tag);
        let attempt = {
            let _guard = tab_mutex.lock().await;
            if headless || cdp_attached::is_tag(&tag) {
                let client = direct_for_tab(app, owner, headless, &tag).await?;
                client
                    .debug(
                        &tag,
                        kind,
                        args["query"].as_str(),
                        args["level"].as_str(),
                        args["limit"].as_u64().unwrap_or(100) as usize,
                        args["requestId"].as_str(),
                        args["clear"] == true,
                    )
                    .await
            } else {
                ext_ws::request_cancellable(
                    app,
                    "debug",
                    json!({
                        "tabTag": tag,
                        "kind": kind,
                        "query": args.get("query"),
                        "level": args.get("level"),
                        "limit": args.get("limit"),
                        "requestId": args.get("requestId"),
                        "clear": args.get("clear"),
                    }),
                    cancelled,
                )
                .await
            }
        };
        match attempt {
            Ok(mut v) => {
                maybe_rank_debug_network_response(
                    &mut v,
                    kind,
                    args["query"].as_str(),
                    args["level"].as_str(),
                    args["limit"].as_u64().unwrap_or(100) as usize,
                    args["requestId"].as_str(),
                );
                return Ok(v);
            }
            Err(err) if !retried && is_stale_tab_error(&err) => {
                retried = true;
                tag = try_recover_stale_tab(app, state, skey, owner, headless, &tag, err, true, cancelled).await?;
            }
            Err(err) => return Err(err),
        }
    }
}

fn maybe_rank_debug_network_response(
    res: &mut Value,
    kind: &str,
    query: Option<&str>,
    level: Option<&str>,
    limit: usize,
    request_id: Option<&str>,
) {
    if kind == "console" || request_id.is_some() {
        return;
    }
    let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(net_obj) = res.get("network").and_then(Value::as_object) else {
        return;
    };
    if net_obj.contains_key("rawTotal") || net_obj.contains_key("queryOnlyFallback") {
        return;
    }
    let Some(items) = net_obj.get("items").and_then(Value::as_array) else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let refs: Vec<&Value> = items.iter().collect();
    let ranked = cdp_direct::filter_and_rank_network_entries(&refs, Some(q), level, limit);
    if ranked.get("rawTotal").is_some() || ranked.get("queryOnlyFallback").is_some() {
        res["network"] = ranked;
    }
}

async fn execute_experience(app: &AppHandle, skey: &str, args: &Value) -> Result<Value, String> {
    let action = args["action"].as_str().ok_or("缺少 action")?;
    let op = match action {
        "search" => "experience_search",
        "save" => "experience_save",
        "feedback" => "experience_feedback",
        _ => return Err(format!("未知经验动作：{action}")),
    };
    let mut exp = args.clone();
    if let Some(o) = exp.as_object_mut() {
        o.remove("action");
        o.remove("tab");
        o.remove("snapshotId");
        if let Some(id) = o.remove("routeId") {
            o.insert("id".into(), id);
        }
        if op == "experience_save" {
            o.insert("outcome".into(), json!("success"));
        } else if op == "experience_feedback" && o.get("outcome").and_then(Value::as_str) == Some("failed") {
            // Backward-compatible mapping for tool_experience::execute (accepts success/transient/precondition/invalid)
            o.insert("outcome".into(), json!("invalid"));
        }
    }
    let mut wrapped = json!({ "operation": op, "experience": exp });

    // Jianpu recording save path
    if let Some(rec_id) = args["recordingId"].as_str().filter(|s| !s.is_empty()).map(str::to_string) {
        if op != "experience_save" {
            return Err("recordingId 仅用于 save".into());
        }
        let scope = args["scope"].as_str().unwrap_or_default().to_string();
        let skey = skey.to_string();
        return tokio::task::spawn_blocking(move || {
            let observed = crate::jianpu::scope_of(&rec_id, "chrome", &scope)?;
            wrapped["snapshotId"] = json!(format!("{}{rec_id}", crate::tool_experience::DEMO));
            let result = crate::tool_experience::execute(
                &crate::tool_experience::dir(),
                "chrome",
                &skey,
                &wrapped,
                Some(&observed),
            )?;
            if let Some(route) = result["experience"]["id"].as_str() {
                crate::jianpu::link_route(&rec_id, route);
            }
            Ok(result)
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    let observed_origin = if op == "experience_search" {
        None
    } else {
        let state = app.state::<EngineState>();
        let tag = resolve_tab(&state, skey, args["tab"].as_str(), None)?;
        let snap = state
            .get_snapshot(&format!("{skey}:{tag}"))
            .ok_or("保存或反馈经验前需先查看该标签页（180秒内）")?;
        wrapped["snapshotId"] = json!(args["snapshotId"].as_str().unwrap_or(&snap.id));
        let parsed = tauri::Url::parse(&snap.url).map_err(|e| e.to_string())?;
        Some(parsed.origin().ascii_serialization())
    };

    let skey = skey.to_string();
    if op == "experience_save" {
        return crate::tool_experience::execute_async(
            &crate::tool_experience::dir(),
            "chrome",
            &skey,
            &wrapped,
            observed_origin.as_deref(),
        );
    }
    tokio::task::spawn_blocking(move || {
        crate::tool_experience::execute(
            &crate::tool_experience::dir(),
            "chrome",
            &skey,
            &wrapped,
            observed_origin.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[allow(clippy::too_many_arguments)]
async fn format_view_opts_async(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    tag: &str,
    raw: RawView,
    draw_som: bool,
    track_stream: bool,
    diff_mode: bool,
) -> Result<(Value, bool), String> {
    let fv = format_view_opts_with_steps_async(
        app,
        state,
        skey,
        owner,
        tag,
        raw,
        draw_som,
        track_stream,
        diff_mode,
        false,
    )
    .await?;
    Ok((fv.out, fv.shot_unchanged))
}

#[allow(clippy::too_many_arguments)]
async fn format_view_opts_with_steps_async(
    app: &AppHandle,
    state: &EngineState,
    skey: &str,
    owner: &str,
    tag: &str,
    raw: RawView,
    draw_som: bool,
    track_stream: bool,
    diff_mode: bool,
    record_enabled_actions: bool,
) -> Result<FormattedView, String> {
    let snap_id = uuid::Uuid::new_v4().to_string();
    let css_w = raw.viewport[0].max(1.0);
    let css_h = raw.viewport[1].max(1.0);
    let snap_key = format!("{skey}:{tag}");
    let prev_snap = state.get_snapshot(&snap_key);
    let prev_delivered = prev_snap.as_ref().and_then(|s| s.delivered.clone());
    let prev_cursor = prev_snap.as_ref().and_then(|s| s.cursor);

    // Build SoM boxes from visible items
    let som_boxes: Vec<SomBox> = raw
        .items
        .iter()
        .filter_map(|it| {
            let id = it["id"].as_u64()? as u32;
            let r = it["rect"].as_array()?;
            if r.len() != 4 { return None; }
            Some(SomBox {
                id,
                rect: [
                    r[0].as_f64().unwrap_or(0.0),
                    r[1].as_f64().unwrap_or(0.0),
                    r[2].as_f64().unwrap_or(0.0),
                    r[3].as_f64().unwrap_or(0.0),
                ],
            })
        })
        .collect();

    let crop_css = raw.zoom_css.map(|r| (r[0], r[1], r[2], r[3]));
    let is_zoomed = crop_css.is_some() || raw.zoom_clipped.is_some();
    let full_viewport_css = raw
        .visual_viewport
        .map(|v| (v[0], v[1], v[2].max(1.0), v[3].max(1.0)))
        .unwrap_or((0.0, 0.0, css_w, css_h));
    let base_css = raw
        .zoom_clipped
        .map(|z| (z[0], z[1], z[2].max(1.0), z[3].max(1.0)))
        .unwrap_or(full_viewport_css);
    let mut shot_mapping: Option<ShotMapping> = None;
    let mut new_delivered: Option<crate::visual_guard::Delivered> = None;
    let mut shot_error = raw.screenshot_error.clone();
    let mut images_val = Vec::new();
    let mut shot_unchanged = false;
    let curr_cursor = raw.cursor;
    let image_id = format!("{snap_id}-0");

    // Offload JPEG decode/resize/SoM/encode to blocking pool (outside any tab lock!).
    // Prefer zero-base64 raw binary bytes when received over WS binary frames!
    let shot_input = if let Some(bytes) = raw.screenshot_bytes.clone() {
        Some(Err(bytes))
    } else {
        raw.screenshot_b64.clone().map(Ok)
    };
    if let Some(src) = shot_input {
        let out_path = shot_dir(app, owner).join(&snap_id);
        let stream = (track_stream && !is_zoomed).then(|| format!("{tag}:viewport"));
        let mut entry = json!({
            "imageId": image_id,
            "snapshotId": snap_id,
        });
        let prev_clone = prev_delivered.clone();
        let boxes_clone = som_boxes;
        let blocked = tokio::task::spawn_blocking(move || {
            let res = match src {
                Ok(b64) => process_screenshot_with_guard_cursors(
                    &b64,
                    base_css,
                    crop_css,
                    is_zoomed,
                    &boxes_clone,
                    draw_som,
                    &out_path,
                    &mut entry,
                    prev_clone.as_ref(),
                    stream,
                    (prev_cursor, curr_cursor),
                ),
                Err(bytes) => process_screenshot_bytes_with_guard_cursors(
                    &bytes,
                    base_css,
                    crop_css,
                    is_zoomed,
                    &boxes_clone,
                    draw_som,
                    &out_path,
                    &mut entry,
                    prev_clone.as_ref(),
                    stream,
                    (prev_cursor, curr_cursor),
                ),
            };
            (res, entry)
        })
        .await
        .map_err(|e| format!("截图处理线程异常：{e}"))?;
        let (res, entry) = blocked;
        match res {
            Ok((m, deliv)) => {
                shot_unchanged = entry["unchanged"] == true;
                images_val.push(entry);
                shot_mapping = Some(m);
                new_delivered = deliv;
            }
            Err(err) => shot_error = Some(err),
        }
    }

    // Bind TabSnapshot.scroll strictly to top-frame raw.scroll so iframe scrolling never triggers false top-frame stale-coord aborts (C-03)!
    let scroll_for_snap = raw.scroll;
    let now = Instant::now();
    let zoom_crop_mapping = is_zoomed.then(|| shot_mapping.clone()).flatten();
    let merged = merge_snapshot_mappings(
        prev_snap.as_ref(),
        &snap_id,
        &image_id,
        shot_mapping,
        is_zoomed,
        &raw.url,
        raw.viewport,
        scroll_for_snap,
        full_viewport_css,
        now,
    );
    // Attach parent-safe zoom metadata to `images[0]` (read by `lyra/provider.rs::screenshot_caption`);
    // omit duplicate top-level copies which `lyra/tools.rs::KEEP_KEYS` drops anyway.
    if let Some(first_img) = images_val.first_mut().and_then(Value::as_object_mut) {
        if let Some(ref pid) = merged.zoom_parent_snapshot_id {
            first_img.insert("parentSnapshotId".into(), json!(pid));
        }
        if let Some(pr) = merged.parent_rect {
            first_img.insert("parentRect".into(), json!(pr));
        }
        if let Some(ref notice) = merged.zoom_notice {
            first_img.insert("zoomNotice".into(), json!(notice));
        }
    }
    // Elements @(x,y), overlay.outsidePoint, cursor, and viewport stay in the default
    // full-viewport parent coordinate space whenever a parent mapping exists!
    let coord_mapping = merged.parent_mapping.as_ref().or(zoom_crop_mapping.as_ref());

    // Format compact element lines with exact screenshot-pixel @(x, y) coordinates!
    let mut lines = Vec::with_capacity(raw.items.len());
    let mut item_lines: Vec<(u32, String)> = Vec::with_capacity(raw.items.len());
    for it in &raw.items {
        let id = it["id"].as_u64().unwrap_or(0) as u32;
        let role = it["role"].as_str().unwrap_or("el");
        let name = it["name"].as_str().unwrap_or_default();
        let cx = it["x"].as_f64().unwrap_or(0.0);
        let cy = it["y"].as_f64().unwrap_or(0.0);
        if is_zoomed {
            if let Some(m) = zoom_crop_mapping.as_ref() {
                let in_crop = it["rect"]
                    .as_array()
                    .filter(|r| r.len() == 4)
                    .map(|r| {
                        let rx = r[0].as_f64().unwrap_or(0.0);
                        let ry = r[1].as_f64().unwrap_or(0.0);
                        let rw = r[2].as_f64().unwrap_or(0.0);
                        let rh = r[3].as_f64().unwrap_or(0.0);
                        rx + rw > m.css_x
                            && rx < m.css_x + m.css_width
                            && ry + rh > m.css_y
                            && ry < m.css_y + m.css_height
                    })
                    .unwrap_or_else(|| {
                        cx >= m.css_x
                            && cx <= m.css_x + m.css_width
                            && cy >= m.css_y
                            && cy <= m.css_y + m.css_height
                    });
                if !in_crop {
                    continue;
                }
            }
        }
        let (px, py) = coord_mapping
            .map(|m| m.css_to_image(cx, cy))
            .unwrap_or((cx.round() as i32, cy.round() as i32));
        let mut line = format!("[{id}] {role} {}", json!(name));
        if let Some(val) = it["val"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!(" val={}", json!(val)));
        }
        if let Some(opts_arr) = it["opts"].as_array().filter(|a| !a.is_empty()) {
            line.push_str(&format!(" options={}", json!(opts_arr)));
        }
        if let Some(chk) = it["checked"].as_bool() {
            line.push_str(&format!(" checked={chk}"));
        }
        if let Some(exp) = it["expanded"].as_bool() {
            line.push_str(&format!(" expanded={exp}"));
        }
        if let Some(href) = it["href"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!(" href={}", json!(href)));
        }
        if let Some(cv) = it["canvas"].as_array() {
            line.push_str(&format!(" canvas={}x{}", cv.first().and_then(Value::as_u64).unwrap_or(0), cv.get(1).and_then(Value::as_u64).unwrap_or(0)));
        }
        if it["editable"] == true { line.push_str(" editable"); }
        if it["richEditor"] == true { line.push_str(" rich-editor"); }
        if it["picker"] == true { line.push_str(" picker"); }
        if it["disabled"] == true { line.push_str(" disabled"); }
        if it["scroll"] == true {
            if let Some(sy) = it["scrollY"].as_array().filter(|a| a.len() == 2) {
                let top = sy[0].as_i64().unwrap_or(0);
                let max = sy[1].as_i64().unwrap_or(0);
                if max > top + 20 {
                    line.push_str(&format!(" scroll={top}/{max}(↓more)"));
                } else {
                    line.push_str(&format!(" scroll={top}/{max}"));
                }
            } else {
                line.push_str(" scroll");
            }
        }
        if it["inOverlay"] == true { line.push_str(" [overlay]"); }
        if it["inView"] == false { line.push_str(" offscreen"); }
        line.push_str(&format!(" @({px},{py})"));
        item_lines.push((id, line.clone()));
        lines.push(line);
    }

    let overlay_sig = extract_overlay_sig(raw.overlay.as_ref());
    let curr_buttons = extract_button_states(&raw.items, scroll_for_snap[1]);
    let enabled_actions = if record_enabled_actions {
        prev_snap
            .as_ref()
            .map(|ps| collect_enabled_actions(&ps.url, &ps.buttons, &raw.url, &curr_buttons))
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let overlay_out = raw.overlay.map(|mut ov| {
        if let Some(m) = coord_mapping {
            if let Some(pt) = ov["outsidePoint"].as_array().filter(|a| a.len() == 2) {
                let (px, py) = m.css_to_image(pt[0].as_f64().unwrap_or(0.0), pt[1].as_f64().unwrap_or(0.0));
                ov["outsidePoint"] = json!([px, py]);
            }
            if let Some(pt) = ov["closePoint"].as_array().filter(|a| a.len() == 2) {
                let (px, py) = m.css_to_image(pt[0].as_f64().unwrap_or(0.0), pt[1].as_f64().unwrap_or(0.0));
                ov["closePoint"] = json!([px, py]);
            }
            if let Some(r) = ov["rect"].as_array().filter(|a| a.len() == 4) {
                let (x0, y0) = m.css_to_image(r[0].as_f64().unwrap_or(0.0), r[1].as_f64().unwrap_or(0.0));
                let (x1, y1) = m.css_to_image(
                    r[0].as_f64().unwrap_or(0.0) + r[2].as_f64().unwrap_or(0.0),
                    r[1].as_f64().unwrap_or(0.0) + r[3].as_f64().unwrap_or(0.0),
                );
                ov["rect"] = json!([x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]);
            }
        }
        if let Some(hint) = build_overlay_hint(&ov) {
            ov["hint"] = json!(hint);
        }
        ov
    });

    let cursor_img = raw.cursor.map(|[cx, cy]| {
        let (px, py) = coord_mapping
            .map(|m| m.css_to_image(cx, cy))
            .unwrap_or((cx.round() as i32, cy.round() as i32));
        json!([px, py])
    });

    let vp_out = merged
        .parent_mapping
        .as_ref()
        .map(|m| json!([m.pixel_width, m.pixel_height]))
        .unwrap_or_else(|| json!([css_w.round() as i32, css_h.round() as i32]));

    let overlay_open = overlay_out.is_some();
    let item_sig = items_signature(&raw.items);
    let compact = diff_mode && record_enabled_actions && !is_zoomed && !overlay_open;
    let skip_text = compact && prev_snap.as_ref().is_some_and(|p|
        compact_repeat_text(p, &raw.text, &raw.url, &scroll_for_snap));
    let same_url_prev_lines = prev_snap
        .as_ref()
        .filter(|ps| ps.url == raw.url && !ps.item_lines.is_empty())
        .map(|ps| (ps.item_lines.clone(), ps.scroll[1]));
    state.insert_snapshot(
        snap_key,
        TabSnapshot {
            owner_key: skey.to_string(),
            id: snap_id.clone(),
            url: raw.url.clone(),
            captured: now,
            last_used: now,
            viewport: raw.viewport,
            scroll: scroll_for_snap,
            cursor: raw.cursor,
            overlay_open,
            overlay_sig,
            item_sig,
            text_sig: page_text_signature(&raw.text),
            compact_turns: if compact { prev_snap.as_ref().map_or(1, |p| p.compact_turns.saturating_add(1)) } else { 0 },
            mapping: merged.parent_mapping,
            mapping_snapshot_id: merged.parent_snapshot_id,
            mapping_image_id: merged.parent_image_id,
            is_zoomed,
            zoom_history: merged.zoom_history,
            items: raw.items,
            item_lines: item_lines.clone(),
            buttons: curr_buttons,
            delivered: new_delivered.or(prev_delivered),
        },
    );

    let (scroll_y_out, scroll_total_out, scroll_hint) = if let Some(ref si) = raw.scroll_info {
        let y = si["y"].as_i64().unwrap_or(raw.scroll[1].round() as i64);
        let max_y = si["maxY"].as_i64().unwrap_or(0);
        let view_h = si["viewH"].as_i64().unwrap_or(css_h.round() as i64).max(1);
        let total_h = si["totalH"].as_i64().unwrap_or(raw.scroll[3].round() as i64);
        let more = si["moreBelow"].as_i64().unwrap_or((max_y - y).max(0));
        let hint = if more > 80 {
            let screens = (more as f64 / view_h as f64).max(0.2);
            match si["containerId"].as_u64() {
                Some(cid) => Some(format!("下方还有约 {screens:.1} 屏未显示（主滚动区 [{cid}]，y={y}/{max_y}，可用 op=\"scroll\" dy=600 向下查看完整表格/明细）")),
                None => Some(format!("下方还有约 {screens:.1} 屏未显示（y={y}/{max_y}，可用 op=\"scroll\" dy=600 向下查看完整内容）")),
            }
        } else {
            None
        };
        (y, total_h, hint)
    } else {
        (raw.scroll[1].round() as i64, raw.scroll[3].round() as i64, None)
    };

    let full_elements = lines.join("\n");
    let mut out = json!({
        "tab": tag,
        "snapshotId": snap_id,
        "url": raw.url,
        "title": raw.title,
        "viewport": vp_out,
        "scroll": [scroll_y_out, scroll_total_out],
        "elements": full_elements,
        "text": raw.text,
        "observeMs": raw.observe_ms,
    });
    if let Some(vsr) = raw.viewport_screen_rect {
        out["viewportScreenRect"] = json!(vsr);
    }
    if skip_text {
        out["text"] = json!("(页面文字与上次相同)");
        out["textUnchanged"] = json!(true);
    }
    if diff_mode {
        if let Some((prev_lines, prev_sy)) = same_url_prev_lines {
            match compute_elements_diff_with_scroll(&prev_lines, &item_lines, prev_sy, scroll_for_snap[1]) {
                None => {
                    out["elements"] = json!("(元素清单与上次相同，无变化)");
                    out["elementsUnchanged"] = json!(true);
                }
                Some(diff_str) if !diff_str.contains("more changes)") && diff_str.len() + 60 < full_elements.len() => {
                    out["elementsDiff"] = json!(diff_str);
                    out["elements"] = json!("(见 elementsDiff；其余未列出元素与上次相同，需全量清单传 diff=false)");
                }
                Some(diff_str) => {
                    out["elementsDiff"] = json!(diff_str);
                }
            }
        }
    }
    if let Some(hint) = scroll_hint {
        out["scrollHint"] = json!(hint);
    }
    if let Some(c) = cursor_img {
        out["cursor"] = c;
    }
    if let Some(f) = raw.focused {
        out["focused"] = f;
    }
    if let Some(ov) = overlay_out {
        out["overlay"] = ov;
    }
    if let Some(dlg) = raw.dialog {
        out["dialog"] = dlg;
    }
    if let Some(mut fc) = raw.file_chooser {
        if let Some(o) = fc.as_object_mut() {
            o.insert("hint".into(), json!("已拦截原生文件选择框（未弹出系统窗口）；请直接调用 browser_act(op=\"upload\", files=[...]) 传入文件路径完成上传"));
        }
        out["fileChooser"] = fc;
    }
    if let Some(mut ag) = raw.auth_gate {
        if let Some(o) = ag.as_object_mut() {
            o.insert("hint".into(), json!("检测到登录/人机校验/验证码拦截，严禁绕过验证码；请提示用户手动完成后再继续"));
        }
        out["authGate"] = ag;
    }
    if let Some(lh) = raw.loading_hint {
        out["loadingHint"] = lh;
    }
    if let Some(vg) = raw.virtual_grid {
        out["virtualGrid"] = vg;
    }
    if let Some(pi) = raw.pdf_info {
        out["pdfInfo"] = pi;
    }
    if !raw.frames.is_empty() {
        out["frames"] = json!(raw.frames);
    }
    if !images_val.is_empty() {
        out["images"] = json!(images_val);
    }
    if let Some(err) = shot_error {
        out["screenshotError"] = json!(err);
    }
    Ok(FormattedView {
        out,
        shot_unchanged,
        enabled_actions,
    })
}

fn map_point(mapping: Option<&ShotMapping>, px: f64, py: f64) -> Result<(f64, f64), String> {
    let Some(m) = mapping else {
        return Err("当前标签页缺少最新截图坐标映射（可能已过期、页面已跳转或上次未截图），请先调用 browser_view(screenshot=true) 再按截图像素坐标操作".into());
    };
    m.image_to_css(px, py)
}

fn compact_tabs(tabs: &[TabInfo]) -> Vec<Value> {
    tabs.iter()
        .map(|t| {
            let url: String = if t.url.chars().count() > 120 {
                format!("{}…", t.url.chars().take(120).collect::<String>())
            } else {
                t.url.clone()
            };
            let mut obj = json!({
                "tag": t.tag,
                "engine": if t.tag.starts_with('H') { "headless" } else { "real" },
                "title": t.title,
                "url": url,
            });
            if cdp_attached::is_tag(&t.tag) { obj["transport"] = json!("cdp"); }
            if t.active { obj["active"] = json!(true); }
            if t.incognito { obj["incognito"] = json!(true); }
            if t.loading { obj["loading"] = json!(true); }
            if !t.controllable { obj["controllable"] = json!(false); }
            obj
        })
        .collect()
}

fn merge_object(dst: &mut Value, src: Value) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in s {
            d.insert(k.clone(), v.clone());
        }
    }
}

fn trail_step(items: &[Value], step: &Step) -> Option<String> {
    let find = |id: u32| {
        items.iter().find(|i| i["id"].as_u64() == Some(id as u64)).map(|i| {
            let name = crate::tool_experience::step_name(i["name"].as_str().unwrap_or_default());
            let role = i["role"].as_str().unwrap_or("元素");
            if name.is_empty() { role.to_string() } else { format!("{role}「{name}」") }
        })
    };
    match step {
        Step::Click { id: Some(id), .. } => Some(format!("点击 {}", find(*id)?)),
        Step::Type { id: Some(id), .. } => Some(format!("填写 {}", find(*id)?)),
        Step::Press { key } => Some(format!("按 {key}")),
        Step::Dismiss => Some("点击空白处收起弹层".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_snap(owner: &str, id: &str, age_secs: u64) -> TabSnapshot {
        let now = Instant::now();
        let t = now.checked_sub(Duration::from_secs(age_secs)).unwrap_or(now);
        TabSnapshot {
            owner_key: owner.to_string(),
            id: id.to_string(),
            url: format!("https://example.com/{id}"),
            captured: t,
            last_used: t,
            viewport: [1500.0, 760.0, 1.0],
            scroll: [0.0, 0.0, 1500.0, 760.0],
            cursor: None,
            overlay_open: false,
            overlay_sig: None,
            item_sig: 1,
            text_sig: 0,
            compact_turns: 0,
            mapping: None,
            mapping_snapshot_id: None,
            mapping_image_id: None,
            is_zoomed: false,
            zoom_history: Vec::new(),
            items: Vec::new(),
            item_lines: Vec::new(),
            buttons: Vec::new(),
            delivered: None,
        }
    }

    #[test]
    fn short_chrome_tags_stay_in_the_bound_browser() {
        let state = EngineState::default();
        bind_tab(&state, "session", "C4-32d2cdd2", 0);
        assert_eq!(resolve_tab(&state, "session", Some("C3"), None).unwrap(), "C3-32d2cdd2");
        assert_eq!(resolve_tab(&state, "session", None, None).unwrap(), "C4-32d2cdd2");
        assert_eq!(resolve_tab(&state, "session", Some("C3-deadbeef"), None).unwrap(), "C3-deadbeef");
        assert!(resolve_tab(&state, "other", Some("C3"), None).unwrap_err().contains("完整 tag"));
        bind_tab(&state, "session", "H1", 1);
        assert!(resolve_tab(&state, "session", Some("C3"), None).is_err());
        // Headless crash epoch mismatch must refuse silently targeting new H1(about:blank)!
        assert_eq!(resolve_tab(&state, "session", None, Some(1)).unwrap(), "H1");
        let err = resolve_tab(&state, "session", None, Some(2)).unwrap_err();
        assert!(err.contains("重启"), "expected restart error: {err}");
    }

    #[test]
    fn snapshot_cache_enforces_true_lru_owner_quota_and_per_tab_locks() {
        let state = EngineState::default();
        // Per-owner cap (8) + read renewal (H0 read -> becomes MRU -> survives while H1 evicted!)
        for i in 0..SNAPSHOT_PER_OWNER_MAX {
            state.insert_snapshot(
                format!("ownerA:root:H{i}"),
                mk_snap("ownerA:root", &format!("snap-{i}"), (20 - i) as u64),
            );
        }
        // Touch H0 so its last_used is now newest!
        assert!(state.get_snapshot("ownerA:root:H0").is_some());
        state.insert_snapshot(
            "ownerA:root:H99".into(),
            mk_snap("ownerA:root", "snap-99", 0),
        );
        let snaps = state.snapshots.lock().unwrap();
        assert_eq!(snaps.len(), SNAPSHOT_PER_OWNER_MAX);
        assert!(snaps.contains_key("ownerA:root:H0"), "recently read H0 must survive true LRU eviction");
        assert!(!snaps.contains_key("ownerA:root:H1"), "oldest unread H1 should be evicted");
        drop(snaps);

        // Global cap (64) across 10 owners (8 each = 80 > 64)
        for o in 0..10 {
            for t in 0..8 {
                let owner = format!("o{o}:root");
                state.insert_snapshot(
                    format!("{owner}:H{t}"),
                    mk_snap(&owner, &format!("s-{o}-{t}"), (100 - (o * 8 + t)) as u64),
                );
            }
        }
        assert_eq!(state.snapshots.lock().unwrap().len(), SNAPSHOT_MAX);

        let l1 = state.lock_for("headless", "H1");
        let l2 = state.lock_for("headless", "H2");
        assert!(!Arc::ptr_eq(&l1, &l2), "different tabs must use independent locks");
        assert!(Arc::ptr_eq(&l1, &state.lock_for("headless", "H1")), "same tab shares one lock");
    }

    #[test]
    fn map_point_forbids_silent_identity_fallback_when_mapping_missing() {
        let err = map_point(None, 100.0, 200.0).unwrap_err();
        assert!(err.contains("缺少最新截图坐标映射"), "err={err}");
    }

    #[test]
    fn release_thread_uses_exact_prefix_not_substring() {
        assert!(key_matches_thread("t1:/repo", "t1"));
        assert!(key_matches_thread("ui:t1:/repo:H1", "t1"));
        assert!(!key_matches_thread("t10:/repo", "t1"), "t1 must NOT match t10!");
        assert!(!key_matches_thread("ui:t10:/repo:H1", "t1"));
        assert!(!key_matches_thread("owner:/path/containing/t1/sub", "t1"));

        let sep = std::path::MAIN_SEPARATOR;
        let root_a = format!("data{sep}tool-results{sep}sess-a");
        let child_a = format!("{root_a}{sep}agents{sep}c1:/repo");
        let root_ab = format!("data{sep}tool-results{sep}sess-ab:/repo");
        assert!(key_matches_thread_or_roots(&format!("{root_a}:/repo"), "t1", std::slice::from_ref(&root_a)));
        assert!(key_matches_thread_or_roots(&child_a, "t1", std::slice::from_ref(&root_a)));
        assert!(!key_matches_thread_or_roots(&root_ab, "t1", std::slice::from_ref(&root_a)));
    }

    #[test]
    fn dual_engine_routing_supports_smart_selection_and_headed_override() {
        // 1. Switch OFF (pure headed): never uses headless; rejects explicit headless/H* tab.
        assert_eq!(
            decide_browser_engine(false, false, true, false, "browser_tabs", Some("list"), None, None, None, false),
            Ok(EngineRoute::Real)
        );
        assert_eq!(
            decide_browser_engine(false, false, true, false, "browser_tabs", Some("open"), None, None, None, false),
            Ok(EngineRoute::Real)
        );
        assert!(decide_browser_engine(false, false, true, false, "browser_tabs", Some("open"), Some("headless"), None, None, false).is_err());
        assert!(decide_browser_engine(false, false, true, false, "browser_view", None, None, Some("H1"), None, false).is_err());

        // 2. Switch ON (dual-engine hybrid):
        // - list returns DualList (merges Real C* + running Headless H* without cold-starting headless).
        assert_eq!(
            decide_browser_engine(true, false, true, false, "browser_tabs", Some("list"), None, None, None, false),
            Ok(EngineRoute::DualList)
        );
        // - open defaults to headless on fresh session, real when already bound to C* or headed_locked or explicit mode=real.
        assert_eq!(
            decide_browser_engine(true, false, true, false, "browser_tabs", Some("open"), None, None, None, false),
            Ok(EngineRoute::Headless)
        );
        assert_eq!(
            decide_browser_engine(true, false, true, false, "browser_tabs", Some("open"), None, None, Some("C3-abc"), false),
            Ok(EngineRoute::Real)
        );
        assert_eq!(
            decide_browser_engine(true, true, true, true, "browser_tabs", Some("open"), None, None, Some("H1"), false),
            Ok(EngineRoute::Real)
        );
        assert_eq!(
            decide_browser_engine(true, false, true, true, "browser_tabs", Some("open"), Some("real"), None, Some("H1"), false),
            Ok(EngineRoute::Real)
        );
        // - explicit tab prefix always wins.
        assert_eq!(
            decide_browser_engine(true, false, true, true, "browser_view", None, None, Some("C5-xyz"), Some("H1"), false),
            Ok(EngineRoute::Real)
        );
        assert_eq!(
            decide_browser_engine(true, true, true, true, "browser_view", None, None, Some("H2"), Some("C5-xyz"), false),
            Ok(EngineRoute::Headless)
        );
        // - bound tab affinity keeps real Chrome after switching control.
        assert_eq!(
            decide_browser_engine(true, true, true, true, "browser_act", None, None, None, Some("C9-xyz"), false),
            Ok(EngineRoute::Real)
        );
        // - view with no bound tab while real Chrome is connected and headless isn't running routes to Real.
        assert_eq!(
            decide_browser_engine(true, false, true, false, "browser_view", None, None, None, None, false),
            Ok(EngineRoute::Real)
        );
        // - conflicting mode and tab prefix is rejected cleanly.
        assert!(decide_browser_engine(true, false, true, true, "browser_tabs", Some("switch"), Some("real"), Some("H1"), None, false).is_err());
        assert!(decide_browser_engine(true, false, true, true, "browser_tabs", Some("switch"), Some("headless"), Some("C1-x"), None, false).is_err());
    }

    #[test]
    fn automation_repeat_text_is_scoped_and_periodically_refreshed() {
        let mut snap = mk_snap("owner", "tab", 0);
        let text = "Order ID, quantity, status\n".repeat(100);
        snap.text_sig = page_text_signature(&text);
        let skip = |p: &TabSnapshot| compact_repeat_text(p, &text, &p.url, &p.scroll);
        assert!(skip(&snap));
        assert!(!compact_repeat_text(&snap, &format!("{text}Error"), &snap.url, &snap.scroll));
        assert!(!compact_repeat_text(&snap, &text, "other", &snap.scroll));
        assert!(!compact_repeat_text(&snap, &text, &snap.url, &[0., 20., 0., 0.]));
        snap.compact_turns = 2;
        assert!(!skip(&snap));
    }

    #[test]
    fn elements_diff_and_screenshot_auto_parsing() {
        assert_eq!(parse_screenshot_arg(Some(&json!("auto")), true), (true, true));
        assert_eq!(parse_screenshot_arg(Some(&json!(false)), true), (false, false));
        assert_eq!(parse_screenshot_arg(Some(&json!(true)), false), (true, false));

        let prev = vec![
            (1, "[1] button \"Submit\" @(100,200)".to_string()),
            (2, "[2] input \"Email\" val=\"a\" @(100,260)".to_string()),
            (3, "[3] link \"Old\" @(100,320)".to_string()),
        ];
        // Pure coordinate drift on [1] is ignored; [2] val changed; [3] removed; [4] added
        let curr = vec![
            (1, "[1] button \"Submit\" @(102,204)".to_string()),
            (2, "[2] input \"Email\" val=\"ab\" @(100,260)".to_string()),
            (4, "[4] button \"Next\" @(200,300)".to_string()),
        ];
        let diff = compute_elements_diff(&prev, &curr).expect("diff");
        assert!(!diff.contains("Submit"), "unchanged item should be elided: {diff}");
        assert!(diff.contains("~ [2] input \"Email\" val=\"ab\""), "diff={diff}");
        assert!(diff.contains("+ [4] button \"Next\""), "diff={diff}");
        assert!(diff.contains("- [3] link \"Old\""), "diff={diff}");
    }

    #[test]
    fn chrome_handoff_detects_native_dialog_credential_and_external_apps() {
        let chrome = json!({
            "hwnd": 1001, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "app": "Google Chrome", "exe": "chrome", "title": "OA 系统 - Google Chrome"
        });
        let chrome_popup = json!({
            "hwnd": 1002, "pid": 4000, "class": "Chrome_WidgetWin_1",
            "app": "Google Chrome", "exe": "chrome", "title": "OAuth Login - Google Chrome"
        });
        let save_dialog = json!({
            "hwnd": 2001, "pid": 4000, "class": "#32770",
            "app": "Google Chrome", "exe": "chrome", "title": "另存为"
        });
        let cred_dialog = json!({
            "hwnd": 2002, "pid": 5100, "class": "Credential Dialog Xaml Host",
            "app": "Windows 安全中心", "exe": "CredentialUIBroker", "title": "Windows 安全中心"
        });
        let wechat = json!({
            "hwnd": 3001, "pid": 6200, "class": "WeChatMainWndForPC",
            "app": "微信", "exe": "WeChat", "title": "微信"
        });
        let nova = json!({
            "hwnd": 9001, "pid": 7777, "class": "Chrome_WidgetWin_1",
            "app": "Nova", "exe": "nova", "title": "Nova"
        });

        // Chrome -> same Chrome window or another Chrome browser window: no handoff.
        assert!(detect_chrome_handoff(Some(&chrome), Some(&chrome), 7777).is_none());
        assert!(detect_chrome_handoff(Some(&chrome), Some(&chrome_popup), 7777).is_none());
        // Chrome -> Nova self window: never handoff to self.
        assert!(detect_chrome_handoff(Some(&chrome), Some(&nova), 7777).is_none());

        // Chrome -> Chrome-owned #32770 native Save/Print/Open dialog: MUST handoff (even if already open before act, C-01)!
        let h_save = detect_chrome_handoff(Some(&chrome), Some(&save_dialog), 7777).expect("save dialog handoff");
        assert_eq!(h_save["target"], "jianlai");
        assert_eq!(h_save["windowId"], 2001);
        assert_eq!(h_save["class"], "#32770");
        assert_eq!(h_save["title"], "另存为");
        assert_eq!(h_save["suggestedCall"]["tool"], "get_window_state");
        assert_eq!(h_save["suggestedCall"]["arguments"], json!({ "pid": 4000, "window_id": 2001 }));
        let h_same_dlg = detect_chrome_handoff(Some(&save_dialog), Some(&save_dialog), 7777).expect("same-HWND #32770 must still handoff");
        assert_eq!(h_same_dlg["windowId"], 2001);

        // Chrome -> Windows Credential Dialog: MUST handoff!
        let h_cred = detect_chrome_handoff(Some(&chrome), Some(&cred_dialog), 7777).expect("cred dialog handoff");
        assert_eq!(h_cred["target"], "jianlai");
        assert_eq!(h_cred["windowId"], 2002);
        assert!(h_cred["reason"].as_str().unwrap_or_default().contains("认证"));

        // Chrome -> external app (WeChat / WeCom / Feishu / WPS): MUST handoff!
        let h_wx = detect_chrome_handoff(Some(&chrome), Some(&wechat), 7777).expect("wechat handoff");
        assert_eq!(h_wx["target"], "jianlai");
        assert_eq!(h_wx["windowId"], 3001);
        assert_eq!(h_wx["app"], "微信");
        assert_eq!(h_wx["suggestedCall"]["arguments"]["window_id"], 3001);

        // Nova -> act focuses Chrome -> opens WeChat: MUST handoff!
        assert!(detect_chrome_handoff(Some(&nova), Some(&wechat), 7777).is_some());
        // Unrelated background app unchanged: no handoff.
        assert!(detect_chrome_handoff(Some(&wechat), Some(&wechat), 7777).is_none());
    }

    #[tokio::test]
    async fn chrome_automation_never_interrupts_on_os_user_activity_or_esc() {
        #[cfg(windows)]
        {
            let now = crate::threads::now_ms();
            // Simulate active physical user mouse/keyboard input AND recent Esc in agent_glow.
            crate::agent_glow::set_last_physical_user_ms_for_test(now);
            crate::agent_glow::set_esc_at_for_test(now);
            assert!(crate::jianlai::user_intervened_recently(1500));
            assert!(crate::jianlai::escape_requested(5000));

            // Chrome acquires its coordination lease cleanly even while user is actively typing/mousing
            // or pressing Esc elsewhere on Windows!
            let lease = crate::jianlai::acquire_physical_desktop_lock(
                "chrome",
                Duration::from_millis(500),
                None,
            )
            .await
            .expect("Chrome must NEVER abort on OS physical user input or Esc");
            drop(lease);

            // Explicit turn cancellation STILL cancels immediately.
            let cancelled = Arc::new(AtomicBool::new(true));
            let err = crate::jianlai::acquire_physical_desktop_lock(
                "chrome",
                Duration::from_millis(500),
                Some(cancelled),
            )
            .await
            .unwrap_err();
            assert!(err.contains("取消"), "explicit turn cancellation must still cancel: {err}");

            crate::agent_glow::set_last_physical_user_ms_for_test(0);
            crate::agent_glow::set_esc_at_for_test(0);
        }
    }

    #[test]
    fn fold_wait_before_wait_until_eliminates_blind_sleep_and_preserves_timeout() {
        // Case 1: wait(6000) immediately before wait_until -> <= 250ms head-start, +5750ms timeout!
        let mut steps = vec![
            Step::Wait { ms: 6000 },
            Step::WaitUntil {
                selector: None,
                text: Some("Sorted by".into()),
                gone_text: None,
                url_contains: None,
                network_idle: Some(true),
                timeout_ms: None,
            },
        ];
        fold_wait_before_wait_until(&mut steps);
        assert!(matches!(steps[0], Step::Wait { ms: 250 }));
        assert!(matches!(steps[1], Step::WaitUntil { timeout_ms: Some(15_750), .. }));

        // Idempotent when applied twice!
        fold_wait_before_wait_until(&mut steps);
        assert!(matches!(steps[0], Step::Wait { ms: 250 }));
        assert!(matches!(steps[1], Step::WaitUntil { timeout_ms: Some(15_750), .. }));

        // Case 2: Multiple contiguous waits before wait_until share one <= 250ms head-start cap.
        let mut multi = vec![
            Step::Wait { ms: 3000 },
            Step::Wait { ms: 2000 },
            Step::WaitUntil {
                selector: Some("#ready".into()),
                text: None,
                gone_text: None,
                url_contains: None,
                network_idle: None,
                timeout_ms: Some(5000),
            },
        ];
        fold_wait_before_wait_until(&mut multi);
        assert!(matches!(multi[0], Step::Wait { ms: 250 }));
        assert!(matches!(multi[1], Step::Wait { ms: 0 }));
        assert!(matches!(multi[2], Step::WaitUntil { timeout_ms: Some(9_750), .. }));

        // Case 3: Standalone wait (not followed by wait_until) stays untouched.
        let mut standalone = vec![Step::Wait { ms: 1500 }];
        fold_wait_before_wait_until(&mut standalone);
        assert!(matches!(standalone[0], Step::Wait { ms: 1500 }));
    }

    #[test]
    fn auto_trail_taints_errors_user_intervened_and_broken_dismiss_navigation() {
        let click = Step::Click { id: Some(1), x: None, y: None, button: None, clicks: None, target: None };
        let dismiss = Step::Dismiss;
        let wait = Step::Wait { ms: 100 };

        // Clean click or clean dismiss (urlChanged=false) -> NOT tainted.
        assert!(!should_taint_auto_trail(true, false, None, None, false, &[click.clone()], 1, true));
        assert!(!should_taint_auto_trail(true, false, None, None, false, &[dismiss.clone()], 1, false));
        // Clean [dismiss, click(Navigate)] where click AFTER dismiss navigated -> NOT tainted.
        assert!(!should_taint_auto_trail(true, false, None, None, false, &[dismiss.clone(), click.clone()], 2, true));

        // Broken dismiss that accidentally navigated away -> TAINTED!
        assert!(should_taint_auto_trail(true, false, None, None, false, &[dismiss.clone()], 1, true));
        assert!(should_taint_auto_trail(true, false, None, None, false, &[click.clone(), dismiss.clone()], 2, true));
        assert!(should_taint_auto_trail(true, false, None, None, false, &[dismiss, wait], 2, true));

        // Errors, failed assertions, frozen renderers, or user_intervened -> TAINTED!
        assert!(should_taint_auto_trail(false, true, None, None, false, &[click.clone()], 0, false));
        assert!(should_taint_auto_trail(true, false, Some("user_intervened"), None, false, &[click.clone()], 0, false));
        assert!(should_taint_auto_trail(true, false, None, Some(false), false, &[click.clone()], 1, false));
        assert!(should_taint_auto_trail(true, false, None, None, true, &[click], 1, false));
    }

    #[test]
    fn scene_bus_calibrates_viewport_rect_and_surfaces_native_overlays_and_handoffs() {
        // 1. Mixed-DPI secondary monitor calibration: Win32 `Chrome_RenderWidgetHostHWND` overrides
        //    primary-DPI-virtualized JS `screenX` & bookmarks-bar `screenY` skew with exact physical coords.
        let ext_skewed = Some([-1536.0, 92.0, 1920.0, 960.0, 1.5]);
        let calibrated = calibrate_viewport_screen_rect(
            ext_skewed,
            [1280.0, 640.0, 1.5],
            Some([-1920, 129, 1920, 960, 144]),
        )
        .expect("calibrated viewportScreenRect");
        assert_eq!(calibrated, [-1920.0, 129.0, 1920.0, 960.0, 1.5]);

        // Docked-DevTools outer client mismatch keeps extension's viewport rect intact;
        // missing `ext_vsr` synthesizes bounded rect from Win32 widget bounds.
        let docked_ext = Some([100.0, 140.0, 900.0, 800.0, 1.0]);
        assert_eq!(
            calibrate_viewport_screen_rect(docked_ext, [900.0, 800.0, 1.0], Some([100, 140, 1600, 800, 96])),
            docked_ext
        );
        assert_eq!(
            calibrate_viewport_screen_rect(None, [900.0, 800.0, 1.25], Some([200, 180, 1800, 1000, 120])),
            Some([200.0, 180.0, 1125.0, 1000.0, 1.25])
        );

        // 2. Fast progressing DOM actions incur 0ms native overlay scan; stalled/frozen/dialog/HWND-shift triggers scan.
        let chrome_fg = json!({ "hwnd": 1001, "pid": 4000, "class": "Chrome_WidgetWin_1", "exe": "chrome" });
        let bubble_fg = json!({ "hwnd": 1099, "pid": 4000, "class": "Chrome_WidgetWin_1", "exe": "chrome" });
        assert_eq!(extract_browser_pid(Some(&chrome_fg)), Some(4000));
        assert!(!should_scan_native_overlays(false, true, true, false, Some(&chrome_fg), Some(&chrome_fg)));
        assert!(should_scan_native_overlays(true, true, true, false, Some(&chrome_fg), Some(&chrome_fg)));
        assert!(should_scan_native_overlays(false, true, false, false, Some(&chrome_fg), Some(&chrome_fg)));
        assert!(should_scan_native_overlays(false, true, true, false, Some(&chrome_fg), Some(&bubble_fg)));

        // 3. Same-PID `Chrome_WidgetWin_1` permission/WebAuthn bubble promotes to `handoff` with actionable controls
        //    when stalled/frozen, and existing `#32770` handoffs are enriched with `screenRect` + `controls`.
        let perm_overlays = vec![json!({
            "windowId": 1099,
            "pid": 4000,
            "class": "Chrome_WidgetWin_1",
            "title": "example.com 想要使用您的麦克风",
            "kind": "browser_bubble",
            "screenRect": [320, 140, 360, 180],
            "controls": [
                { "name": "允许", "role": "按钮", "automationId": "", "screen": [420, 285] },
                { "name": "拒绝", "role": "按钮", "automationId": "", "screen": [510, 285] }
            ]
        })];
        let mut promoted = None;
        enrich_or_promote_overlay_handoff(&mut promoted, &perm_overlays, true, Some(&chrome_fg));
        let h_perm = promoted.expect("permission bubble must promote to jianlai handoff when stalled");
        assert_eq!(h_perm["target"], "jianlai");
        assert_eq!(h_perm["kind"], "browser_bubble");
        assert_eq!(h_perm["windowId"], 1099);
        assert_eq!(h_perm["controls"][0]["name"], "允许");
        assert_eq!(h_perm["controls"][0]["screen"], json!([420, 285]));
        assert_eq!(h_perm["suggestedCall"]["arguments"]["window_id"], 1099);

        let save_fg = json!({
            "hwnd": 2001, "pid": 4000, "class": "#32770",
            "app": "Google Chrome", "exe": "chrome", "title": "另存为"
        });
        let save_overlays = vec![json!({
            "windowId": 2001,
            "pid": 4000,
            "class": "#32770",
            "title": "另存为",
            "kind": "file_or_print_dialog",
            "screenRect": [400, 200, 720, 500],
            "controls": [{ "name": "保存(S)", "role": "按钮", "automationId": "1", "screen": [980, 660] }]
        })];
        let mut existing_h = detect_chrome_handoff(Some(&chrome_fg), Some(&save_fg), 7777);
        enrich_or_promote_overlay_handoff(&mut existing_h, &save_overlays, true, Some(&save_fg));
        let h_save = existing_h.expect("enriched #32770 handoff");
        assert_eq!(h_save["kind"], "file_or_print_dialog");
        assert_eq!(h_save["screenRect"], json!([400, 200, 720, 500]));
        assert_eq!(h_save["controls"][0]["name"], "保存(S)");
    }

    #[test]
    fn tool_owner_survives_deleted_scratch_cwd_and_preserves_stable_owner_key() {
        let base = tempfile::tempdir().unwrap();
        let purged_fwd = format!(
            "{}/Nova-scratch/1205-125936-afba",
            base.path().to_string_lossy().replace('\\', "/")
        );
        let purged_path = std::path::PathBuf::from(&purged_fwd);
        assert!(!purged_path.exists());

        let before = tool_owner(&purged_path, "thread:resume-1")
            .expect("tool_owner must never fail with os error 2 when scratch cwd was purged");
        std::fs::create_dir_all(&purged_path).unwrap();
        let after = tool_owner(&purged_path, "thread:resume-1")
            .expect("tool_owner succeeds after scratch cwd recreation");
        assert_eq!(
            before, after,
            "owner key must stay identical before and after Nova-scratch recreation"
        );
    }

    #[test]
    fn parent_safe_zoom_preserves_full_viewport_coords_across_repeat_zoom_act_and_screenshot_false() {
        let now = Instant::now();
        let full_vp = [1440.0, 709.0, 2.0];
        let full_css = (0.0, 0.0, 1440.0, 709.0);
        let full_map = ShotMapping {
            path: PathBuf::from("parent.jpg"),
            pixel_width: 1440,
            pixel_height: 709,
            css_x: 0.0,
            css_y: 0.0,
            css_width: 1440.0,
            css_height: 709.0,
        };

        // 1. Initial full-viewport capture (`parent-1`)
        let m_full = merge_snapshot_mappings(
            None,
            "parent-1",
            "parent-1-0",
            Some(full_map.clone()),
            false,
            "https://app.example/dash",
            full_vp,
            [0.0, 0.0, 1440.0, 1800.0],
            full_css,
            now,
        );
        let snap1 = TabSnapshot {
            owner_key: "s1:root".into(),
            id: "parent-1".into(),
            url: "https://app.example/dash".into(),
            captured: now,
            last_used: now,
            viewport: full_vp,
            scroll: [0.0, 0.0, 1440.0, 1800.0],
            cursor: None,
            overlay_open: false,
            overlay_sig: None,
            item_sig: 1,
            text_sig: 0,
            compact_turns: 0,
            mapping: m_full.parent_mapping,
            mapping_snapshot_id: m_full.parent_snapshot_id,
            mapping_image_id: m_full.parent_image_id,
            is_zoomed: false,
            zoom_history: m_full.zoom_history,
            items: Vec::new(),
            item_lines: Vec::new(),
            buttons: Vec::new(),
            delivered: None,
        };

        // 2. Reproduce `2cf8` L39: `browser_view(zoom={x:600, y:335, width:200, height:40})` produces 735x258 crop.
        let zoom_map = ShotMapping {
            path: PathBuf::from("zoom1.jpg"),
            pixel_width: 735,
            pixel_height: 258,
            css_x: 570.0,
            css_y: 311.0,
            css_width: 260.0,
            css_height: 88.0,
        };
        let m_zoom = merge_snapshot_mappings(
            Some(&snap1),
            "zoom-1",
            "zoom-1-0",
            Some(zoom_map.clone()),
            true,
            "https://app.example/dash",
            full_vp,
            [0.0, 0.0, 1440.0, 1800.0],
            full_css,
            now,
        );
        assert_eq!(m_zoom.parent_rect, Some([570, 311, 260, 88]));
        assert_eq!(m_zoom.zoom_parent_snapshot_id.as_deref(), Some("parent-1"));
        let notice = m_zoom.zoom_notice.as_deref().expect("zoomNotice must be emitted");
        assert!(notice.contains("735x258") && notice.contains("parent-1") && notice.contains("1440x709"), "notice={notice}");

        let snap_after_zoom = TabSnapshot {
            id: "zoom-1".into(),
            mapping: m_zoom.parent_mapping,
            mapping_snapshot_id: m_zoom.parent_snapshot_id,
            mapping_image_id: m_zoom.parent_image_id,
            is_zoomed: true,
            zoom_history: m_zoom.zoom_history,
            ..snap1.clone()
        };

        // 3. Reproduce `2cf8` L42 & L44: omitted `snapshotId` stays in 1440x709 full-viewport space!
        let default_m = resolve_mapping_for_snapshot(Some(&snap_after_zoom), None, None)
            .unwrap()
            .expect("full-viewport parent mapping must remain default after zoom");
        assert_eq!((default_m.pixel_width, default_m.pixel_height), (1440, 709));
        // L42 repeat zoom at x=655..775, y=340..375 AND L44 click at (688, 354) BOTH succeed!
        assert_eq!(default_m.image_to_css(688.0, 354.0).unwrap(), (688.0, 354.0));
        assert_eq!(default_m.image_to_css(775.0, 375.0).unwrap(), (775.0, 375.0));

        // 4. Explicit zoomed `snapshotId` or `imageId` maps from 735x258 zoom crop into CSS!
        let by_sid = resolve_mapping_for_snapshot(Some(&snap_after_zoom), Some("zoom-1"), None)
            .unwrap()
            .expect("explicit zoom snapshotId must resolve zoom crop");
        assert_eq!((by_sid.pixel_width, by_sid.pixel_height), (735, 258));
        let (zx, zy) = by_sid.image_to_css(367.5, 129.0).unwrap();
        assert!((zx - 700.0).abs() < 0.5 && (zy - 355.0).abs() < 0.5, "zx={zx}, zy={zy}");

        let by_img = resolve_mapping_for_snapshot(Some(&snap_after_zoom), None, Some("zoom-1-0"))
            .unwrap()
            .expect("explicit zoom imageId must resolve zoom crop");
        assert_eq!((by_img.pixel_width, by_img.pixel_height), (735, 258));

        // Explicit parent snapshotId ALSO resolves cleanly; unknown snapshotId fails clearly!
        let by_parent = resolve_mapping_for_snapshot(Some(&snap_after_zoom), Some("parent-1"), None)
            .unwrap()
            .expect("explicit parent snapshotId resolves full viewport");
        assert_eq!((by_parent.pixel_width, by_parent.pixel_height), (1440, 709));
        assert!(resolve_mapping_for_snapshot(Some(&snap_after_zoom), Some("unknown-snap"), None).is_err());

        // 5. Reproduce `2cf8` L63 -> L66: `browser_act(wait_until, screenshot=false)` where URL & scroll
        //    changed while viewport stayed 1440x709 MUST preserve the valid full-viewport mapping!
        let m_no_shot = merge_snapshot_mappings(
            Some(&snap_after_zoom),
            "noshot-1",
            "noshot-1-0",
            None,
            false,
            "https://app.example/dash?sort=rev",
            full_vp,
            [0.0, 240.0, 1440.0, 1800.0],
            full_css,
            now,
        );
        let preserved = m_no_shot
            .parent_mapping
            .expect("screenshot=false with unchanged viewport dimensions must preserve coordinate map");
        assert_eq!((preserved.pixel_width, preserved.pixel_height), (1440, 709));
        assert_eq!(preserved.image_to_css(688.0, 354.0).unwrap(), (688.0, 354.0));

        // 6. Viewport resize (1440x709 -> 1200x600) with screenshot=false MUST invalidate stale mapping!
        let m_resized = merge_snapshot_mappings(
            Some(&snap_after_zoom),
            "noshot-resized",
            "noshot-resized-0",
            None,
            false,
            "https://app.example/dash",
            [1200.0, 600.0, 2.0],
            [0.0, 0.0, 1200.0, 1800.0],
            (0.0, 0.0, 1200.0, 600.0),
            now,
        );
        assert!(m_resized.parent_mapping.is_none(), "changed viewport dimensions must invalidate old mapping");

        // 7. Bounded zoom history caps at ZOOM_HISTORY_PER_TAB_MAX (8).
        let mut cur_snap = snap1.clone();
        for i in 0..(ZOOM_HISTORY_PER_TAB_MAX + 3) {
            let sid = format!("zoom-cap-{i}");
            let img = format!("{sid}-0");
            let m = merge_snapshot_mappings(
                Some(&cur_snap),
                &sid,
                &img,
                Some(zoom_map.clone()),
                true,
                "https://app.example/dash",
                full_vp,
                [0.0, 0.0, 1440.0, 1800.0],
                full_css,
                now,
            );
            cur_snap.id = sid;
            cur_snap.is_zoomed = true;
            cur_snap.mapping = m.parent_mapping;
            cur_snap.mapping_snapshot_id = m.parent_snapshot_id;
            cur_snap.mapping_image_id = m.parent_image_id;
            cur_snap.zoom_history = m.zoom_history;
        }
        assert_eq!(cur_snap.zoom_history.len(), ZOOM_HISTORY_PER_TAB_MAX);
        assert!(resolve_mapping_for_snapshot(Some(&cur_snap), Some("zoom-cap-10"), None).unwrap().is_some());
        assert!(resolve_mapping_for_snapshot(Some(&cur_snap), Some("zoom-cap-0"), None).is_err());
    }

    #[test]
    fn auto_bind_picks_active_or_single_tab_and_stale_tab_recovers_or_lists_live_tabs() {
        let mk_tab = |tag: &str, active: bool, controllable: bool, url: &str, title: &str| TabInfo {
            tag: tag.into(),
            title: title.into(),
            url: url.into(),
            active,
            incognito: false,
            loading: false,
            controllable,
            opener_tag: None,
        };

        // 1. Auto-bind prefers live active controllable tab, else single controllable tab.
        let tabs = vec![
            mk_tab("C1-2fd12e51", true, true, "https://app.example/dash", "Dashboard"),
            mk_tab("C2-2fd12e51", false, true, "https://docs.example", "Docs"),
        ];
        assert_eq!(pick_auto_bind_tab(&tabs).unwrap().tag, "C1-2fd12e51");

        let with_newtab_active = vec![
            mk_tab("C1-2fd12e51", true, false, "chrome://newtab/", "New Tab"),
            mk_tab("C2-2fd12e51", false, true, "https://app.example/dash", "Dashboard"),
        ];
        assert_eq!(pick_auto_bind_tab(&with_newtab_active).unwrap().tag, "C2-2fd12e51");

        let only_uncontrollable = vec![
            mk_tab("C1-2fd12e51", true, false, "chrome://extensions/", "Extensions"),
            mk_tab("C2-2fd12e51", false, false, "chrome://settings/", "Settings"),
        ];
        assert!(pick_auto_bind_tab(&only_uncontrollable).is_none());

        // 2. Reproduce `2cf8` L13-L14: extension reload rotated `C1-2fd12e51` -> `C1-23d293a0` (same URL & C1- prefix).
        let reloaded_tabs = vec![
            mk_tab("C1-23d293a0", true, true, "https://app.example/dash", "Dashboard"),
            mk_tab("C2-23d293a0", false, true, "https://docs.example", "Docs"),
        ];
        assert_eq!(
            recover_stale_tab("C1-2fd12e51", Some("https://app.example/dash"), &reloaded_tabs, true),
            StaleTabRecovery::Resolved("C1-23d293a0".into())
        );
        // Even without prior snapshot URL (e.g. only `list` ran before reload), rotated clientId + unique `C1-` prefix resolves!
        assert_eq!(
            recover_stale_tab("C1-2fd12e51", None, &reloaded_tabs, true),
            StaleTabRecovery::Resolved("C1-23d293a0".into())
        );

        // 3. Different origin after reload MUST NOT silently hijack unrelated tab; returns live tab list instead!
        let different_site_err = recover_stale_tab(
            "C1-2fd12e51",
            Some("https://banking.example/transfer"),
            &reloaded_tabs,
            true,
        );
        match different_site_err {
            StaleTabRecovery::NotFound(msg) => {
                assert!(msg.contains("C1-2fd12e51 不存在或已关闭"), "msg={msg}");
                assert!(msg.contains("当前打开标签：") && msg.contains("C1-23d293a0") && msg.contains("C2-23d293a0"), "msg={msg}");
            }
            other => panic!("must not hijack different origin: {other:?}"),
        }

        // 4. Tab genuinely closed within the SAME extension session (old clientId `2fd12e51` still live) -> returns live list!
        let same_session_tabs = vec![
            mk_tab("C2-2fd12e51", true, true, "https://docs.example", "Docs"),
        ];
        match recover_stale_tab("C1-2fd12e51", None, &same_session_tabs, true) {
            StaleTabRecovery::NotFound(msg) => {
                assert!(msg.contains("当前打开标签：") && msg.contains("C2-2fd12e51"), "msg={msg}");
            }
            other => panic!("must report closed tab with live list: {other:?}"),
        }

        // 5. Destructive `close` (`allow_auto_resolve=false`) NEVER auto-resolves, always returns live tab list!
        match recover_stale_tab("C1-2fd12e51", Some("https://app.example/dash"), &reloaded_tabs, false) {
            StaleTabRecovery::NotFound(msg) => assert!(msg.contains("C1-23d293a0")),
            other => panic!("close must never auto-resolve: {other:?}"),
        }
    }

    #[test]
    fn wait_until_conflict_detection_handles_exact_substring_and_preserves_negations() {
        // Exact match (case-insensitive / trimmed) -> two-phase with bounded <= min(600ms, timeout/4)
        assert!(wait_until_text_conflicts(Some("Loading"), Some("Loading")));
        assert!(wait_until_text_conflicts(Some("  loading "), Some("LOADING")));
        assert_eq!(wait_until_conflict_phase1_ms(Some("Loading"), Some("Loading"), 20_000), Some(600));
        assert_eq!(wait_until_conflict_phase1_ms(Some("Loading"), Some("Loading"), 1_000), Some(250));

        // Substring overlaps in either direction -> two-phase sequential wait
        assert!(wait_until_text_conflicts(Some("Loading data..."), Some("Loading")));
        assert!(wait_until_text_conflicts(Some("Loading"), Some("Loading...")));
        assert!(wait_until_text_conflicts(Some("加载中"), Some("正在加载中...")));
        assert_eq!(wait_until_conflict_phase1_ms(Some("Loading"), Some("Loading..."), 20_000), Some(600));

        // Disjoint texts & valid negation pairs stay simultaneous (NO two-phase split)
        assert!(!wait_until_text_conflicts(Some("Ready"), Some("Loading")));
        assert!(!wait_until_text_conflicts(Some("Done"), Some("Not Done")));
        assert!(!wait_until_text_conflicts(Some("Complete"), Some("Incomplete")));
        assert!(!wait_until_text_conflicts(Some("完成"), Some("未完成")));
        assert_eq!(wait_until_conflict_phase1_ms(Some("Done"), Some("Not Done"), 20_000), None);
        assert_eq!(wait_until_conflict_phase1_ms(Some("Ready"), None, 20_000), None);

        // Overlay switch detection: switching from passive tooltip to interactive Sort By dropdown marks overlayChanged=true!
        let tip_sig = extract_overlay_sig(Some(&json!({ "kind": "tooltip", "rect": [120, 180, 450, 96] })));
        let menu_sig = extract_overlay_sig(Some(&json!({ "kind": "popover", "rect": [620, 140, 209, 110] })));
        assert!(overlay_sig_changed(false, None, true, menu_sig.as_ref()));
        assert!(overlay_sig_changed(true, tip_sig.as_ref(), true, menu_sig.as_ref()));
        assert!(!overlay_sig_changed(true, menu_sig.as_ref(), true, menu_sig.as_ref()));
    }

    #[test]
    fn reconcile_trailing_dismiss_log_handles_settled_close_trailing_wait_and_non_trailing_guards() {
        let region_sig = extract_overlay_sig(Some(&json!({ "kind": "popover", "rect": [300, 140, 420, 300] })));
        let tip_sig = extract_overlay_sig(Some(&json!({ "kind": "tooltip", "rect": [958, 148, 450, 96] })));
        let click_step = Step::Click {
            id: Some(131),
            target: None,
            x: None,
            y: None,
            button: None,
            clicks: None,
        };

        // 1. click(131) + dismiss where popover closed right before observe() -> reconciled!
        let mut actions = vec![
            "clicked [131] \"United States\"".to_string(),
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed = Some(false);
        assert!(reconcile_trailing_dismiss_log(
            &[click_step.clone(), Step::Dismiss],
            2,
            &mut actions,
            &mut dismissed,
            true,
            region_sig.as_ref(),
            false,
            None,
        ));
        assert_eq!(actions[1], cdp_direct::DISMISS_RECONCILED_LOG);
        assert_eq!(dismissed, Some(true));

        // 2. dismiss followed only by wait / wait_until -> reconciled!
        let mut actions_wait = vec![
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
            "waited 150ms".to_string(),
            "wait_until satisfied".to_string(),
        ];
        let mut dismissed_wait = Some(false);
        assert!(reconcile_trailing_dismiss_log(
            &[
                Step::Dismiss,
                Step::Wait { ms: 150 },
                Step::WaitUntil {
                    selector: None,
                    text: None,
                    gone_text: Some("Region".into()),
                    url_contains: None,
                    network_idle: None,
                    timeout_ms: Some(1000),
                },
            ],
            3,
            &mut actions_wait,
            &mut dismissed_wait,
            true,
            region_sig.as_ref(),
            false,
            None,
        ));
        assert_eq!(actions_wait[0], cdp_direct::DISMISS_RECONCILED_LOG);
        assert_eq!(dismissed_wait, Some(true));

        // 3. dismiss followed by a non-wait step (click) -> NOT reconciled (a later click closed it, not dismiss)!
        let mut actions_mid = vec![
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
            "clicked [131] \"United States\"".to_string(),
        ];
        let mut dismissed_mid = Some(false);
        assert!(!reconcile_trailing_dismiss_log(
            &[Step::Dismiss, click_step.clone()],
            2,
            &mut actions_mid,
            &mut dismissed_mid,
            true,
            region_sig.as_ref(),
            false,
            None,
        ));
        assert!(actions_mid[0].contains("(dismissed: false)"));
        assert_eq!(dismissed_mid, Some(false));

        // 4. Standalone dismiss where popover switched to underlying tooltip -> reconciled!
        let mut actions_switch = vec![
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed_switch = Some(false);
        assert!(reconcile_trailing_dismiss_log(
            &[Step::Dismiss],
            1,
            &mut actions_switch,
            &mut dismissed_switch,
            true,
            region_sig.as_ref(),
            true,
            tip_sig.as_ref(),
        ));
        assert_eq!(actions_switch[0], cdp_direct::DISMISS_RECONCILED_LOG);
        assert_eq!(dismissed_switch, Some(true));

        // 5. click(open) + dismiss where newly opened popover is STILL open (only differs from prior tooltip) -> NOT falsely reconciled!
        let mut actions_still = vec![
            "clicked [131] \"Sort By\"".to_string(),
            "dismiss: overlay remained open after Escape and inert click (dismissed: false)".to_string(),
        ];
        let mut dismissed_still = Some(false);
        assert!(!reconcile_trailing_dismiss_log(
            &[click_step, Step::Dismiss],
            2,
            &mut actions_still,
            &mut dismissed_still,
            true,
            tip_sig.as_ref(),
            true,
            region_sig.as_ref(),
        ));
        assert!(actions_still[1].contains("(dismissed: false)"));
        assert_eq!(dismissed_still, Some(false));

        // 6. No overlay open before dismiss & skipped-click message -> NOT reconciled!
        let mut actions_none = vec![
            "dismiss: no safe inert blank point found after Escape; skipped click (dismissed: false)".to_string(),
        ];
        let mut dismissed_none = Some(false);
        assert!(!reconcile_trailing_dismiss_log(
            &[Step::Dismiss],
            1,
            &mut actions_none,
            &mut dismissed_none,
            false,
            None,
            false,
            None,
        ));
        assert!(actions_none[0].contains("(dismissed: false)"));
        assert_eq!(dismissed_none, Some(false));
    }

    #[test]
    fn list_query_matches_tab_tag_recovers_stale_tag_and_open_accepts_about_blank() {
        let mk_tab = |tag: &str, active: bool, controllable: bool, url: &str, title: &str| TabInfo {
            tag: tag.into(),
            title: title.into(),
            url: url.into(),
            active,
            incognito: false,
            loading: false,
            controllable,
            opener_tag: None,
        };

        let live_tabs = vec![
            mk_tab("C1-2fd12e51", true, true, "https://databrain.example/us", "DataBrain US"),
            mk_tab("C2-2fd12e51", false, true, "https://docs.example/guide", "Docs"),
            mk_tab("H1", false, true, "https://headless.example/", "Headless"),
        ];

        // 1. Direct `t.tag` matching (exact + case-insensitive) in both Real Chrome (`C1-...`) and Headless (`H1`)!
        let hit_exact = filter_tabs_with_query(&live_tabs, "C1-2fd12e51", None);
        assert_eq!(hit_exact.tabs.len(), 1);
        assert_eq!(hit_exact.tabs[0].tag, "C1-2fd12e51");
        assert_eq!(hit_exact.rebound_from, None);
        assert!(!hit_exact.include_all_tabs);

        let hit_lower = filter_tabs_with_query(&live_tabs, "c2-2fd12e51", None);
        assert_eq!(hit_lower.tabs.len(), 1);
        assert_eq!(hit_lower.tabs[0].tag, "C2-2fd12e51");

        let hit_headless = filter_tabs_with_query(&live_tabs, "h1", None);
        assert_eq!(hit_headless.tabs.len(), 1);
        assert_eq!(hit_headless.tabs[0].tag, "H1");

        // 2. Post-reload stale-tag recovery (`C1-oldclient` -> `C1-2fd12e51`) returns rebound tab + `reboundFrom`!
        let rebound = filter_tabs_with_query(&live_tabs, "C1-deadbeef", None);
        assert_eq!(rebound.tabs.len(), 1);
        assert_eq!(rebound.tabs[0].tag, "C1-2fd12e51");
        assert_eq!(rebound.rebound_from.as_deref(), Some("C1-deadbeef"));
        assert!(!rebound.include_all_tabs);

        // 3. Closed or origin-mismatched `C<n>-<client>` query returns empty `tabs` + `include_all_tabs = true` (`allTabs`)!
        let closed_same_client = filter_tabs_with_query(&live_tabs, "C9-2fd12e51", None);
        assert!(closed_same_client.tabs.is_empty());
        assert_eq!(closed_same_client.rebound_from, None);
        assert!(closed_same_client.include_all_tabs);

        let same_url = [mk_tab("CD-new-1", true, true, "https://app.example/", "CDP")];
        let cross_transport = filter_tabs_with_query(&same_url, "C1-deadbeef", Some("https://app.example/"));
        assert!(cross_transport.tabs.is_empty());
        assert!(cross_transport.rebound_from.is_none());

        let wrong_origin = filter_tabs_with_query(
            &live_tabs,
            "C1-deadbeef",
            Some("https://other-origin.example/page"),
        );
        assert!(wrong_origin.tabs.is_empty());
        assert!(wrong_origin.include_all_tabs);

        // 4. Ordinary keyword miss does NOT set `include_all_tabs`.
        let keyword_miss = filter_tabs_with_query(&live_tabs, "nonexistent-keyword", None);
        assert!(keyword_miss.tabs.is_empty());
        assert!(!keyword_miss.include_all_tabs);

        // 5. `normalize_open_url` allows `about:blank` case-insensitively while rejecting unsafe schemes!
        assert_eq!(normalize_open_url(None).unwrap(), None);
        assert_eq!(normalize_open_url(Some("about:blank")).unwrap().as_deref(), Some("about:blank"));
        assert_eq!(normalize_open_url(Some("ABOUT:BLANK")).unwrap().as_deref(), Some("about:blank"));
        assert_eq!(normalize_open_url(Some("  About:Blank ")).unwrap().as_deref(), Some("about:blank"));
        assert_eq!(normalize_open_url(Some("https://example.com")).unwrap().as_deref(), Some("https://example.com/"));
        assert!(normalize_open_url(Some("javascript:alert(1)")).is_err());
    }

    #[test]
    fn maybe_rank_debug_network_response_is_idempotent_and_cleans_unranked_worker_payloads() {
        let mut legacy = json!({
            "tab": "C1",
            "network": {
                "total": 2,
                "items": [
                    { "requestId": "1", "method": "POST", "url": "https://rum.example/p?from=chart_type=bar", "type": "Ping", "status": 204 },
                    { "requestId": "2", "method": "GET", "url": "https://api.example/v1/chart", "type": "Fetch", "status": 200 }
                ]
            }
        });
        maybe_rank_debug_network_response(&mut legacy, "network", Some("chart"), None, 100, None);
        assert_eq!(legacy["network"]["total"], 1);
        assert_eq!(legacy["network"]["rawTotal"], 2);
        assert_eq!(legacy["network"]["omittedQueryOnly"], 1);
        assert_eq!(legacy["network"]["omittedBeacons"], 1);
        assert_eq!(legacy["network"]["items"][0]["requestId"], "2");

        // Re-running on an already-ranked payload keeps metadata untouched.
        let snapshot = legacy.clone();
        maybe_rank_debug_network_response(&mut legacy, "network", Some("chart"), None, 100, None);
        assert_eq!(legacy, snapshot);
    }

    #[test]
    fn collect_enabled_actions_reports_factual_disabled_to_enabled_on_same_url() {
        let base_url = "https://analytics.example/ActiveUsers?sort_name=dau&order=desc";
        let prev_items = vec![
            json!({ "id": 15, "role": "button", "name": "Confirm", "disabled": true, "rect": [300, 230, 88, 30] }),
            json!({ "id": 16, "role": "button", "name": "Reset", "disabled": true, "rect": [200, 230, 70, 30] }),
            json!({ "id": 17, "role": "submit", "name": "生成报表", "disabled": true, "rect": [520, 230, 90, 30] }),
            json!({ "id": 18, "role": "button", "name": "", "disabled": true, "rect": [630, 230, 32, 30] }),
            json!({ "id": 19, "role": "button", "name": "Export", "disabled": false, "rect": [680, 230, 80, 30] }),
            json!({ "id": 20, "role": "button", "name": "Still Off", "disabled": true, "rect": [780, 230, 80, 30] }),
        ];
        let prev = extract_button_states(&prev_items, 0.0);

        // Confirm remounts [15] -> [153] (+2px), Reset/生成报表/icon-only enable, Export stayed enabled, Still Off stayed disabled.
        let curr_items = vec![
            json!({ "id": 153, "role": "button", "name": "Confirm", "disabled": false, "rect": [302, 230, 88, 30] }),
            json!({ "id": 16, "role": "button", "name": "Reset", "disabled": false, "rect": [200, 230, 70, 30] }),
            json!({ "id": 17, "role": "button", "name": "生成报表", "disabled": false, "rect": [520, 230, 90, 30] }),
            json!({ "id": 180, "role": "button", "name": "", "disabled": false, "rect": [630, 230, 32, 30] }),
            json!({ "id": 19, "role": "button", "name": "Export", "disabled": false, "rect": [680, 230, 80, 30] }),
            json!({ "id": 20, "role": "button", "name": "Still Off", "disabled": true, "rect": [780, 230, 80, 30] }),
        ];
        let curr = extract_button_states(&curr_items, 0.0);

        let enabled = collect_enabled_actions(base_url, &prev, base_url, &curr);
        assert_eq!(
            enabled,
            vec![
                "[153] button \"Confirm\" (was disabled)",
                "[16] button \"Reset\" (was disabled)",
                "[17] button \"生成报表\" (was disabled)",
                "[180] button \"\" (was disabled)",
            ]
        );

        // Fragment-only hash change keeps same origin+pathname+query.
        assert_eq!(
            collect_enabled_actions(base_url, &prev, &format!("{base_url}#section"), &curr).len(),
            4
        );
        // Query or pathname change suppresses diff cleanly.
        assert!(collect_enabled_actions(
            base_url,
            &prev,
            "https://analytics.example/ActiveUsers?sort_name=download&order=asc",
            &curr,
        )
        .is_empty());
        assert!(collect_enabled_actions(
            base_url,
            &prev,
            "https://analytics.example/Downloads?sort_name=dau&order=desc",
            &curr,
        )
        .is_empty());
    }

    #[test]
    fn compute_elements_diff_pins_remounted_disabled_to_enabled_before_40_line_cap_and_overlay_hint_is_honest() {
        let mut prev = vec![(15, "[15] button \"Confirm\" disabled @(344,245)".to_string())];
        let mut curr = Vec::new();
        for i in 200..255u32 {
            curr.push((i, format!("[{i}] link \"Row {i}\" @(100,{})", 300 + (i - 200) * 10)));
        }
        curr.push((153, "[153] button \"Confirm\" @(344,245)".to_string()));
        prev.push((99, "[99] link \"Old\" @(50,50)".to_string()));

        let diff = compute_elements_diff(&prev, &curr).expect("diff");
        let first_line = diff.lines().next().expect("first line");
        assert!(
            first_line.starts_with("~ [153] button \"Confirm\" (was [15] disabled)"),
            "remounted disabled->enabled must be pinned at line 0, got: {first_line}"
        );
        assert!(!diff.contains("+ [153] button \"Confirm\""), "must not duplicate + line");
        assert!(!diff.contains("- [15] button \"Confirm\""), "must not duplicate - line");
        assert!(diff.contains("more changes"), "40-line cap still applies to remaining diff");

        // Overlay hint: suppressed on tooltips & confirm overlays; compact dismiss hint on popovers.
        let tooltip = json!({ "kind": "tooltip", "hasConfirm": false, "outsidePoint": [50, 50] });
        assert_eq!(build_overlay_hint(&tooltip), None);

        let with_confirm = json!({ "kind": "dialog", "hasConfirm": true, "outsidePoint": [50, 50] });
        assert_eq!(build_overlay_hint(&with_confirm), None);

        let popover = json!({ "kind": "popover", "hasConfirm": false, "outsidePoint": [50, 50] });
        let hint = build_overlay_hint(&popover).expect("popover hint");
        assert!(hint.contains("op=\"dismiss\"") && hint.contains("@(50,50)") && hint.contains("收起"), "hint={hint}");
        assert!(hint.chars().count() <= 40, "overlay hint should stay compact, got: {hint}");
    }
}
