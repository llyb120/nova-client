//! 剑来: native desktop input and screenshot observations. No browser automation.
use enigo::{Enigo, Settings};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

mod background;
mod capture;
#[cfg(windows)]
mod dxgi;
#[cfg(windows)]
mod feedback;
mod input;
mod nova_regions;
#[cfg(windows)]
mod ocr;
mod perception;
mod platform;
#[cfg(windows)]
mod privilege;
#[cfg(windows)]
mod reactive_bus;
mod settle;
mod snapshot;
#[cfg(windows)]
mod text_input;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod wgc;
#[cfg(test)]
mod tests;

use capture::*;
use input::*;
use perception::*;
use platform::*;
use settle::*;
use snapshot::*;

pub use platform::{
    browser_render_widget_screen_rect, foreground_window_summary, scan_browser_native_overlays,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub use snapshot::{escape_requested, user_intervened_recently};
pub(crate) use capture::{
    paint_pointer, pointer_pixels, polygon_sd, shot_folder, warm_up_ocr, CURSOR_GLOW, POINTER_TIP,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use capture::MARKER_GLOW;
pub(crate) use platform::window_label;
pub(crate) use snapshot::{
    acquire_physical_desktop_lock, clear_direct_browser_engagement, desktop_owner, input_activity,
    lease_input_cancellable, physical_desktop_lock,
};
#[allow(unused_imports)]
pub(crate) use snapshot::{lease_input, InputLease};
#[cfg(windows)]
pub(crate) use snapshot::user_escaped;

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[cfg(test)]
pub(crate) fn tool_definition() -> Value {
    serde_json::from_str(include_str!("../../scripts/jianlai-tool.json")).unwrap()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    operation: String,
    window_id: Option<u32>,
    monitor_id: Option<u32>,
    region: Option<Region>,
    region_space: Option<String>,
    snapshot_id: Option<String>,
    image_id: Option<String>,
    feedback: Option<String>,
    actions: Option<Vec<Action>>,
    max_edge: Option<u32>,
    image_path: Option<String>,
    notes: Option<String>,
    query: Option<String>,
    observe: Option<bool>,
    background: Option<bool>,
    /// 控件观察与视图标注：x/y 是图片像素点；controls 控制截图时是否附带快速 UIA 编号；zoomId 按控件编号局部放大。
    x: Option<i32>,
    y: Option<i32>,
    depth: Option<u32>,
    max_items: Option<usize>,
    filter: Option<String>,
    controls: Option<bool>,
    zoom_id: Option<u32>,
    /// Optional tight window crop (uses Windows Graphics Capture when available, falling back to monitor crop).
    crop: Option<bool>,
    /// act 的坐标空间：image（默认，图片像素）/ screen（屏幕物理像素，UIA 控件矩形可直接用）。
    coordinate_space: Option<String>,
}

/// R3 M3 live mid-batch control locator (`target: { name, role?, automationId?, exact? }`),
/// enabling multi-step menu/dialog cascades without an intermediate LLM round-trip.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetSelector {
    name: Option<String>,
    role: Option<String>,
    automation_id: Option<String>,
    exact: Option<bool>,
}

impl TargetSelector {
    fn has_criteria(&self) -> bool {
        self.name.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self.role.as_deref().is_some_and(|s| !s.trim().is_empty())
            || self
                .automation_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Structured drag destination (`to: { id } | { x, y }`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DragTo {
    id: Option<u32>,
    x: Option<i32>,
    y: Option<i32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Action {
    action: String,
    id: Option<u32>,
    to_id: Option<u32>,
    to: Option<DragTo>,
    target: Option<TargetSelector>,
    x: Option<i32>,
    y: Option<i32>,
    to_x: Option<i32>,
    to_y: Option<i32>,
    button: Option<String>,
    text: Option<String>,
    key: Option<String>,
    delta: Option<i32>,
    axis: Option<String>,
    ms: Option<u64>,
    glide: Option<bool>,
    clear: Option<bool>,
    submit: Option<bool>,
    /// Foreground clicks default to physical input; `"semantic"` explicitly opts into UIA.
    mode: Option<String>,
    /// Wave A3 `wait_until`: `"control_appear" | "control_disappear" | "window_title" | "screen_change"`.
    condition: Option<String>,
    /// Wave A3 `wait_until`: timeout in ms (500..=60000, default 15000).
    timeout_ms: Option<u64>,
    /// Wave A3 `wait_until`: poll interval in ms (100..=2000, default 250).
    poll_ms: Option<u64>,
    #[serde(skip)]
    exact_screen: Option<(i32, i32)>,
    #[serde(skip)]
    exact_to_screen: Option<(i32, i32)>,
    #[serde(skip)]
    target_pid: Option<u32>,
    #[serde(skip)]
    #[cfg_attr(not(windows), allow(dead_code))]
    to_target_pid: Option<u32>,
    #[serde(skip)]
    semantic_target: Option<SemanticMeta>,
    #[serde(skip)]
    dismiss_noop: bool,
    #[serde(skip)]
    scroll_implicit_target: bool,
    #[serde(skip)]
    #[cfg_attr(not(windows), allow(dead_code))]
    dismiss_auto_outside: bool,
    #[serde(skip)]
    #[cfg_attr(not(windows), allow(dead_code))]
    predismiss_note: Option<String>,
    #[serde(skip)]
    preparation: Option<&'static str>,
    #[serde(skip)]
    target_input: Option<&'static str>,
    #[serde(skip)]
    evidence: Option<&'static str>,
    /// Verbatim `wait_until` outcome, so a wait inside a mixed batch still reports what it matched.
    #[serde(skip)]
    wait_report: Option<Value>,
    /// What a live point probe actually saw when it could not identify the bound control (diagnostic only).
    #[serde(skip)]
    detail: Option<String>,
}

pub(crate) const COMPLETION_GUIDANCE: &str = "主动截图只采一帧；交互动作后自动短窗口收敛，勿在普通 click/type/scroll 后补无意义 wait（长加载用 wait_until）。同屏确定的 2–5 步尽量合并为 1 次 jianlai_act；非阻断浮层无需反复点关。用最新反馈（含动作附图与状态）核对目标；已满足即刻汇报结束，verification=unverified 无需额外复查，绝不重放发送/提交/删除等不可逆动作。";

/// Whether a non-pointer step may switch foreground without a specific `clicked_window` target
/// (e.g. `press("Win")`/`Alt+Tab`, `dismiss` closing a dialog, or `type(submit=true)`).
/// Pointer steps (`click`/`double_click`/`toggle`/`select`) validate against `clicked_window`
/// (or same-PID windows of `prev_fg`) so an unrelated foreign popup hijacking focus still aborts.
pub(super) fn step_allows_unbounded_focus_shift(action: &str, submit: Option<bool>) -> bool {
    matches!(action, "press" | "dismiss") || (action == "type" && submit == Some(true))
}

/// Decides whether an intermediate foreground change before upcoming bare keyboard input
/// (`press` / coordinate-less `type`) should abort the batch.
/// - Allows same-PID transitions (`prev_fg` PID == `new_fg` PID, e.g. app modals/popups).
/// - Allows pointer-targeted transitions matching `clicked_window` HWND or PID (including across
///   intervening `wait`/`wait_until` steps, e.g. `[click(winB), wait(300), type("x")]`).
/// - When a concrete `clicked_window` was recorded and an unrelated third-party PID took focus,
///   always aborts so keystrokes never leak into an unexpected popup.
/// - Otherwise allows foreground shift only when `unbounded_shift_allowed` is true.
pub(super) fn should_abort_mid_batch_focus_shift(
    prev_fg: Option<(u32, u32)>,
    new_fg: Option<(u32, u32)>,
    clicked_window: Option<(u32, u32)>,
    unbounded_shift_allowed: bool,
    has_bare_keyboard_next: bool,
) -> bool {
    if new_fg == prev_fg || !has_bare_keyboard_next {
        return false;
    }
    if let (Some((_, pp)), Some((_, fp))) = (prev_fg, new_fg) {
        if pp != 0 && pp == fp {
            return false;
        }
    }
    if let (Some((ch, cp)), Some((fh, fp))) = (clicked_window, new_fg) {
        return !(ch == fh || (cp != 0 && cp == fp));
    }
    !unbounded_shift_allowed
}

// A takeover must never qualify for the keyboard-only rebind after a successful action.
fn snapshot_invalidation(status: &str, attempted: bool) -> &'static str {
    match (status, attempted) {
        ("user_intervened", false) => "用户已接管，本批未派发输入。恢复后先重新观察窗口",
        ("user_intervened", true) => "用户已接管，部分输入可能已生效。恢复后先检查现场，勿重放",
        _ => "动作已执行，请先观察新画面，不重放输入",
    }
}

fn compute_act_verification(result: &Value, feedback: Option<&str>) -> &'static str {
    if result["status"] != "executed" || result["completedActions"].as_u64().unwrap_or(0) == 0 {
        return "unverified";
    }
    let attempted = result["inputAttempted"].as_bool().unwrap_or(false);
    if attempted
        && result["semanticActions"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty() && arr.iter().all(|s| s["verified"] == true))
        && result.get("_allSemanticVerified") == Some(&json!(true))
    {
        return "semantic_verified";
    }
    if feedback == Some("none") {
        return "unverified";
    }
    match result.pointer("/delta/changed").and_then(Value::as_bool) {
        Some(true) => "screen_changed",
        Some(false) => "unchanged",
        None => "unverified",
    }
}

fn run(owner: String, mut args: Value) -> Result<Value> {
    // Some clients omit the operation while supplying a complete action batch. Normalize the
    // unambiguous shape only; an explicitly supplied operation is never overridden.
    if args.get("operation").is_none() && args["actions"].is_array() {
        args["operation"] = json!("act");
    }
    let is_act = args["operation"] == "act";
    let operation = args["operation"].clone();
    let based_on = args["snapshotId"].clone();
    let feedback_mode = args.get("feedback").and_then(Value::as_str).map(str::to_owned);
    let result = run_inner(owner, args);
    let mut result = match result {
        Err(e) if is_act => json!({"status":"not_executed","completedActions":0,
            "error":format!("{e}；本批次尚未执行")}),
        other => other?,
    };
    result["source"] = json!("jianlai");
    result["operation"] = operation;
    if is_act {
        if result.get("basedOnSnapshotId").is_none_or(Value::is_null) {
            result["basedOnSnapshotId"] = based_on;
        }
        let verification = compute_act_verification(&result, feedback_mode.as_deref());
        if let Some(obj) = result.as_object_mut() {
            obj.remove("_allSemanticVerified");
        }
        result["verification"] = json!(verification);
        if result["status"] == "not_executed" { result["inputAttempted"] = json!(false); }
    }
    if result["status"] == "user_intervened" {
        result["recoveryHint"] = json!("用户已接管。暂停桌面操作，勿换工具重试。用户继续后先重新观察窗口并核对已执行步骤。");
    }
    Ok(result)
}

fn run_inner(owner: String, mut args: Value) -> Result<Value> {
    let _owner_scope = ActiveOwnerScope::enter(Some(owner.clone()));
    // One physical coordinate plane for enumeration, capture, cursor readback and SendInput.
    // Blocking-pool threads may inherit a different DPI context; restore it on every exit.
    #[cfg(windows)]
    let _dpi = {
        use windows_sys::Win32::UI::HiDpi::*;
        struct RestoreDpi(DPI_AWARENESS_CONTEXT);
        impl Drop for RestoreDpi {
            fn drop(&mut self) { unsafe { SetThreadDpiAwarenessContext(self.0); } }
        }
        let previous = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_null() { return Err(format!("无法进入物理像素坐标模式：{}", std::io::Error::last_os_error())); }
        RestoreDpi(previous)
    };
    // Read-only requests often inherit unrelated optional fields from a prior action.
    // Keep the actual observation parameters strict, especially crop coordinates.
    let operation = args["operation"].as_str().unwrap_or_default().to_owned();
    if matches!(operation.as_str(), "windows" | "screenshot") {
        if let Some(map) = args.as_object_mut() {
            map.retain(|key, _| matches!(key.as_str(), "operation" | "windowId" | "maxEdge" | "background" | "notes")
                || if operation == "windows" { matches!(key.as_str(), "query" | "observe") }
                else { matches!(key.as_str(), "monitorId" | "region" | "regionSpace" | "snapshotId" | "imageId" | "controls" | "filter" | "maxItems" | "zoomId" | "crop") });
        }
    }
    let is_act = args["operation"] == "act";
    let mut request: Request = match serde_json::from_value(args) {
        Ok(request) => request,
        Err(e) if is_act => return Ok(json!({"status":"not_executed","completedActions":0,
            "error":format!("参数无效：{e}；本批次尚未执行。动作项只接受 action/id/toId/to/target/x/y/toX/toY/button/text/clear/submit/key/delta/axis/ms/glide/mode/condition/timeoutMs/pollMs，action 取 click/double_click/move/drag/scroll/type/press/dismiss/wait/wait_until/toggle/select")})),
        Err(e) => return Err(err(e)),
    };
    let max_edge = request.max_edge.unwrap_or(1600);
    if request.window_id == Some(0) {
        return Err("无效 windowId=0；请先用 jianlai_windows(action=\"list\") 获取有效非零 windowId".into());
    }
    if request.region.is_some() && request.operation != "screenshot" {return Err("region仅用于screenshot".into());}
    if request.zoom_id.is_some() && request.operation != "screenshot" {return Err("zoomId仅用于screenshot".into());}
    if request.controls.is_some() && request.operation != "screenshot" {return Err("controls仅用于screenshot".into());}
    if request.crop.is_some() && request.operation != "screenshot" {return Err("crop仅用于screenshot".into());}
    if request.crop == Some(true) && request.window_id.is_none() {return Err("crop=true 需要搭配 windowId".into());}
    if request.region_space.as_deref().is_some_and(|s|!matches!(s,"source"|"image")) {return Err("regionSpace必须是source或image".into());}
    if request.region_space.as_deref()==Some("image") && request.region.is_none() {return Err("regionSpace=image需要region及最新snapshotId/imageId".into());}
    if request.monitor_id.is_some() && request.operation != "screenshot" {
        return Err("monitorId仅用于screenshot；act由imageId选择屏幕".into());
    }
    if max_edge != 0 && !(640..=3840).contains(&max_edge) {
        return Err("maxEdge允许0（原分辨率）或640–3840；本批次尚未执行".into());
    }
    if request.notes.as_ref().is_some_and(|s| s.chars().count() > 12000) {
        return Err("notes最多12000字符；本批次尚未执行".into());
    }
    if request
        .feedback
        .as_deref()
        .is_some_and(|s| !matches!(s, "screenshot" | "desktop" | "elements" | "none" | "auto"))
    {
        return Err("无效feedback".into());
    }
    if (request.query.is_some() || request.observe.is_some()) && request.operation != "windows" {
        return Err("query/observe仅用于windows".into());
    }
    if request.background.is_some() && !matches!(request.operation.as_str(), "windows" | "screenshot" | "elements" | "act") {
        return Err("background仅用于windows/screenshot/elements/act".into());
    }
    if request.operation != "elements" && (request.x.is_some() || request.y.is_some() || request.depth.is_some()) {
        return Err("x/y/depth 仅用于纯控件树观察（screenshot=false）".into());
    }
    if !matches!(request.operation.as_str(), "elements" | "screenshot") && (request.max_items.is_some() || request.filter.is_some()) {
        return Err("maxItems/filter 仅用于观察操作".into());
    }
    if matches!(request.operation.as_str(), "elements" | "screenshot") {
        if let Some(m) = request.max_items {
            if !(1..=120).contains(&m) {
                return Err("maxItems 允许 1–120".into());
            }
        }
        if request.filter.as_ref().is_some_and(|f| f.chars().count() > 60) {
            return Err("filter 最多 60 字符".into());
        }
    }
    if request.operation == "elements" {
        if request.background == Some(true) && (request.x.is_some() || request.y.is_some()) {
            return Err("elements 在 background=true 下需传 windowId，不接受 x/y".into());
        }
        if request.window_id.is_some() && (request.x.is_some() || request.y.is_some()) {
            return Err("elements 的 windowId 与 x/y 只能二选一：windowId 观察该窗口，x/y 观察该点最上层窗口".into());
        }
        if request.x.is_some() != request.y.is_some() {
            return Err("elements 的 x/y 需同时给出（图片像素），或都省略以观察截图时的前台窗口".into());
        }
        if request.x.is_some_and(|v| v < 0) || request.y.is_some_and(|v| v < 0) {
            return Err("elements 的 x/y 是图片像素，不能为负".into());
        }
        if !(1..=12).contains(&request.depth.unwrap_or(3)) {
            return Err("depth 允许 1–12，默认 3".into());
        }
    }
    if request.coordinate_space.is_some() && request.operation != "act" {
        return Err("coordinateSpace 仅用于 act".into());
    }
    if request.background == Some(true) && request.monitor_id.is_some() {
        return Err("后台模式不使用monitorId：Windows/macOS用windowId，Linux座席只有一个桌面".into());
    }
    // 先于桌面锁进入：Linux 首次会拉起座席（最多 2 秒），不应占着锁。
    let bg = request.background == Some(true);
    let _background = background::enter(bg)?;
    if request.operation == "recall" {
        let path = dunce::canonicalize(request.image_path.ok_or("recall缺少imagePath")?).map_err(err)?;
        let folder = dunce::canonicalize(shot_folder(&owner, "desktop-shots")).map_err(err)?;
        if !path.starts_with(folder) || !matches!(path.extension().and_then(|s| s.to_str()), Some("webp" | "jpg" | "png")) {
            return Err("只能回看本会话的桌面截图".into());
        }
        return Ok(json!({"images":[{"path":path}],"historical":true}));
    }
    if request.operation == "elements" {
        let _activity = crate::taskbar_status::activity("观察控件");
        let mut state = load_snapshot(&owner, bg);
        let prior = state.clone();
        let mut res = elements(&request, &mut state, &owner, bg)?;
        #[cfg(windows)]
        {
            let hint_wid = res["windowId"]
                .as_u64()
                .map(|v| v as u32)
                .or(request.window_id)
                .or_else(|| (!bg).then(|| foreground().ok().flatten().map(|(h, _)| h)).flatten());
            if let Some(hwid) = hint_wid {
                if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, hwid) {
                    res["browserHandoffHint"] = json!(hint);
                }
            }
        }
        if state.as_ref().map(|s| &s.id) != prior.as_ref().map(|s| &s.id) {
            preserve_parent_snapshot(&owner, bg, prior.as_ref());
        }
        store_snapshot(&owner, bg, state);
        return Ok(res);
    }
    let needs_slot_lock = match request.operation.as_str() {
        "windows" => request.observe == Some(true),
        "activate" | "screenshot" | "act" => true,
        _ => false,
    };
    let _in_flight = if needs_slot_lock {
        Some(InFlightSlotGuard::try_acquire(&owner, bg)?)
    } else {
        None
    };
    let mut state = load_snapshot(&owner, bg);
    let _activity = crate::taskbar_status::activity(match request.operation.as_str() {
        "windows" => "观察窗口",
        "screenshot" => "截取画面",
        "act" => "操作桌面",
        "activate" => "切换窗口",
        _ => "查看桌面记录",
    });
    match request.operation.as_str() {
        "windows" => {
            // One round-trip start: list windows and, on request, observe the bound target immediately.
            // 座席没有窗口管理器；xcap 的窗口枚举读的是用户自己的显示，后台下不能碰。
            let mut result = if bg && cfg!(target_os = "linux") { json!({"windows":[]}) } else { windows()? };
            if bg { result["background"] = background::info()?; }
            let all = result["windows"].as_array().cloned().unwrap_or_default();
            let mut target = request.window_id;
            let mut query_matched = true;
            if let Some(q) = request.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                let q = q.to_lowercase();
                let matched: Vec<Value> = all.iter().filter(|w| ["app", "title"].iter()
                    .any(|k| w[*k].as_str().is_some_and(|s| s.to_lowercase().contains(&q)))).cloned().collect();
                let usable: Vec<&Value> = matched.iter().filter(|w| w["minimized"] != true
                    && w["width"].as_u64().unwrap_or(0) > 32 && w["height"].as_u64().unwrap_or(0) > 32).collect();
                result["totalWindows"] = json!(all.len());
                result["query"] = json!(q);
                result["matchedCount"] = json!(matched.len());
                query_matched = !matched.is_empty();
                result["queryMatched"] = json!(query_matched);
                if target.is_none() {
                    target = resolve_windows_query_target(&usable, &q);
                }
                if matched.is_empty() {
                    result["next"] = json!("未匹配到 query，已返回完整窗口列表；可改选 windowId 或直接启动目标应用");
                    result["windows"] = json!(all);
                } else {
                    if usable.is_empty() {
                        result["next"] = json!("匹配窗口当前最小化或不可见；请先恢复或从列表改选");
                    } else if target.is_none() {
                        result["next"] = json!("query 匹配到多个窗口，请指定 windowId 后再观察或激活");
                    }
                    result["windows"] = json!(matched);
                }
            }
            if request.observe == Some(true)
                && (target.is_some()
                    || (!query_matched && !bg)
                    || request.query.as_deref().is_none_or(|q| q.trim().is_empty()))
            {
                let window_id = target;
                let prior = state.clone();
                let opts = CaptureOpts {
                    // Enable client-body OCR + toolbar `图标` detection across foreground desktop AND explicit target windows!
                    allow_ocr: !bg || window_id.is_some(),
                    // Never pair a newly observed window's UIA tree with a stale `cap=0ms` DXGI cached frame (`EV[05]`).
                    require_fresh: true,
                    ..CaptureOpts::default()
                };
                // Retry once if a newly launched app finishes focusing mid-capture (`截图期间焦点改变`).
                let cap_res = match capture(&owner, window_id, None, None, max_edge, opts, &mut state) {
                    Err(ref e) if e.contains("焦点改变") => {
                        capture(&owner, window_id, None, None, max_edge, opts, &mut state)
                    }
                    other => other,
                };
                match cap_res {
                    Ok(observed) => {
                        preserve_parent_snapshot(&owner, bg, prior.as_ref());
                        store_snapshot(&owner, bg, state);
                        result.as_object_mut().unwrap().extend(observed.as_object().unwrap().clone());
                        result["observedWindowId"] = json!(window_id);
                        if let Some(id) = window_id.filter(|_| !bg) {
                            let focused = result["foreground"][0].as_u64() == Some(id as u64);
                            result["observedWindowFocused"] = json!(focused);
                            if !focused { result["nextCall"] = json!({"operation":"activate","windowId":id}); }
                        }
                        result["observedBy"] = json!(if target.is_some() {"query/windowId"} else if bg {"background"} else {"desktop"});
                    }
                    Err(e) => result["observationError"] = json!(e),
                }
            }
            #[cfg(windows)]
            {
                let sole_listed_wid = result["windows"]
                    .as_array()
                    .filter(|arr| arr.len() == 1)
                    .and_then(|arr| arr[0]["windowId"].as_u64())
                    .map(|v| v as u32);
                let hint_wid = target
                    .or(sole_listed_wid)
                    .or_else(|| {
                        result
                            .get("foreground")
                            .and_then(|f| f.get(0))
                            .and_then(Value::as_u64)
                            .map(|v| v as u32)
                    });
                if let Some(hwid) = hint_wid {
                    if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, hwid) {
                        result["browserHandoffHint"] = json!(hint);
                    }
                }
            }
            Ok(result)
        }
        "activate" => {
            let id = request.window_id.ok_or("activate需要windows返回的windowId（不是pid）")?;
            let _lease = lease_input_cancellable("jianlai", Duration::from_secs(5), None)?;
            #[cfg(windows)]
            {
                if let Err(e) = begin_mutating_desktop_action() {
                    if let Some(snap) = state.as_mut() {
                        snap.invalidated = Some(snapshot_invalidation("user_intervened", false).into());
                        store_snapshot(&owner, bg, state);
                    }
                    let msg = e.strip_prefix(USER_INTERVENED_PREFIX).unwrap_or(&e).to_string();
                    return Ok(json!({"status":"user_intervened","activated":false,"error":msg}));
                }
                let target_info_pre = privilege::window_info_fast(id)
                    .ok_or_else(|| closed_window_error(Some(id)))?;
                privilege::check_window_writable(id)?;
                let target_pid = target_info_pre.pid;
                let had_prior_snapshot = state.is_some();
                if let Some(snap) = state.as_mut() {
                    snap.invalidated = Some("窗口已激活".into());
                }
                store_snapshot(&owner, bg, state.clone());
                uia::invalidate_cache();
                let was_restored = match bring_to_front(id) {
                    Ok(r) => r,
                    Err(e) => {
                        if let Some(msg) = e.strip_prefix(USER_INTERVENED_PREFIX) {
                            if let Some(snap) = state.as_mut() {
                                snap.invalidated = Some(snapshot_invalidation("user_intervened", true).into());
                                store_snapshot(&owner, bg, state);
                            }
                            return Ok(json!({"status":"user_intervened","activated":false,"error":msg}));
                        }
                        return Err(e);
                    }
                };
                let target_hwnd_raw = id as usize as windows_sys::Win32::Foundation::HWND;
                let poll_budget = if was_restored { 360 } else { 220 };
                let poll_deadline = Instant::now() + Duration::from_millis(poll_budget);
                let mut activated_fg = None;
                loop {
                    let target_visible = unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(target_hwnd_raw) != 0
                    };
                    if let Some((fg_hwnd, fg_pid)) = foreground()? {
                        let fg_matched =
                            privilege::is_same_window_or_owned_modal(id, target_pid, fg_hwnd, fg_pid);
                        if is_activate_satisfied(target_visible, fg_matched) {
                            activated_fg = Some((fg_hwnd, fg_pid));
                            break;
                        }
                    }
                    if Instant::now() >= poll_deadline {
                        break;
                    }
                    sleep_cancellable(Duration::from_millis(12))?;
                }
                if activated_fg.is_none() {
                    let target_visible = unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(target_hwnd_raw) != 0
                    };
                    return Err(activate_failure_message(target_visible).into());
                }
                let settle_cap_ms = if was_restored {
                    ACTIVATE_RESTORE_CAP_MS
                } else {
                    FAST_ACTIVATE_VISIBLE_CAP_MS
                };
                let mut result = capture(
                    &owner,
                    Some(id),
                    None,
                    None,
                    max_edge,
                    // J8.1: Single-window `activate` enables `<180ms` native-res OCR + `<5ms` toolbar `图标` detection,
                    // with tight `<= 360ms` settle cap on already-visible windows (`<= 720ms` when restoring minimized/hidden)!
                    CaptureOpts {
                        settle: true,
                        fast_activate_settle: !was_restored,
                        settle_hard_cap_ms: Some(settle_cap_ms),
                        allow_fg_change: true,
                        allow_ocr: true,
                        ..CaptureOpts::default()
                    },
                    &mut state,
                )
                .map_err(|e| {
                    if let Some(snap) = state.as_mut() {
                        snap.invalidated = Some(format!("窗口已激活，且上次截图失败：{e}"));
                        store_snapshot(&owner, bg, state.clone());
                    }
                    format_post_activate_capture_error(&e, had_prior_snapshot)
                })?;
                crate::agent_glow::mark_bot_control_active();
                let activated_fg_wid = state
                    .as_ref()
                    .and_then(|s| s.foreground)
                    .map(|(w, _)| w)
                    .or_else(|| activated_fg.map(|(w, _)| w))
                    .unwrap_or(id);
                store_snapshot(&owner, bg, state);
                result["activated"] = json!(true);
                if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, activated_fg_wid) {
                    result["browserHandoffHint"] = json!(hint);
                }
                Ok(result)
            }
            #[cfg(target_os = "macos")]
            {
                let target = window(id)?;
                let pid = target.pid().map_err(err)?;
                let title = target.title().unwrap_or_default();
                let had_prior_snapshot = state.is_some();
                if let Some(snap) = state.as_mut() {
                    snap.invalidated = Some("窗口已激活".into());
                }
                store_snapshot(&owner, bg, state.clone());
                background::mac_activate_window(pid, &title)?;
                let poll_deadline = Instant::now() + Duration::from_millis(300);
                let mut activated = false;
                loop {
                    if real_foreground().ok().flatten().is_some_and(|(_, fg_pid)| fg_pid == pid) {
                        activated = true;
                        break;
                    }
                    if Instant::now() >= poll_deadline {
                        break;
                    }
                    sleep_cancellable(Duration::from_millis(20))?;
                }
                if !activated {
                    return Err("macOS 未能确认目标窗口已切至前台；请确认辅助功能权限并观察当前桌面".into());
                }
                let mut result = capture(
                    &owner,
                    Some(id),
                    None,
                    None,
                    max_edge,
                    CaptureOpts { settle: true, allow_fg_change: true, allow_ocr: false, ..CaptureOpts::default() },
                    &mut state,
                )
                .map_err(|e| {
                    if let Some(snap) = state.as_mut() {
                        snap.invalidated = Some(format!("窗口已激活，且上次截图失败：{e}"));
                        store_snapshot(&owner, bg, state.clone());
                    }
                    format_post_activate_capture_error(&e, had_prior_snapshot)
                })?;
                store_snapshot(&owner, bg, state);
                result["activated"] = json!(true);
                Ok(result)
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                let _ = id;
                Err("activate当前支持Windows与macOS，请通过桌面可见入口切窗".into())
            }
        }
        "screenshot" => {
            if request.window_id.is_some() && request.monitor_id.is_some() {
                return Err("windowId和monitorId不能同时用于截图".into());
            }
            let (wid, mid, region, zoom_crop_window, zoom_clamped) = if let Some(cid) = request.zoom_id {
                let resolved_snap: Option<Snapshot> = match request.snapshot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(sid) => state
                        .as_ref()
                        .filter(|s| s.owner == owner && s.id == sid && s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))
                        .cloned()
                        .or_else(|| find_preserved_snapshot(&owner, bg, sid))
                        .or_else(|| find_owner_snapshot_by_id(&owner, sid).filter(|s| s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))),
                    None => state
                        .as_ref()
                        .filter(|s| s.owner == owner && s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))
                        .cloned(),
                };
                let snap = resolved_snap
                    .as_ref()
                    .ok_or("局部放大依据的快照已失效，请先重新 jianlai_view")?;
                if snap.background != bg {
                    return Err("局部放大依据的快照与本次 background 模式不一致，请重新观察".into());
                }
                let ctrl = snap.controls.iter().find(|c| c.id == cid
                    && request.image_id.as_deref().is_none_or(|img| img == c.image_id))
                    .ok_or_else(|| format!("控件编号 id={cid} 不在当前快照中，请核对最新 elements"))?;
                let shot = snap.shots.iter().find(|s| s.image_id == ctrl.image_id)
                    .ok_or("控件所属图片已失效")?;
                check_snapshot_geometry(snap, shot)?;
                let [rx, ry, rw, rh] = ctrl.rect;
                let pad = 48u32;
                let x0 = rx.saturating_sub(pad);
                let y0 = ry.saturating_sub(pad);
                let x1 = rx.saturating_add(rw).saturating_add(pad).min(shot.pixels.0);
                let y1 = ry.saturating_add(rh).saturating_add(pad).min(shot.pixels.1);
                let raw_crop = Region {
                    x: x0,
                    y: y0,
                    width: x1.saturating_sub(x0).max(1),
                    height: y1.saturating_sub(y0).max(1),
                };
                let crop = pad_zoom_image_region(raw_crop, shot.pixels);
                let clamped = crop.x != raw_crop.x
                    || crop.y != raw_crop.y
                    || crop.width != raw_crop.width
                    || crop.height != raw_crop.height;
                if let Some(wgc_wid) = shot.wgc_window {
                    // J3: Preserve WGC window-local `image_region(shot, crop)` so `zoom: { id }` actually zooms in occlusion-immunely!
                    (Some(wgc_wid), shot.host_monitor_id, Some(image_region(shot, crop)?), true, clamped)
                } else {
                    (snap.window, snap.window.is_none().then_some(shot.host_monitor_id.unwrap_or(shot.surface.id)), Some(image_region(shot, crop)?), false, clamped)
                }
            } else if request.region_space.as_deref() == Some("image") {
                let sid = request.snapshot_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let resolved_snap: Option<Snapshot> = match sid {
                    Some(id) => state
                        .as_ref()
                        .filter(|s| s.owner == owner && s.id == id && s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))
                        .cloned()
                        .or_else(|| find_preserved_snapshot(&owner, bg, id))
                        .or_else(|| find_owner_snapshot_by_id(&owner, id).filter(|s| s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))),
                    None => find_latest_full_snapshot(&owner, bg, state.as_ref()).or_else(|| {
                        state
                            .as_ref()
                            .filter(|s| s.owner == owner && s.background == bg && s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))
                            .cloned()
                    }),
                };
                let snap = resolved_snap.as_ref().ok_or("局部截图依据已失效，请先重新截图")?;
                if snap.background != bg { return Err("局部截图依据的快照与本次background模式不一致，请重新截图".into()); }
                let req_img = request.image_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let shot = action_shot(&snap.shots, req_img)?;
                check_snapshot_geometry(snap, shot)?;
                if request.window_id.is_some_and(|id| Some(id) != snap.window && Some(id) != shot.wgc_window)
                    || request.monitor_id.is_some_and(|id| snap.window.is_some() || shot.wgc_window.is_some() || id != shot.surface.id)
                {
                    return Err("局部截图目标与snapshotId/imageId不一致".into());
                }
                let raw_req = request.region.unwrap();
                raw_req.validate(shot.pixels)?;
                let padded_req = pad_zoom_image_region(raw_req, shot.pixels);
                let clamped = padded_req.x != raw_req.x
                    || padded_req.y != raw_req.y
                    || padded_req.width != raw_req.width
                    || padded_req.height != raw_req.height;
                let target_region = image_region(shot, padded_req)?;
                if let Some(wgc_wid) = shot.wgc_window {
                    // J3: Keep `regionSpace="image"` in WGC window-pixel space so occluding windows never leak into zoom crops!
                    (Some(wgc_wid), shot.host_monitor_id, Some(target_region), true, clamped)
                } else {
                    (snap.window, snap.window.is_none().then_some(shot.host_monitor_id.unwrap_or(shot.surface.id)), Some(target_region), false, clamped)
                }
            } else {
                let (eff_wid, eff_mid) = if request.region.is_some() && request.window_id.is_none() && request.monitor_id.is_none() {
                    resolve_default_source_zoom_target(
                        &owner,
                        bg,
                        request.snapshot_id.as_deref(),
                        request.image_id.as_deref(),
                        state.as_ref(),
                    )?
                } else {
                    (request.window_id, request.monitor_id)
                };
                let auto_crop = match request.crop {
                    Some(explicit) => explicit,
                    None => {
                        #[cfg(windows)]
                        {
                            if let Some(wid) = eff_wid.filter(|_| !bg) {
                                let fg_pair = foreground().ok().flatten();
                                let fg_hwnd = fg_pair.map(|(h, _)| h);
                                let host_info = privilege::window_info_fast(wid);
                                let owned_popup = if fg_hwnd == Some(wid) {
                                    None
                                } else {
                                    resolve_owned_foreground_popup_for_view(
                                        wid,
                                        fg_pair,
                                        host_info.as_ref(),
                                    )
                                };
                                let fg_is_owned_popup = owned_popup.is_some();
                                let has_foreign_occluders = if fg_hwnd == Some(wid) {
                                    occluders_intersect_window_rect(
                                        &foreign_occluders_above(wid),
                                        host_info.as_ref().map(|i| i.rect),
                                    )
                                } else if let Some((fg_popup_rect, ref trusted_hwnds)) = owned_popup
                                {
                                    occluders_intersect_window_rect(
                                        &foreign_occluders_above_with_context(
                                            wid,
                                            fg_popup_rect,
                                            trusted_hwnds,
                                        ),
                                        host_info.as_ref().map(|i| i.rect),
                                    )
                                } else {
                                    false
                                };
                                should_auto_crop_window_view(
                                    None,
                                    Some(wid),
                                    bg,
                                    fg_hwnd,
                                    fg_is_owned_popup,
                                    has_foreign_occluders,
                                )
                            } else {
                                false
                            }
                        }
                        #[cfg(not(windows))]
                        {
                            false
                        }
                    }
                };
                (eff_wid, eff_mid, request.region, auto_crop, false)
            };
            let prior = state.clone();
            let opts = CaptureOpts {
                controls: request.controls.unwrap_or(true),
                filter: request.filter.as_deref(),
                max_items: request.max_items,
                settle: false,
                allow_fg_change: false,
                crop_to_window: zoom_crop_window,
                allow_ocr: true,
                zoom_clamped,
                ..CaptureOpts::default()
            };
            let mut result = capture(&owner, wid, mid, region, max_edge, opts, &mut state)?;
            #[cfg(windows)]
            {
                let hint_wid = wid
                    .or_else(|| result["windowId"].as_u64().map(|v| v as u32))
                    .or_else(|| {
                        (!bg)
                            .then(|| {
                                result
                                    .get("foreground")
                                    .and_then(|f| f.get(0))
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32)
                            })
                            .flatten()
                    });
                if let Some(hwid) = hint_wid {
                    if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, hwid) {
                        result["browserHandoffHint"] = json!(hint);
                    }
                }
            }
            let is_zoom_capture = request.zoom_id.is_some() || request.region.is_some();
            let full_parent = is_zoom_capture
                .then(|| find_latest_full_snapshot(&owner, bg, prior.as_ref()))
                .flatten();
            if let Some(parent_to_keep) = full_parent {
                // Keep full-view parent in `DESKTOP` as the safe default omitted-`snapshotId` target,
                // while storing the zoom `Snapshot` in `DESKTOP_HISTORY` for explicit `snapshotId` or `-region-` `imageId`!
                preserve_parent_snapshot(&owner, bg, prior.as_ref());
                preserve_parent_snapshot(&owner, bg, state.as_ref());
                store_snapshot(&owner, bg, Some(parent_to_keep));
            } else {
                preserve_parent_snapshot(&owner, bg, prior.as_ref());
                store_snapshot(&owner, bg, state);
            }
            Ok(result)
        }
        "act" => {
            let mut bound_based_on: Option<String> = request
                .snapshot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let act_res: Result<Value> = (|| {
            let actions = request.actions.as_deref().ok_or("缺少actions")?;
            if actions.is_empty() || actions.len() > 16 {
                return Err("每次需要1至16个动作".into());
            }
            #[cfg(windows)]
            if let Some(req_wid) = request.window_id {
                ensure_window_exists(req_wid)?;
            }
            match request.coordinate_space.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None | Some("image") => {}
                Some("screen") => return act_on_screen(&request, actions),
                Some(other) => return Err(format!("coordinateSpace 只允许 image 或 screen，收到 {other}")),
            }
            if actions.iter().all(|a| matches!(a.action.as_str(), "wait" | "wait_until")) {
                let snap = state.as_ref();
                if snap.is_some_and(|s| s.owner != owner || s.background != bg) {
                    return Err("等待观察不能使用其它会话或不同background模式的快照，请先重新截图".into());
                }
                if let Some(sid) = request.snapshot_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some(other) = find_any_snapshot_by_id(sid) {
                        if other.owner != owner || other.background != bg {
                            return Err("等待观察不能使用其它会话或不同background模式的快照，请先重新截图".into());
                        }
                    }
                }
                if snap.is_some_and(|s| s.window.is_some() && request.window_id.is_some() && s.window != request.window_id) {
                    return Err("windowId与截图不符".into());
                }
                for (index, a) in actions.iter().enumerate() {
                    validate(a, None).map_err(|e| format!("actions[{index}].{e}"))?;
                }
                if bound_based_on.is_none() {
                    bound_based_on = snap
                        .filter(|s| s.invalidated.is_none() && s.taken.elapsed() <= Duration::from_secs(180))
                        .map(|s| s.id.clone());
                }
                let bound_shot = snap.and_then(|s| {
                    action_shot(&s.shots, request.image_id.as_deref())
                        .ok()
                        .or_else(|| s.shots.first().filter(|first| s.shots.iter().all(|x| x.surface.id == first.surface.id)))
                        .cloned()
                });
                let base_raw = snap.and_then(|s| {
                    bound_shot
                        .as_ref()
                        .and_then(|sh| s.raw_resize_cache.iter().find(|c| c.stream == sh.image_id))
                        .map(|c| Arc::clone(&c.raw))
                });
                let fg_hwnd = request.window_id.or_else(|| snap.and_then(|s| s.foreground.map(|(h, _)| h)));
                let window_id = request.window_id.or_else(|| snap.and_then(|s| s.window));
                let max_edge = request.max_edge.or_else(|| snap.map(|s| s.max_edge)).unwrap_or(1600);
                let mut wait_reports = Vec::new();
                let mut completed_waits = 0usize;
                let mut wait_failure: Option<String> = None;
                for a in actions {
                    if a.action == "wait" {
                        let duration = Duration::from_millis(a.ms.unwrap_or(250));
                        let started = Instant::now();
                        #[cfg(windows)]
                        if actions.len() == 1 && request.feedback.as_deref() == Some("auto") && !bg
                            && duration >= Duration::from_millis(1500) && request.image_id.is_none()
                        {
                            if let Some(s) = snap.filter(|s| request.snapshot_id.as_ref().is_none_or(|id| *id == s.id)
                                && s.foreground.map(|f| f.0) == fg_hwnd) {
                                match feedback::wait_for_report(s, duration) {
                                    Ok(Some(report)) => {
                                        wait_reports.push(report);
                                        completed_waits += 1;
                                        continue;
                                    }
                                    Err(e) => { wait_failure = Some(e); break; }
                                    Ok(None) => {}
                                }
                            }
                        }
                        if let Err(e) = sleep_cancellable(duration.saturating_sub(started.elapsed())) {
                            wait_failure = Some(e);
                            break;
                        }
                    } else {
                        match execute_wait_until(a, bound_shot.as_ref(), base_raw.as_ref(), fg_hwnd) {
                            Ok(rep) => wait_reports.push(rep),
                            Err(e) => {
                                wait_failure = Some(e);
                                break;
                            }
                        }
                    }
                    completed_waits += 1;
                }
                #[cfg(windows)]
                uia::invalidate_cache();
                let (status, error_out) = finalize_status_and_error(wait_failure, false);
                let mut result = json!({
                    "status": status,
                    "completedActions": completed_waits,
                    "inputAttempted": false,
                    "error": error_out,
                });
                if !wait_reports.is_empty() {
                    result["waitUntil"] = json!(wait_reports);
                }
                let auto = request.feedback.as_deref() == Some("auto");
                let control_wait = actions.iter().all(|a| matches!(a.condition.as_deref(),
                    Some("control_appear" | "control_disappear")));
                if status == "executed" && (request.feedback.as_deref() == Some("elements") || (auto && control_wait)) {
                    attach_elements_feedback(&owner, fg_hwnd.or(window_id), &mut state, &mut result, auto.then_some(actions));
                }
                if result["feedbackMode"] == "elements" || (request.feedback.as_deref() == Some("elements") && status == "executed") {
                    store_snapshot(&owner, bg, state);
                } else if request.feedback.as_deref() != Some("none") {
                    let desktop = request.feedback.as_deref() == Some("desktop");
                    let wgc_wid = if bg || desktop { None } else { bound_shot.as_ref().and_then(|s| s.wgc_window) };
                    let cap_window = if bg {
                        window_id
                    } else if desktop {
                        None
                    } else {
                        wgc_wid.or(request.window_id)
                    };
                    let monitor_id = if bg || desktop || cap_window.is_some() {
                        None
                    } else {
                        bound_shot.as_ref().and_then(|s| s.host_monitor_id.or(Some(s.surface.id)))
                    };
                    let opts = CaptureOpts {
                        allow_fg_change: true,
                        crop_to_window: wgc_wid.is_some(),
                        allow_ocr: !bg || cap_window.is_some(),
                        ocr_timeout: POST_ACT_OCR_TIMEOUT,
                        ..CaptureOpts::default()
                    };
                    match capture(&owner, cap_window, monitor_id, None, max_edge, opts, &mut state) {
                        Ok(value) => result.as_object_mut().unwrap().extend(value.as_object().unwrap().clone()),
                        Err(e) => result["observationError"] = json!(e),
                    }
                    #[cfg(windows)]
                    feedback::attach_observation(&mut result, state.as_ref());
                    store_snapshot(&owner, bg, state);
                }
                return Ok(result);
            }
            // 座席是 Xvfb（X11），与用户会话是否 Wayland 无关。
            if !bg && cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
                return Err(
                    "剑来 Linux 输入当前仅支持 X11；Wayland 不会静默使用 XWayland 操作".into(),
                );
            }
            // P1 Focus/WindowId Guard: When caller explicitly passes `windowId` with omitted `snapshotId` in foreground mode:
            // 1) If `windowId` is ALREADY the focused foreground window and the batch uses only keyboard / `target` / `wait`
            //    actions (zero stale `id` or image `x/y`), bootstrap a fresh baseline for `windowId` so `Ctrl+T` / `type`
            //    succeeds in 1 round-trip even when a prior snapshot belonged to an earlier window (e.g. before `Start-Process`);
            // 2) Otherwise, if an active snapshot belonged to a DIFFERENT foreground window, never bind to that wrong window's
            //    coordinates/controls — observe `windowId` cleanly instead!
            if !bg
                && request
                    .snapshot_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                if let Some(req_wid) = request.window_id {
                    let snap_matches_req = state.as_ref().is_some_and(|s| {
                        s.owner == owner
                            && s.background == bg
                            && s.invalidated.is_none()
                            && s.taken.elapsed() <= Duration::from_secs(180)
                            && (s.window == Some(req_wid)
                                || s.foreground.map(|(h, _)| h) == Some(req_wid))
                    });
                    if !snap_matches_req {
                        let live_fg = foreground().ok().flatten();
                        if is_pure_window_scoped_batch(actions)
                            && live_fg.is_some_and(|(fh, _)| fh == req_wid)
                        {
                            if let Some(boot) = bootstrap_focused_window_snapshot(
                                &owner,
                                req_wid,
                                live_fg.unwrap(),
                                max_edge,
                                state.as_ref(),
                            )? {
                                state = Some(boot);
                            }
                        } else if state.as_ref().is_some_and(|s| {
                            s.owner == owner
                                && s.background == bg
                                && s.invalidated.is_none()
                                && s.taken.elapsed() <= Duration::from_secs(180)
                        }) {
                            let mut result = json!({
                                "status": "not_executed",
                                "completedActions": 0,
                                "inputAttempted": false,
                                "error": "当前快照属于其它窗口，已附目标 windowId 的最新观察；请核对焦点与新图后再决策",
                            });
                            let desktop = request.feedback.as_deref() == Some("desktop");
                            let cap_wid = if desktop { None } else { Some(req_wid) };
                            let opts = CaptureOpts {
                                allow_fg_change: true,
                                allow_ocr: cap_wid.is_some(),
                                ..CaptureOpts::default()
                            };
                            let cap_res = match capture(&owner, cap_wid, None, None, max_edge, opts, &mut state) {
                                Err(ref e) if e.contains("焦点改变") => {
                                    capture(&owner, cap_wid, None, None, max_edge, opts, &mut state)
                                }
                                other => other,
                            };
                            match cap_res {
                                Ok(observed) => {
                                    result.as_object_mut().unwrap().extend(observed.as_object().unwrap().clone());
                                    result["observedWindowId"] = json!(cap_wid);
                                }
                                Err(e) => {
                                    result["observationError"] = json!(e);
                                }
                            }
                            store_snapshot(&owner, bg, state);
                            return Ok(result);
                        }
                    }
                }
            }
            // Post-`zoom` coordinate safety (`b204` Line 34–35):
            // 1) Explicit `snapshotId` resolves either `DESKTOP` or `DESKTOP_HISTORY` (e.g. a zoom `Snapshot`);
            // 2) Omitted `snapshotId` with an explicit `-region-` `imageId` resolves that zoom `Snapshot` in `DESKTOP_HISTORY`;
            // 3) Omitted `snapshotId` without a `-region-` `imageId` ALWAYS prefers the full-view parent `Snapshot`
            //    so full-screen `(x, y)` never accidentally clicks inside an upscaled zoom crop!
            if let Some(req_sid) = request
                .snapshot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let matches_head = state.as_ref().is_some_and(|s| s.id == req_sid);
                if !matches_head {
                    if let Some(preserved) = find_preserved_snapshot(&owner, bg, req_sid) {
                        state = Some(preserved);
                    }
                }
            } else if let Some(req_img) = request
                .image_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let head_has_img = state
                    .as_ref()
                    .is_some_and(|s| s.shots.iter().any(|sh| sh.image_id == req_img));
                if !head_has_img {
                    if let Some(matched_snap) =
                        find_snapshot_by_image_id(&owner, bg, state.as_ref(), req_img)
                    {
                        state = Some(matched_snap);
                    }
                }
            } else if state
                .as_ref()
                .is_some_and(|s| s.shots.iter().any(|sh| sh.region.is_some()))
            {
                if let Some(full_parent) = find_latest_full_snapshot(&owner, bg, None) {
                    state = Some(full_parent);
                }
            }
            let live_fg_hwnd_for_bind = if bg {
                None
            } else {
                foreground().ok().flatten().map(|(h, _)| h)
            };
            let (current, rebound_action_invalidated) = bind_input_snapshot_for_actions(
                &mut request.snapshot_id,
                state.as_ref(),
                &owner,
                bg,
                actions,
                live_fg_hwnd_for_bind,
            );
            bound_based_on = request.snapshot_id.clone();
            let missing_snapshot = request.snapshot_id.is_none();
            if missing_snapshot || current.is_some_and(|snap| Some(&snap.id) != request.snapshot_id.as_ref()) {
                // Reject, never replay. Keep the latest usable observation instead of rotating IDs/images
                // on every parameter error; check_target still validates it before any subsequent input.
                let mut result = json!({"status":"not_executed","completedActions":0,"inputAttempted":false});
                if missing_snapshot {
                    result["required"] = json!(["observation"]);
                    result["errorCode"] = json!("observation_required");
                    if let Some(reason) = state
                        .as_ref()
                        .filter(|s| s.owner == owner && s.background == bg)
                        .and_then(|s| s.invalidated.as_deref())
                    {
                        result["invalidationReason"] = json!(reason);
                        result["error"] = json!(format!(
                            "先前快照已失效（{reason}），且尚无新的可用观察；本批次未执行。请先调用 jianlai_view 重新观察目标画面再决策，不要继续复用旧图坐标。"
                        ));
                    } else {
                        result["error"] = json!("没有本会话同模式的可用观察；本批次未执行。先观察目标画面再决策，不需要补填 snapshotId。");
                    }
                } else {
                    result["required"] = json!(["snapshotId"]);
                    result["errorCode"] = json!("stale_snapshot_id");
                    result["error"] = json!("旧snapshotId不可用于输入；最新快照仍可用，未执行、未重新截图。请核对最新图及completedActions，不要重放已执行动作。");
                }
                if let Some(snap) = current {
                    result["snapshotId"] = json!(snap.id);
                    result["snapshotPreserved"] = json!(true);
                    result["imageIds"] = json!(snap.shots.iter().map(|shot| &shot.image_id).collect::<Vec<_>>());
                    result["nextArguments"] = json!({"operation":"act","snapshotId":snap.id});
                    if snap.shots.len() == 1 { result["nextArguments"]["imageId"] = json!(snap.shots[0].image_id); }
                    result["next"] = json!("使用已有最新图片和 nextArguments 修正参数，重新决策剩余 actions；不要重放已执行动作。若上下文中已看不到该图，先用 recall 回看或重新 screenshot，不要凭记忆操作。");
                } else {
                    result["next"] = json!("当前没有本会话未失效的同模式观察；先 windows(observe:true) 或 screenshot 看目标画面，再决策剩余动作。snapshotId 可省略。");
                }
                return Ok(result);
            }
            if state.is_none() {
                let mut result = json!({"status":"not_executed","completedActions":0,"error":"没有可用快照，附当前观察；基于新图重新决策"});
                observe(&owner, request.window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                store_snapshot(&owner, bg, state);
                return Ok(result);
            }
            let snap = state.as_ref().unwrap();
            if snap.owner != owner {
                return Err("快照无效或已过期，请重新截图；不能重放动作".into());
            }
            if Some(&snap.id) != request.snapshot_id.as_ref() {
                let window_id = snap.window;
                let max_edge = snap.max_edge;
                let mut result = json!({"status":"not_executed","completedActions":0,
                    "error":"旧snapshotId已失效，附当前观察；请基于新图重新决策，不自动重放"});
                observe(&owner, window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                store_snapshot(&owner, bg, state);
                return Ok(result);
            }
            if !rebound_action_invalidated {
                if let Some(reason) = snap.invalidated.clone() {
                    let window_id = snap.window;
                    let max_edge = snap.max_edge;
                    let mut result = json!({"status":"not_executed","completedActions":0,
                        "error":format!("快照在截图后被其它工具改变的画面作废：{reason}；附当前观察，请基于新图重新决策")});
                    observe(&owner, window_id, None, request.feedback.as_deref() == Some("desktop"), max_edge, &mut state, &mut result);
                    store_snapshot(&owner, bg, state);
                    return Ok(result);
                }
            }
            if snap.background != bg {
                // 绝不让「想后台」的请求落到真实输入上，反过来也一样。
                return Err(if bg { "当前快照是前台截图；后台 act 需要先用 background:true 截图，本次不会改用真实输入" }
                    else { "当前快照是后台截图；act 也必须带 background:true，本次不会改用真实输入" }.into());
            }
            if snap.window.is_some() && request.window_id.is_some() && request.window_id != snap.window {
                return Err("windowId与截图不符".into());
            }
            let shot = action_shot(&snap.shots, request.image_id.as_deref())?.clone();
            let mut actions = match resolve_actions(actions, snap, &shot, bg) {
                Ok(resolved) => resolved,
                Err(e) => return Ok(json!({"status":"not_executed","completedActions":0,
                    "error":format!("{e}；本批次尚未执行")})),
            };
            for (index, a) in actions.iter().enumerate() {
                if let Err(e) = validate(a, Some(&shot)).and_then(|_| if bg { background::validate(a) } else { Ok(()) }) {
                    return Ok(json!({"status":"not_executed","completedActions":0,
                        "error":format!("actions[{index}].{e}；本批次尚未执行")}));
                }
            }
            let max_edge = request.max_edge.unwrap_or(snap.max_edge);

            // M4 Windows Strict Zero-Focus Background Engine (`WinBgEngine` — 全后台无感):
            // NEVER acquires `INPUT_LEASE`, NEVER constructs `Enigo` or calls `SendInput`,
            // NEVER calls `SetForegroundWindow`, and NEVER touches the OS clipboard!
            #[cfg(windows)]
            if bg {
                let target_hwnd = snap
                    .window
                    .or(shot.wgc_window)
                    .ok_or("Windows 后台无感操作需要绑定目标窗口快照")?;
                let mut snap = state.take().unwrap();
                let snap_id = snap.id.clone();
                let pre_disabled_buttons = snap.last_disabled_buttons.clone();
                store_snapshot(&owner, bg, None);
                let pre_seen = snap
                    .delivered
                    .iter()
                    .find(|d| d.stream == shot.image_id)
                    .map(|d| Arc::clone(&d.seen));
                let trailing_wait_plan =
                    plan_trailing_wait_folding(&actions, request.feedback.as_deref());
                let post_input_debounce = trailing_wait_plan
                    .is_some_and(|(ws, wm)| batch_has_post_input_debounce(&actions, ws, wm));
                let real_actions_len = trailing_wait_plan
                    .map(|(idx, _)| idx)
                    .unwrap_or(actions.len());
                let will_settle_feedback = !matches!(request.feedback.as_deref(), Some("none" | "elements"))
                    && (should_settle_after(&actions, real_actions_len) || trailing_wait_plan.is_some());
                let mut completed = 0usize;
                let mut attempted = false;
                let mut failure: Option<String> = None;
                let mut semantic_applied: Vec<Value> = Vec::new();
                let mut all_semantic_verified = true;
                let mut last_real_epoch: Option<reactive_bus::ActionEpoch> = None;
                let mut trailing_wait_absorbed_ms: Option<u64> = None;
                let mut trailing_wait_pre_elapsed_ms: u64 = 0;

                for index in 0..actions.len() {
                    if is_cancelled() {
                        failure = Some(CANCELLED.to_string());
                        break;
                    }
                    if let Some((wait_start, wait_ms)) = trailing_wait_plan {
                        if index >= wait_start {
                            trailing_wait_absorbed_ms = Some(wait_ms);
                            completed += 1;
                            continue;
                        }
                    }
                    let epoch = reactive_bus::begin_action_epoch(Some(target_hwnd));
                    match execute_win_bg_action(&mut actions[index], target_hwnd, &shot, &snap) {
                        Ok(sem_opt) => {
                            let is_wait = matches!(actions[index].action.as_str(), "wait" | "wait_until");
                            if !is_wait {
                                last_real_epoch = Some(epoch);
                            }
                            attempted |= !is_wait;
                            let mut step_verified = false;
                            if let Some((method, detail, verified)) = sem_opt {
                                record_semantic_input(&mut actions[index], method, verified);
                                step_verified = verified;
                                semantic_applied.push(json!({
                                    "index": index,
                                    "action": actions[index].action,
                                    "id": actions[index].id,
                                    "method": method,
                                    "detail": detail,
                                    "verified": verified,
                                }));
                            }
                            if !is_wait && !step_verified {
                                all_semantic_verified = false;
                            }
                            uia::invalidate_cache();
                            completed += 1;
                            if let Some((wait_start, wait_ms)) = trailing_wait_plan {
                                if index + 1 == wait_start {
                                    let min_floor =
                                        Duration::from_millis(wait_ms.min(TRAILING_WAIT_MIN_REACTION_MS));
                                    let step_started = Instant::now();
                                    if let Err(e) = reactive_bus::wait_causal_quiet_with_min_floor(
                                        epoch,
                                        min_floor,
                                        Duration::from_millis(wait_ms.min(110)).max(min_floor),
                                        Duration::from_millis(28),
                                        Duration::from_millis(wait_ms.min(150)).max(min_floor),
                                    ) {
                                        failure = Some(e);
                                        break;
                                    }
                                    trailing_wait_pre_elapsed_ms =
                                        step_started.elapsed().as_millis() as u64;
                                    continue;
                                }
                            }
                            let delay = action_delay_for_batch(&actions, index, will_settle_feedback);
                            if step_verified {
                                let fast = semantic_verified_delay(delay, index + 1 == actions.len());
                                if let Err(e) = sleep_cancellable(fast) {
                                    failure = Some(e);
                                    break;
                                }
                            } else if !delay.is_zero() {
                                if actions[index].action == "scroll"
                                    && will_settle_feedback
                                    && index + 1 == actions.len()
                                {
                                    if let Err(e) = sleep_cancellable(delay) {
                                        failure = Some(e);
                                        break;
                                    }
                                } else if let Err(e) = reactive_bus::wait_causal_quiet(
                                    epoch,
                                    Duration::from_millis(55).min(delay),
                                    Duration::from_millis(28),
                                    delay,
                                ) {
                                    failure = Some(e);
                                    break;
                                }
                            }
                        }
                        Err(WinBgStepError::RequiresForeground { reason, detail, hint }) => {
                            if completed == 0 {
                                store_snapshot(&owner, bg, Some(snap));
                                return Ok(format_requires_foreground_result(
                                    reason,
                                    &detail,
                                    hint,
                                    Some(target_hwnd),
                                    0,
                                    Some(&snap_id),
                                ));
                            }
                            snap.invalidated = Some("后台部分动作已执行，请先观察新画面".into());
                            state = Some(snap);
                            let mut res = format_requires_foreground_result(
                                reason,
                                &detail,
                                hint,
                                Some(target_hwnd),
                                completed,
                                None,
                            );
                            if !semantic_applied.is_empty() {
                                res["semanticActions"] = json!(semantic_applied);
                            }
                            if let Some(notice) = executed_notice(&actions, completed, request.notes.as_deref()) {
                                res["executedNotice"] = json!(notice);
                            }
                            attach_action_receipts(&actions, completed, &mut res);
                            if request.feedback.as_deref() != Some("none") {
                                let partial_scroll_only = is_scroll_only_settle(&actions, completed);
                                observe_with_opts(
                                    &owner,
                                    Some(target_hwnd),
                                    None,
                                    false,
                                    max_edge,
                                    CaptureOpts {
                                        settle: should_settle_after(&actions, completed),
                                        fast_scroll_settle: partial_scroll_only,
                                        settle_hard_cap_ms: Some(if partial_scroll_only {
                                            SCROLL_SETTLE_SAMPLE_CAP_MS
                                        } else {
                                            POST_ACT_DEFAULT_SETTLE_CAP_MS
                                        }),
                                        allow_fg_change: true,
                                        allow_ocr: false,
                                        ..CaptureOpts::default()
                                    },
                                    &mut state,
                                    &mut res,
                                );
                            }
                            attach_act_enabled_actions(
                                &mut res,
                                completed,
                                &snap_id,
                                pre_disabled_buttons.as_ref(),
                                state.as_ref(),
                            );
                            store_snapshot(&owner, bg, state);
                            return Ok(res);
                        }
                        Err(WinBgStepError::Fatal(e)) => {
                            failure = Some(e);
                            break;
                        }
                    }
                }

                snap.invalidated = Some("后台动作已执行，请先观察新画面，不重放输入".into());
                state = Some(snap);
                let (status, error_out) = finalize_status_and_error(failure, attempted);
                let has_failure = status != "executed";
                let mut result = json!({
                    "status": status,
                    "completedActions": completed,
                    "inputAttempted": attempted,
                    "backgroundMode": "wgc-uia-semantic",
                    "error": error_out,
                });
                if !semantic_applied.is_empty() {
                    result["semanticActions"] = json!(semantic_applied);
                    if all_semantic_verified && attempted {
                        result["_allSemanticVerified"] = json!(true);
                    }
                }
                if let Some(notice) = executed_notice(&actions, completed, request.notes.as_deref()) {
                    result["executedNotice"] = json!(notice);
                }
                attach_action_receipts(&actions, completed, &mut result);
                let use_elements_fb = !has_failure
                    && (request.feedback.as_deref() == Some("elements")
                        || (request.feedback.as_deref() == Some("auto")
                            && completed > 0
                            && all_semantic_verified));
                if use_elements_fb {
                    if let (Some(wait_ms), Some(ep)) = (trailing_wait_absorbed_ms, last_real_epoch)
                    {
                        let total_cap =
                            causal_settle_hard_cap_ms(wait_ms, post_input_debounce)
                                .max(DEFAULT_SETTLE_BUDGET_MS);
                        let rem_max = Duration::from_millis(
                            total_cap.saturating_sub(trailing_wait_pre_elapsed_ms),
                        );
                        if !rem_max.is_zero() {
                            let floor_target = post_input_debounce_floor_ms(wait_ms, post_input_debounce)
                                .max(wait_ms.min(TRAILING_WAIT_MIN_REACTION_MS));
                            let rem_floor = Duration::from_millis(
                                floor_target.saturating_sub(trailing_wait_pre_elapsed_ms),
                            );
                            let rem_react = Duration::from_millis(
                                wait_ms
                                    .min(TRAILING_WAIT_REACTION_CAP_MS)
                                    .max(floor_target)
                                    .saturating_sub(trailing_wait_pre_elapsed_ms),
                            );
                            let _ = reactive_bus::wait_causal_quiet_with_min_floor(
                                ep,
                                rem_floor,
                                rem_react,
                                Duration::from_millis(65),
                                rem_max,
                            );
                        }
                    }
                    attach_elements_feedback(
                        &owner,
                        Some(target_hwnd),
                        &mut state,
                        &mut result,
                        (request.feedback.as_deref() == Some("auto")).then_some(&actions),
                    );
                }
                let needs_capture = !use_elements_fb || (request.feedback.as_deref() == Some("auto") && result["feedbackMode"] != "elements");
                if needs_capture && (has_failure || request.feedback.as_deref() != Some("none")) {
                    let scroll_only_settle = trailing_wait_absorbed_ms.is_none()
                        && is_scroll_only_settle(&actions, completed);
                    observe_with_opts(
                        &owner,
                        Some(target_hwnd),
                        None,
                        false,
                        max_edge,
                        CaptureOpts {
                            settle: should_settle_after(&actions, completed)
                                || trailing_wait_absorbed_ms.is_some(),
                            fast_scroll_settle: scroll_only_settle,
                            settle_hard_cap_ms: trailing_wait_absorbed_ms.is_none().then_some(
                                if scroll_only_settle {
                                    SCROLL_SETTLE_SAMPLE_CAP_MS
                                } else {
                                    POST_ACT_DEFAULT_SETTLE_CAP_MS
                                },
                            ),
                            allow_fg_change: true,
                            allow_ocr: false,
                            trailing_wait_budget_ms: trailing_wait_absorbed_ms,
                            trailing_wait_elapsed_ms: trailing_wait_pre_elapsed_ms,
                            post_input_debounce,
                            causal_epoch: last_real_epoch,
                            ..CaptureOpts::default()
                        },
                        &mut state,
                        &mut result,
                    );
                } else if needs_capture && state.as_ref().is_some_and(|s| s.invalidated.is_some()) {
                    result["snapshotInvalidated"] = json!(true);
                }
                let after_seen = state
                    .as_ref()
                    .and_then(|s| s.delivered.iter().find(|d| d.stream == shot.image_id))
                    .map(|d| Arc::clone(&d.seen));
                let elements_changed = result["elementsDiff"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty());
                result["delta"] = compute_post_action_delta(
                    None,
                    None,
                    pre_seen.as_deref(),
                    after_seen.as_deref(),
                    None,
                    elements_changed,
                );
                attach_act_enabled_actions(
                    &mut result,
                    completed,
                    &snap_id,
                    pre_disabled_buttons.as_ref(),
                    state.as_ref(),
                );
                if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, target_hwnd) {
                    result["browserHandoffHint"] = json!(hint);
                }
                store_snapshot(&owner, bg, state);
                return Ok(result);
            }

            // 后台不注入真实输入：不占输入闸门（不挡用户的 Chrome），也不能记为「刚注入」掩盖用户的真实操作。
            let _lease = if bg { None } else { Some(lease_input_cancellable("jianlai", Duration::from_secs(5), None)?) };
            // #46 B1: Use `host_monitor_id` / `wgc_window` for feedback instead of passing a window HWND as `monitor_id`.
            let feedback_wgc = if bg { None } else { shot.wgc_window };
            let feedback_window = if bg {
                snap.window
            } else {
                feedback_wgc.or(request.window_id).or(snap.window)
            };
            let monitor_id = if snap.window.is_some() || feedback_wgc.is_some() {
                None
            } else {
                shot.host_monitor_id.or(Some(shot.surface.id))
            };
            let direct = bg && cfg!(target_os = "macos");
            let mut enigo = if direct { None } else {
                Some(Enigo::new(&if bg { background::seat_settings()? } else { Settings::default() }).map_err(err)?)
            };
            let foreground_before = if direct { real_foreground().ok().flatten() } else { None };
            // Consume before the first OS event; all later failures are explicitly non-retryable.
            let mut snap = state.take().unwrap();
            store_snapshot(&owner, bg, None);
            let pre_fg = snap.foreground;
            #[cfg(windows)]
            let pre_dialog_meta = pre_fg.map(|(pre_wid, _)| {
                let was_dialog = privilege::window_info_fast(pre_wid)
                    .map(|info| {
                        info.class == "#32770"
                            || info.class == "Credential Dialog Xaml Host"
                            || info.class == "#32768"
                            || info.class.contains("Popup")
                            || !privilege::is_browser_exe_stem(&info.exe_stem)
                            || info.rect.2 <= 900
                            || info.rect.3 <= 760
                    })
                    .unwrap_or(true);
                (pre_wid, was_dialog)
            });
            let pre_seen = snap
                .delivered
                .iter()
                .find(|d| d.stream == shot.image_id)
                .map(|d| Arc::clone(&d.seen));
            let trailing_wait_plan =
                plan_trailing_wait_folding(&actions, request.feedback.as_deref());
            let post_input_debounce = trailing_wait_plan
                .is_some_and(|(ws, wm)| batch_has_post_input_debounce(&actions, ws, wm));
            let real_actions_len = trailing_wait_plan
                .map(|(idx, _)| idx)
                .unwrap_or(actions.len());
            let will_settle_feedback = !matches!(request.feedback.as_deref(), Some("none" | "elements"))
                && (should_settle_after(&actions, real_actions_len) || trailing_wait_plan.is_some());
            let mut completed = 0;
            let mut failure = None;
            #[cfg(windows)]
            let batch_started = crate::threads::now_ms();
            let mut attempted = false;
            let mut clipboard = crate::clipboard::sequence();
            #[cfg(windows)]
            let mut batch = text_input::BatchClipboard::new();
            let mut click_focus = BatchClickFocusState::default();
            let mut allow_focus_shift_pending = false;
            let mut pending_clicked_window: Option<(u32, u32)> = None;
            #[cfg(windows)]
            let mut last_real_epoch: Option<reactive_bus::ActionEpoch> = None;
            let mut trailing_wait_absorbed_ms: Option<u64> = None;
            let mut trailing_wait_pre_elapsed_ms: u64 = 0;
            let mut copied_before_paste = None;
            let mut frames = Vec::new();
            let mut semantic_applied: Vec<Value> = Vec::new();
            let mut all_semantic_verified = true;
            let mut scroll_scratch: Option<Snapshot> = None;
            if !bg {
                if let Err(e) = begin_mutating_desktop_action() {
                    failure = Some(e);
                }
            }
            for index in 0..actions.len() {
                if failure.is_some() {
                    break;
                }
                if is_cancelled() {
                    failure = Some(CANCELLED.to_string());
                    break;
                }
                #[cfg(windows)]
                if !bg && crate::agent_glow::escaped_since(batch_started) {
                    failure = Some(ESCAPED.to_string());
                    break;
                }
                if !bg {
                    if let Err(e) = check_user_intervened() {
                        failure = Some(e);
                        break;
                    }
                }
                if let Some((wait_start, wait_ms)) = trailing_wait_plan {
                    if index >= wait_start {
                        trailing_wait_absorbed_ms = Some(wait_ms);
                        completed += 1;
                        continue;
                    }
                }
                #[cfg(windows)]
                if !matches!(actions[index].action.as_str(), "type" | "wait" | "wait_until" | "move") && batch.active() {
                    if let Err(e) = batch.finish() {
                        failure = Some(e);
                        break;
                    }
                    clipboard = crate::clipboard::sequence();
                }
                #[cfg(windows)]
                if actions[index].target.is_some() {
                    let bound_h = shot
                        .wgc_window
                        .or(snap.window)
                        .or_else(|| snap.foreground.map(|(h, _)| h));
                    if let Err(e) = resolve_live_target(&mut actions[index], Some(&shot), bound_h, false) {
                        failure = Some(e);
                        break;
                    }
                }
                #[cfg(not(windows))]
                if actions[index].target.is_some() {
                    failure = Some("实时 target 定位当前支持 Windows，其它平台请使用 id 或 x/y".into());
                    break;
                }
                #[cfg(windows)]
                if let Some(editor) = editor_before_enter(&actions[..index], &actions[index]) {
                    if let Err(e) = verify_editor_before_enter(editor) {
                        actions[index].target_input = Some("not_dispatched");
                        actions[index].evidence = Some("input_unconfirmed");
                        failure = Some(e);
                        break;
                    }
                }
                if !matches!(actions[index].action.as_str(), "wait" | "wait_until") {
                    if let Err(e) = check_target(&snap, &shot, &actions[index]) {
                        failure = Some(e);
                        break;
                    }
                }
                let clipboard_paste = cfg!(windows)
                    && actions[index].action == "type"
                    && actions[index].text.as_deref().is_some_and(|text| !text.is_empty());
                let capture_prior_clipboard = clipboard_paste && {
                    #[cfg(windows)] { !batch.active() }
                    #[cfg(not(windows))] { false }
                };
                if capture_prior_clipboard {
                    if let Some(copied) = crate::clipboard::copied_since(clipboard) { copied_before_paste = Some(copied); }
                }
                let is_wait = matches!(actions[index].action.as_str(), "wait" | "wait_until");
                let previously_attempted = attempted;
                attempted |= !is_wait;
                let short_glide = actions.len() > 1 && index > 0;
                #[cfg(windows)]
                let epoch = reactive_bus::begin_action_epoch(snap.foreground.map(|(h, _)| h).or(shot.wgc_window));
                #[cfg(windows)]
                if !is_wait {
                    last_real_epoch = Some(epoch);
                }
                let sent = match enigo.as_mut() {
                    Some(enigo) => input(
                        enigo,
                        &shot,
                        &mut actions[index],
                        &mut snap,
                        short_glide,
                        &mut click_focus,
                        #[cfg(windows)] &mut batch,
                    ),
                    None => post_background(&shot, &actions[index]).map(|()| (None, None)),
                };
                if clipboard_paste { clipboard = crate::clipboard::sequence(); }
                if actions[index].target_input == Some("not_dispatched") {
                    attempted = previously_attempted || actions[index].predismiss_note.is_some();
                }
                let (clicked_window, semantic_info) = match sent {
                    Ok(pair) => pair,
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                };
                let mut step_verified = false;
                if let Some((method, detail, verified)) = semantic_info {
                    record_semantic_input(&mut actions[index], method, verified);
                    step_verified = verified;
                    semantic_applied.push(json!({
                        "index": index,
                        "action": actions[index].action,
                        "id": actions[index].id,
                        "method": method,
                        "detail": detail,
                        "verified": verified,
                    }));
                }
                if !is_wait && !step_verified {
                    all_semantic_verified = false;
                }
                #[cfg(windows)]
                uia::invalidate_cache();
                completed += 1;
                let floor = min_step_settle_floor(&actions, index);
                if actions[index].dismiss_noop {
                    // Defensive no-op dismiss needs zero delay.
                } else if let Some((_, wait_ms)) =
                    trailing_wait_plan.filter(|&(wait_start, _)| index + 1 == wait_start)
                {
                    let min_floor =
                        Duration::from_millis(wait_ms.min(TRAILING_WAIT_MIN_REACTION_MS)).max(floor);
                    let step_started = Instant::now();
                    #[cfg(windows)]
                    if !bg {
                        if let Err(e) = reactive_bus::wait_causal_quiet_with_min_floor(
                            epoch,
                            min_floor,
                            Duration::from_millis(wait_ms.min(120)).max(min_floor),
                            Duration::from_millis(28),
                            Duration::from_millis(wait_ms.min(160)).max(min_floor),
                        ) {
                            failure = Some(e);
                            break;
                        }
                    } else if let Err(e) = sleep_cancellable(min_floor) {
                        failure = Some(e);
                        break;
                    }
                    #[cfg(not(windows))]
                    if let Err(e) = sleep_cancellable(min_floor) {
                        failure = Some(e);
                        break;
                    }
                    trailing_wait_pre_elapsed_ms = step_started.elapsed().as_millis() as u64;
                } else {
                    let delay = action_delay_for_batch(&actions, index, will_settle_feedback);
                    if step_verified {
                        let fast = semantic_verified_delay(delay, index + 1 == actions.len());
                        if let Err(e) = sleep_cancellable(fast) {
                            failure = Some(e);
                            break;
                        }
                    } else {
                        #[cfg(windows)]
                        if !bg && !delay.is_zero() {
                            if actions[index].action == "scroll"
                                && will_settle_feedback
                                && index + 1 == actions.len()
                            {
                                if let Err(e) = sleep_cancellable(delay.max(floor)) {
                                    failure = Some(e);
                                    break;
                                }
                            } else {
                                let step_started = Instant::now();
                                if let Err(e) = reactive_bus::wait_causal_quiet(
                                    epoch,
                                    Duration::from_millis(65).min(delay),
                                    Duration::from_millis(30),
                                    delay,
                                )
                                .and_then(|_| {
                                    let rem = floor.saturating_sub(step_started.elapsed());
                                    if rem.is_zero() {
                                        Ok(())
                                    } else {
                                        sleep_cancellable(rem)
                                    }
                                }) {
                                    failure = Some(e);
                                    break;
                                }
                            }
                        } else if let Err(e) = sleep_cancellable(delay.max(floor)) {
                            failure = Some(e);
                            break;
                        }
                        #[cfg(not(windows))]
                        if let Err(e) = sleep_cancellable(delay.max(floor)) {
                            failure = Some(e);
                            break;
                        }
                    }
                }
                if let Some(scroll_index) = scroll_frame_index(&actions, index, request.feedback.as_deref()) {
                    let mut frame = json!({});
                    observe_with_opts(
                        &owner,
                        feedback_window,
                        monitor_id,
                        request.feedback.as_deref() == Some("desktop"),
                        max_edge,
                        CaptureOpts {
                            controls: false,
                            settle: false,
                            allow_fg_change: true,
                            crop_to_window: feedback_wgc.is_some(),
                            allow_ocr: false,
                            ..CaptureOpts::default()
                        },
                        &mut scroll_scratch,
                        &mut frame,
                    );
                    for mut image in frame["images"].as_array().cloned().unwrap_or_default() {
                        image["frame"] = json!(scroll_index);
                        frames.push(image);
                    }
                }
                if step_allows_unbounded_focus_shift(&actions[index].action, actions[index].submit) {
                    allow_focus_shift_pending = true;
                    pending_clicked_window = None;
                } else if matches!(
                    actions[index].action.as_str(),
                    "click" | "double_click" | "toggle" | "select"
                ) {
                    #[cfg(windows)]
                    let clicked_is_shell = clicked_window.is_some_and(|(ch, _)| {
                        privilege::window_info_fast(ch).is_some_and(|w| {
                            matches!(
                                w.class.as_str(),
                                "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Progman" | "WorkerW"
                            )
                        })
                    });
                    #[cfg(not(windows))]
                    let clicked_is_shell = false;
                    if clicked_is_shell {
                        allow_focus_shift_pending = true;
                        pending_clicked_window = None;
                    } else {
                        allow_focus_shift_pending = false;
                        pending_clicked_window = clicked_window;
                    }
                } else if !matches!(actions[index].action.as_str(), "wait" | "wait_until") {
                    allow_focus_shift_pending = false;
                    pending_clicked_window = None;
                }
                if actions
                    .get(index + 1)
                    .is_some_and(|next| {
                        matches!(next.action.as_str(), "wait" | "wait_until")
                            && trailing_wait_plan.is_none_or(|(ws, _)| index + 1 < ws)
                    })
                {
                    continue;
                }
                match foreground() {
                    Ok(f) => {
                        let has_bare_keyboard_next = actions[index + 1..].iter().any(|next| {
                            next.action == "press"
                                || (next.action == "type"
                                    && next.x.is_none()
                                    && next.exact_screen.is_none()
                                    && next.target.is_none())
                        });
                        if should_abort_mid_batch_focus_shift(
                            snap.foreground,
                            f,
                            pending_clicked_window,
                            allow_focus_shift_pending,
                            has_bare_keyboard_next,
                        ) {
                            failure = Some("动作后输入焦点意外切到其他应用，已停止后续按键/文字输入；请根据新截图继续，不要重放整批".into());
                            break;
                        }
                        allow_focus_shift_pending = false;
                        pending_clicked_window = None;
                        #[cfg(windows)]
                        if snap.foreground != f { snap.last_focused = None; }
                        snap.foreground = f;
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            let (status, error_out) = finalize_status_and_error(failure.clone(), attempted);
            let preserve_pre_input_snap = status == "not_executed" && completed == 0 && !attempted;
            if !preserve_pre_input_snap {
                snap.invalidated = Some(snapshot_invalidation(status, attempted).into());
            }
            state = Some(snap);
            #[cfg(windows)]
            if !bg && status != "user_intervened" && completed > 0 {
                crate::agent_glow::mark_bot_control_active();
            }
            let has_failure = status != "executed";
            let mut result = json!({
                "status": status,
                "completedActions": completed,
                "inputAttempted": attempted,
                "error": error_out,
            });
            if !semantic_applied.is_empty() {
                result["semanticActions"] = json!(semantic_applied);
                if all_semantic_verified && attempted {
                    result["_allSemanticVerified"] = json!(true);
                }
            }
            if let Some(notice) = executed_notice(&actions, completed, request.notes.as_deref()) {
                result["executedNotice"] = json!(notice);
            }
            attach_action_receipts(&actions, completed, &mut result);

            // J1: When a WGC-tracked window closed/minimized or spawned a separate foreground modal (e.g. `#32770`),
            // automatically fall back to `shot.host_monitor_id` so the newly opened dialog is visible in feedback!
            let (eff_feedback_win, eff_monitor_id, eff_crop_wgc) = {
                #[cfg(windows)]
                {
                    if let Some(wgc_wid) = feedback_wgc {
                        let closed_or_min = privilege::window_info_fast(wgc_wid).is_none_or(|i| i.minimized);
                        let fg_switched = real_foreground().ok().flatten().is_some_and(|(fh, _)| fh != wgc_wid);
                        if closed_or_min || fg_switched {
                            (None, shot.host_monitor_id, false)
                        } else {
                            (feedback_window, monitor_id, request.feedback.as_deref() != Some("desktop"))
                        }
                    } else {
                        (feedback_window, monitor_id, false)
                    }
                }
                #[cfg(not(windows))]
                {
                    (feedback_window, monitor_id, feedback_wgc.is_some() && request.feedback.as_deref() != Some("desktop"))
                }
            };

            // A short folded wait does not change the target of the preceding input.
            // Retain visual context for open overlays and ambiguous physical clicks.
            #[cfg(windows)]
            let prior_order = state.as_ref().and_then(feedback::document_order);
            #[cfg(windows)]
            let single_click = !bg && real_actions_len == 1 && feedback::click_candidate(&actions[0]);
            #[cfg(not(windows))]
            let single_click = false;
            let single_edit = real_actions_len == 1 && actions[0].action == "type"
                && actions[0].clear == Some(true) && actions[0].submit != Some(true)
                && actions[0].semantic_target.as_ref().is_some_and(|m| !m.runtime_id.is_empty());
            let use_elements_fb = !has_failure
                && (request.feedback.as_deref() == Some("elements")
                    || (request.feedback.as_deref() == Some("auto")
                        && completed > 0
                        && (all_semantic_verified || single_edit || single_click)
                        && state.as_ref().is_some_and(|s| s.overlay_rect.is_none())
                        && frames.is_empty()
                        && foreground().ok().flatten() == pre_fg));

            let pre_snap_id = state.as_ref().map(|s| s.id.clone()).unwrap_or_default();
            #[cfg(windows)]
            let pre_disabled_buttons = state.as_ref().and_then(|s| s.last_disabled_buttons.clone());
            if preserve_pre_input_snap {
                // Zero OS input happened (e.g. pre-flight guard rejected step 0): keep the prior snapshot & skip re-capture.
                result["snapshotPreserved"] = json!(true);
                if !pre_snap_id.is_empty() {
                    result["snapshotId"] = json!(pre_snap_id);
                }
            } else if use_elements_fb {
                let readback_started = Instant::now();
                #[cfg(windows)]
                if let (Some(wait_ms), Some(ep)) = (trailing_wait_absorbed_ms, last_real_epoch) {
                    let total_cap =
                        causal_settle_hard_cap_ms(wait_ms, post_input_debounce)
                            .max(DEFAULT_SETTLE_BUDGET_MS);
                    let rem_max = Duration::from_millis(
                        total_cap.saturating_sub(trailing_wait_pre_elapsed_ms),
                    );
                    if !rem_max.is_zero() {
                        let floor_target = post_input_debounce_floor_ms(wait_ms, post_input_debounce)
                            .max(wait_ms.min(TRAILING_WAIT_MIN_REACTION_MS));
                        let rem_floor = Duration::from_millis(
                            floor_target.saturating_sub(trailing_wait_pre_elapsed_ms),
                        );
                        let rem_react = Duration::from_millis(
                            wait_ms
                                .min(TRAILING_WAIT_REACTION_CAP_MS)
                                .max(floor_target)
                                .saturating_sub(trailing_wait_pre_elapsed_ms),
                        );
                        let _ = reactive_bus::wait_causal_quiet_with_min_floor(
                            ep,
                            rem_floor,
                            rem_react,
                            Duration::from_millis(65),
                            rem_max,
                        );
                    }
                }
                let target_hwnd = state.as_ref().and_then(|s| s.foreground.map(|(h, _)| h));
                attach_elements_feedback(
                    &owner,
                    target_hwnd,
                    &mut state,
                    &mut result,
                    (request.feedback.as_deref() == Some("auto")).then_some(&actions),
                );
                // A failed auto readback falls back to capture within the same wait budget.
                trailing_wait_pre_elapsed_ms = trailing_wait_pre_elapsed_ms
                    .saturating_add(readback_started.elapsed().as_millis() as u64);
            }
            let needs_capture = !use_elements_fb || (request.feedback.as_deref() == Some("auto") && result["feedbackMode"] != "elements");
            if !preserve_pre_input_snap && needs_capture && status != "user_intervened"
                && (has_failure || request.feedback.as_deref() != Some("none"))
            {
                let scroll_only_settle = trailing_wait_absorbed_ms.is_none()
                    && is_scroll_only_settle(&actions, completed);
                observe_with_opts(
                    &owner,
                    eff_feedback_win,
                    eff_monitor_id,
                    request.feedback.as_deref() == Some("desktop"),
                    max_edge,
                    CaptureOpts {
                        settle: should_settle_after(&actions, completed)
                            || trailing_wait_absorbed_ms.is_some(),
                        fast_scroll_settle: scroll_only_settle,
                        settle_hard_cap_ms: trailing_wait_absorbed_ms.is_none().then_some(
                            if scroll_only_settle {
                                SCROLL_SETTLE_SAMPLE_CAP_MS
                            } else {
                                POST_ACT_DEFAULT_SETTLE_CAP_MS
                            },
                        ),
                        allow_fg_change: true,
                        crop_to_window: eff_crop_wgc,
                        allow_ocr: !bg,
                        ocr_timeout: POST_ACT_OCR_TIMEOUT,
                        trailing_wait_budget_ms: trailing_wait_absorbed_ms,
                        trailing_wait_elapsed_ms: trailing_wait_pre_elapsed_ms,
                        post_input_debounce,
                        #[cfg(windows)]
                        causal_epoch: last_real_epoch,
                        ..CaptureOpts::default()
                    },
                    &mut state,
                    &mut result,
                );
            } else if !preserve_pre_input_snap && request.feedback.as_deref() == Some("none")
                && state.as_ref().is_some_and(|s| s.invalidated.is_some())
            {
                result["snapshotInvalidated"] = json!(true);
            }

            // J5.3: Finish `BatchClipboard` AFTER `observe_with_opts` so any remaining async paste grace
            // overlaps completely with post-action capture/UIA instead of adding serial tail latency!
            #[cfg(windows)]
            if batch.active() {
                if let Err(e) = batch.finish() {
                    if failure.is_none() {
                        let (st2, err2) = finalize_status_and_error(Some(e), attempted);
                        result["status"] = json!(st2);
                        result["error"] = json!(err2);
                    }
                }
                clipboard = crate::clipboard::sequence();
            }

            let after_fg = state.as_ref().and_then(|s| s.foreground).or_else(|| foreground().ok().flatten());
            let after_seen = state
                .as_ref()
                .and_then(|s| s.delivered.iter().find(|d| d.stream == shot.image_id))
                .map(|d| Arc::clone(&d.seen));
            // #46 P1 + #49 P2-1: Reuse cached `HasKeyboardFocus` from the UIA pass (0ms, no 85ms serial stall!),
            // falling back to `uia::focused_element()` only when no UIA pass ran, and denoise DirectUI top-level windows.
            #[cfg(windows)]
            let focus_json = if !bg && completed > 0 && status != "user_intervened" {
                let cached = state.as_ref().and_then(|s| s.last_focused.clone());
                let focused = cached.or_else(|| {
                    (request.feedback.as_deref() == Some("none")).then(uia::focused_element).flatten()
                });
                if result["status"] == "executed" && pre_snap_id != result["snapshotId"].as_str().unwrap_or("")
                    && result["snapshotId"].is_string() && result["observationError"].is_null()
                    && real_actions_len > 0 && real_actions_len <= completed
                    && actions[real_actions_len - 1].submit != Some(true)
                {
                    match focused.as_ref().and_then(|f| input_readback(&actions[real_actions_len - 1], f)) {
                        Some(true) => result["inputVerification"] = json!("matched"),
                        Some(false) => {
                            result["inputVerification"] = json!("unconfirmed");
                            result["recoveryHint"] = json!("输入框回读与目标文字不一致，请检查当前输入框和格式，勿重复粘贴。");
                        }
                        None => {}
                    }
                }
                focused.map(|f| format_focus_delta(&f))
            } else {
                None
            };
            #[cfg(not(windows))]
            let focus_json: Option<Value> = None;
            let elements_changed = result["elementsDiff"]
                .as_str()
                .is_some_and(|s| !s.is_empty());
            result["delta"] = compute_post_action_delta(
                pre_fg,
                after_fg,
                pre_seen.as_deref(),
                after_seen.as_deref(),
                focus_json,
                elements_changed,
            );
            #[cfg(windows)]
            attach_act_enabled_actions(
                &mut result,
                completed,
                &pre_snap_id,
                pre_disabled_buttons.as_ref(),
                state.as_ref(),
            );

            #[cfg(windows)]
            if !bg && pre_fg == after_fg && pre_snap_id != result["snapshotId"].as_str().unwrap_or("") {
                feedback::attach_observation(&mut result, state.as_ref());
                feedback::attach_action(&mut result, &actions, prior_order, state.as_ref());
            }

            // Chrome × Jianlai Co-Op: emit reverse `handoff` when accepting/dismissing a dialog returns focus to Chrome!
            #[cfg(windows)]
            if !bg && completed > 0 && !has_failure {
                if let (Some((pre_wid, was_dialog)), Some((fg_wid, fg_pid))) = (pre_dialog_meta, after_fg) {
                    if pre_wid != fg_wid {
                        let pre_still_open = privilege::window_info_fast(pre_wid).is_some_and(|i| !i.minimized);
                        if let Some(fg_info) = privilege::window_info_fast(fg_wid) {
                            let fg_is_main_browser = privilege::is_browser_exe_stem(&fg_info.exe_stem)
                                && fg_info.class.starts_with("Chrome_WidgetWin_")
                                && fg_info.rect.2 > 600
                                && fg_info.rect.3 > 400;
                            let (ext_connected, fg_is_restricted) = match crate::browser::ext_ws::is_browser_window_controllable(
                                &fg_info.exe_stem,
                                &fg_info.title,
                            ) {
                                Some(controllable) => (controllable, !controllable),
                                None => (
                                    crate::browser::ext_ws::is_browser_exe_connected(&fg_info.exe_stem),
                                    privilege::is_extension_restricted_browser_page(&fg_info.title),
                                ),
                            };
                            if let Some(handoff) = build_reverse_browser_handoff(
                                Some(pre_wid),
                                was_dialog,
                                pre_still_open,
                                fg_wid,
                                fg_pid,
                                fg_is_main_browser,
                                ext_connected,
                                fg_is_restricted,
                                &fg_info.app,
                                &fg_info.title,
                            ) {
                                result["handoff"] = handoff.clone();
                                result["delta"]["handoff"] = handoff;
                            }
                        }
                    }
                }
            }
            #[cfg(windows)]
            if status != "user_intervened" {
                let hint_wid = if bg {
                    request
                        .window_id
                        .or(feedback_window)
                        .or_else(|| state.as_ref().and_then(|s| s.window))
                } else {
                    after_fg.map(|(fg_wid, _)| fg_wid).or(request.window_id)
                };
                if let Some(hwid) = hint_wid {
                    if let Some(hint) = browser_handoff_hint_for_owner_window(&owner, hwid) {
                        result["browserHandoffHint"] = json!(hint);
                    }
                }
            }

            if direct {
                if let Some(changed) = background::foreground_notice(foreground_before, real_foreground().ok().flatten()) {
                    result["foregroundChanged"] = changed;
                }
            }
            if let Some(copied) = crate::clipboard::copied_since(clipboard).or(copied_before_paste) { result["clipboard"] = copied; }
            if !frames.is_empty() {
                frames.extend(result["images"].as_array().cloned().unwrap_or_default());
                result["images"] = json!(frames);
            }
            store_snapshot(&owner, bg, state);
            Ok(result)
            })();
            match act_res {
                Ok(mut res) => {
                    if res.get("basedOnSnapshotId").is_none_or(Value::is_null) {
                        if let Some(id) = bound_based_on {
                            res["basedOnSnapshotId"] = json!(id);
                        }
                    }
                    Ok(res)
                }
                Err(e) => {
                    let mut res = json!({
                        "status": "not_executed",
                        "completedActions": 0,
                        "error": format!("{e}；本批次尚未执行"),
                    });
                    if let Some(id) = bound_based_on {
                        res["basedOnSnapshotId"] = json!(id);
                    }
                    Ok(res)
                }
            }
        }
        _ => Err("未知剑来操作；可用：windows/screenshot/act/activate/recall/run/experience_search/experience_save/experience_feedback，切窗用activate+windowId".into()),
    }
}

#[cfg(test)]
fn has_target(args: &Value) -> bool {
    args["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(std::iter::once(&args["action"]))
        .any(|a| a["target"].is_string() || a["target"].is_object())
}

#[allow(dead_code)]
pub(crate) async fn execute(root: &Path, args: &Value, owner: &str) -> Result<Value> {
    execute_cancellable(root, args, owner, None).await
}

/// Cancellation-aware desktop automation entrypoint for Wave 2 orchestration (Lyra / MCP).
/// Keeps `execute()` 100% backward compatible while propagating cancellation into waits,
/// glide motion, batch action loops, settle sampling, and clipboard waits.
pub(crate) async fn execute_cancellable(
    root: &Path,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value> {
    if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(CANCELLED.into());
    }
    let args = tolerate_slips(args);
    // 观察只给已点亮的光效续期；真正点亮在拿到输入闸门时（act/activate）。
    // 后台模式不碰用户的指针与前台，经验读写不操作桌面，都不续期。
    #[cfg(windows)]
    if args["background"] != json!(true) && !crate::tool_experience::is_operation(&args) {
        crate::agent_glow::touch();
        warm_up_ocr();
    }
    if args["background"] != json!(true) && !crate::tool_experience::is_operation(&args) {
        // 记下是谁在用桌面：用户按 Esc 时停的就是它。
        *lock_mutex(&DESKTOP_OWNER) = Some(owner.to_string());
    }
    execute_inner(root, &args, owner, cancelled).await
}

/// look/vision are unused but still tolerated, and a lone `action` (chrome's shape, often reused by
/// weaker models such as DeepSeek) becomes a one-item batch; the desktop request schema stays strict.
fn tolerate_slips(args: &Value) -> Value {
    let mut inner = args.clone();
    if let Some(map) = inner.as_object_mut() {
        map.remove("look"); map.remove("vision");
        if !map.contains_key("actions") && map.get("action").is_some_and(Value::is_object) {
            let action = map.remove("action").unwrap();
            map.insert("actions".into(), json!([action]));
        }
        if let Some(actions) = map.get_mut("actions").and_then(Value::as_array_mut) {
            for action in actions { normalize_action(action); }
        }
    }
    inner
}

/// 弱模型（Devin 等）反复搞错的动作形状：动作名写在 `type` 上、拿 text/key 当动作名、
/// 坐标写成字符串或小数。这些写法没有歧义，归一后直接执行比退回让模型重试更快也更稳；
/// 其余字段仍走严格 schema，真正说不清的形状照旧报错。
fn normalize_action(action: &mut Value) {
    let Some(map) = action.as_object_mut() else { return };
    if !map.contains_key("action") {
        if let Some(kind) = map.remove("op").or_else(|| map.remove("type")).filter(Value::is_string) {
            map.insert("action".into(), kind);
        }
    }
    for (from, to) in [("keys", "key"), ("value", "text"), ("content", "text"), ("to_x", "toX"), ("to_y", "toY"), ("to_id", "toId"),
        ("duration", "ms"), ("durationMs", "ms"), ("duration_ms", "ms"),
        ("timeout", "timeoutMs"), ("timeout_ms", "timeoutMs"), ("poll", "pollMs"), ("poll_ms", "pollMs")] {
        if !map.contains_key(to) { if let Some(v) = map.remove(from) { map.insert(to.into(), v); } }
    }
    if let Some(Value::String(t)) = map.get("target").cloned() {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            map.insert("target".into(), json!({ "name": trimmed }));
        }
    }
    for key in ["id", "toId", "x", "y", "toX", "toY", "delta", "ms", "timeoutMs", "pollMs"] {
        let fixed = match map.get(key) {
            Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
            Some(v) => v.as_f64().filter(|f| f.fract() != 0.0),
            None => None,
        };
        if let Some(v) = fixed { map.insert(key.into(), json!(v.round() as i64)); }
    }
    let canonical = match map.get("action").and_then(Value::as_str).unwrap_or_default() {
        "left_click" | "leftclick" | "mouse_click" | "single_click" | "tap" => "click",
        "doubleclick" | "dblclick" => "double_click",
        "mouse_move" | "mousemove" | "hover" | "moveto" => "move",
        "input" | "write" | "text" | "type_text" | "settext" | "send_text" => "type",
        "key" | "keys" | "keypress" | "key_press" | "hotkey" | "shortcut" | "press_key" | "sendkeys" => "press",
        "wheel" | "mouse_wheel" | "scroll_at" | "scrollat" => "scroll",
        "close_overlay" | "close_popup" | "dismiss_overlay" => "dismiss",
        "sleep" | "delay" => "wait",
        "waituntil" | "wait_for" | "waitfor" => "wait_until",
        "mouse_drag" | "drag_and_drop" | "dragto" => "drag",
        _ => "",
    };
    if !canonical.is_empty() { map.insert("action".into(), json!(canonical)); }
    match map.get("action").and_then(Value::as_str).unwrap_or_default() {
        "press" if !map.contains_key("key") => { if let Some(text) = map.remove("text") { map.insert("key".into(), text); } }
        "type" if !map.contains_key("text") && map.contains_key("key") => { map.insert("action".into(), json!("press")); }
        _ => {}
    }
}

thread_local! {
    static LAST_PANIC_LOCATION: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
static PANIC_HOOK_INIT: std::sync::Once = std::sync::Once::new();

fn install_jianlai_panic_location_hook() {
    PANIC_HOOK_INIT.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            let _ = LAST_PANIC_LOCATION.try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = loc;
                }
            });
            prev(info);
        }));
    });
}

fn format_caught_panic(
    payload: Box<dyn std::any::Any + Send>,
    location: Option<String>,
) -> String {
    let msg = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    };
    match location {
        Some(loc) => format!("jianlai panicked at {loc}: {msg}"),
        None => format!("jianlai panicked: {msg}"),
    }
}

fn run_catching_panic<F>(f: F) -> Result<Value>
where
    F: FnOnce() -> Result<Value>,
{
    install_jianlai_panic_location_hook();
    let _ = LAST_PANIC_LOCATION.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(payload) => {
            let loc = LAST_PANIC_LOCATION
                .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()))
                .ok()
                .flatten();
            let formatted = format_caught_panic(payload, loc);
            eprintln!("[jianlai] {formatted}");
            Err(formatted)
        }
    }
}

async fn execute_inner(root: &Path, args: &Value, owner: &str, cancelled: Option<Arc<AtomicBool>>) -> Result<Value> {
    let owner = crate::browser::tool_owner(root, owner)?;
    if args["operation"] == "run" {
        // run with actions is act; decisions stay with the main model.
        let actions = args["actions"].as_array().filter(|a| !a.is_empty() && a.len() <= 16).ok_or("run 需1–16个已确认动作")?;
        let act = json!({"operation":"act","snapshotId":args["snapshotId"],"imageId":args["imageId"],
            "actions":actions,"feedback":args.get("feedback").cloned().unwrap_or(json!("screenshot")),
            "background":args["background"]});
        return tokio::task::spawn_blocking(move || {
            run_catching_panic(move || {
                let _cancel = CancelScope::enter(cancelled);
                run(owner, act)
            })
        }).await.map_err(err)?;
    }
    let args = args.clone();
    tokio::task::spawn_blocking(move || {
        run_catching_panic(move || {
            let _cancel = CancelScope::enter(cancelled);
            if crate::tool_experience::is_operation(&args) {
                // 剑谱整理：用户演示录制代替「本会话180秒内截图」做来源校验。
                if let Some(id) = args["experience"]["recordingId"].as_str().filter(|s| !s.is_empty()) {
                    if args["operation"] != "experience_save" { return Err("recordingId仅用于experience_save".into()); }
                    let observed = crate::jianpu::scope_of(id, "jianlai", args["experience"]["scope"].as_str().unwrap_or_default())?;
                    let mut args = args.clone();
                    args["snapshotId"] = json!(format!("{}{id}", crate::tool_experience::DEMO));
                    let result = crate::tool_experience::execute(&crate::tool_experience::dir(), "jianlai", &owner, &args, Some(&observed))?;
                    if let Some(route) = result["experience"]["id"].as_str() { crate::jianpu::link_route(id, route); }
                    return Ok(result);
                }
                let observed = if args["operation"] == "experience_search" { None } else {
                    let snap = args["snapshotId"]
                        .as_str()
                        .and_then(|sid| find_owner_snapshot_by_id(&owner, sid))
                        .filter(|s| s.taken.elapsed() <= Duration::from_secs(180))
                        .ok_or("保存/反馈经验前需本会话最新截图（180秒内）")?;
                    let id = snap.window.or(snap.foreground.map(|(id, _)| id)).ok_or("请截目标应用窗口后记录经验")?;
                    let app_name = window_label(id)
                        .map(|(app, _)| app)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| window(id).ok().and_then(|w| w.app_name().ok()))
                        .ok_or("无法读取目标应用名，请先重新观察窗口")?;
                    Some(crate::tool_experience::scope("jianlai", &app_name)?)
                };
                if args["operation"] == "experience_save" {
                    return crate::tool_experience::execute_async(&crate::tool_experience::dir(), "jianlai", &owner, &args, observed.as_deref());
                }
                return crate::tool_experience::execute(&crate::tool_experience::dir(), "jianlai", &owner, &args, observed.as_deref());
            }
            let entering = matches!(args["operation"].as_str(), Some("windows" | "screenshot" | "activate"));
            let mut result = run(owner.clone(), args)?;
            // #46 B3: Unified dual-key lookup across PE FileDescription + exe_stem + exe_stem.exe.
            let id = result["windowId"].as_u64().or(result["foreground"][0].as_u64());
            if let Some((app, exe_stem, keys, title)) = id.filter(|_| entering).and_then(|id| window_label_keys(id as u32)) {
                let exp_dir = crate::tool_experience::dir();
                if let Some(hint) = keys
                    .iter()
                    .find_map(|k| crate::tool_experience::hint(&exp_dir, "jianlai", &owner, k))
                {
                    result["experienceHint"] = hint;
                }
                if let Some(rules) = app_rules_for_window(&keys, &exe_stem, &title)
                    .filter(|_| crate::tool_experience::once_per_turn(&owner, &format!("app-rules\n{app}")))
                {
                    result["appRules"] = rules;
                }
            }
            Ok(result)
        })
    })
        .await
        .map_err(err)?
}
