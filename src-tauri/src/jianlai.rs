//! 剑来（Jianlai）：完全基于 `trycua/cua` (`cua-driver`) 进程内 Rust 运行时实现的跨平台桌面自动化引擎。
//!
//! 核心特性（100% 源自 `cua-driver`）：
//! - 默认后台无感投递（`delivery_mode="background"`）：不移动用户真实鼠标、不抢夺前台窗口焦点、不闪烁任务栏；
//!   仅在目标应用不支持后台输入返回 `background_unavailable` 时，由模型显式升级 `delivery_mode="foreground"`（短暂激活后自动恢复原前台）。
//! - 125Hz（Windows）/ 60Hz（macOS/Linux）独立虚拟 Agent 光标覆盖层（`cursor-overlay` + `cua-cursor-motion`）：
//!   Dubins 拟人轨迹、点击波纹脉冲、语义动作徽章，按会话独立追踪光标并悬浮在目标窗口正上方。
//! - 完整原生工具面：`list_apps` / `list_windows` / `launch_app` / `get_window_state`（含 `tree_markdown`、`observations`、`since:"latest"` 增量 diff、快照绑定 `element_token`）/
//!   `run_steps`（至多 64 步批处理与 `{role, name}` 实时定位）/ `run_script`（内置 QuickJS 沙箱）/ `verify_state` / `invoke_menu` / `set_window_frame` / `zoom` / `get_desktop_state` / 剪贴板与光标控制。

use base64::Engine;
use cua_driver_core::{
    authorization::PermissionMode,
    protocol::{Content, ToolResult as CuaToolResult},
    session_authorization::{
        EffectiveAuthorizationContext, SessionAuthorizationRegistry, SessionModeCeiling,
    },
    tool::{ToolRegistry, TrustedInvocationEvidence},
};
use cursor_overlay::CursorConfig;
use serde_json::{json, Map, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};

mod compat;

pub use compat::{
    browser_render_widget_screen_rect, foreground_window_summary, scan_browser_native_overlays,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub use compat::{escape_requested, user_intervened_recently};
pub(crate) use compat::{
    acquire_physical_desktop_lock, clear_direct_browser_engagement, desktop_owner, input_activity,
    paint_pointer, physical_desktop_lock, pointer_pixels, polygon_sd,
    shot_folder, window_label, CURSOR_GLOW, POINTER_TIP,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use compat::MARKER_GLOW;
#[allow(unused_imports)]
pub(crate) use compat::{lease_input, warm_up_ocr, InputLease};
#[cfg(windows)]
pub(crate) use compat::user_escaped;

type Result<T> = std::result::Result<T, String>;

pub(crate) const COMPLETION_GUIDANCE: &str = "默认全程后台无感操作（delivery_mode=\"background\"，绝不抢焦点/不动真鼠标，虚拟 Agent 光标直接悬浮在目标窗口上工作）。先用 list_apps/list_windows 定位精确 (pid, window_id)，再用 get_window_state({pid, window_id, query}) 窄观察；连续已知步骤直接用 run_steps({pid, window_id, steps:[...], observe:{}}) 一次批执行，需循环/分支/重试逻辑用 run_script；重复观察用 since:\"latest\"。仅在收到 background_unavailable 时按需升级单步 delivery_mode:\"foreground\"。关键检查点用 verify_state 或刷新 get_window_state 确认后立即汇报结束，不重放结果不明或不可逆动作。";

static SHOT_SEQ: AtomicU64 = AtomicU64::new(1);

struct CuaRuntime {
    registry: Arc<ToolRegistry>,
    context: Arc<EffectiveAuthorizationContext>,
    _auth_registry: Arc<SessionAuthorizationRegistry>,
}

static LIVE_RUNTIME: OnceLock<std::result::Result<CuaRuntime, String>> = OnceLock::new();
static SCHEMA_REGISTRY: OnceLock<ToolRegistry> = OnceLock::new();

fn build_platform_registry(cursor_cfg: CursorConfig, prepare_desktop: bool) -> ToolRegistry {
    #[cfg(target_os = "windows")]
    {
        let _ = prepare_desktop;
        if cursor_cfg.enabled {
            let _ = platform_windows::install_pointer_shape_backend();
        }
        platform_windows::register_tools_with_cursor_and_provider(None, cursor_cfg, false)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = prepare_desktop;
        if cursor_cfg.enabled {
            let _ = platform_macos::install_pointer_shape_backend();
        }
        platform_macos::register_tools_with_cursor_and_provider(
            None,
            cursor_cfg,
            false,
            true,
            Some("com.nova.client".to_owned()),
        )
    }

    #[cfg(all(target_os = "linux", not(target_env = "musl")))]
    {
        if prepare_desktop {
            platform_linux::xauth::ensure_xauthority_discovered();
            platform_linux::session_bus::ensure_session_bus_discovered();
            if std::env::var_os("NO_AT_BRIDGE").as_deref() != Some(std::ffi::OsStr::new("1")) {
                platform_linux::a11y::ensure_chromium_accessibility_enabled();
                if let Err(err) = platform_linux::atspi::ensure_listener_active() {
                    tracing::warn!("could not activate AT-SPI listener: {err}");
                }
            }
            if cursor_cfg.enabled {
                let _ = platform_linux::install_pointer_shape_backend();
            }
        }
        platform_linux::register_tools_with_cursor_and_provider(None, cursor_cfg, false)
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(target_os = "linux", not(target_env = "musl"))
    )))]
    {
        let _ = (cursor_cfg, prepare_desktop);
        ToolRegistry::new()
    }
}

fn create_live_runtime(enable_cursor: bool) -> Result<CuaRuntime> {
    #[cfg(target_os = "windows")]
    if !cfg!(test) {
        if let Err(reason) = platform_windows::diagnostics::interactive_desktop_check() {
            return Err(format!(
                "剑来（Cua Driver）需要交互式 Windows 桌面会话：{reason}"
            ));
        }
    }

    let ceiling = SessionModeCeiling::for_trusted_sessions(
        [PermissionMode::Standard],
        false,
        Duration::from_secs(24 * 60 * 60),
        Duration::from_secs(60 * 60),
    )
    .map_err(|e| format!("初始化 Cua Driver 授权上限失败：{e}"))?;
    let auth_registry = Arc::new(SessionAuthorizationRegistry::with_ceiling(ceiling));
    let context = auth_registry
        .compatibility_context(PermissionMode::Standard, None)
        .map_err(|e| format!("初始化 Cua Driver 授权上下文失败：{e}"))?;

    let mut cursor_cfg = CursorConfig::default();
    cursor_cfg.enabled = enable_cursor;

    let registry = Arc::new(cua_driver_core::tool::with_runtime_scope(
        context.runtime_scope_key(),
        || build_platform_registry(cursor_cfg, !cfg!(test)),
    ));
    registry.init_self_weak();

    Ok(CuaRuntime {
        registry,
        context,
        _auth_registry: auth_registry,
    })
}

/// 在 Tauri 应用启动时初始化 Cua Driver 进程内运行时与独立虚拟 Agent 光标覆盖层。
/// - Windows：自动启动 125Hz `tiny-skia` 透明点击穿透分层窗口线程（绝不移动真实光标）。
/// - macOS：通过 `run_on_main_thread` 挂载到 Tauri 已有的 AppKit 主线程事件循环。
/// - Linux：自动启动 X11 / Wayland layer-shell 虚拟光标线程并唤醒 AT-SPI。
pub(crate) fn init(app: &tauri::AppHandle) {
    let enable_cursor = !cfg!(test);
    match LIVE_RUNTIME.get_or_init(|| create_live_runtime(enable_cursor)) {
        Ok(_) => {
            #[cfg(target_os = "macos")]
            if enable_cursor {
                let _ = app.run_on_main_thread(|| {
                    let _ = platform_macos::cursor::overlay::attach_to_existing_main_thread();
                });
            }
            let _ = app;
        }
        Err(err) => {
            eprintln!("[jianlai/cua-driver] runtime init deferred/failed: {err}");
        }
    }
}

fn live_runtime() -> Result<&'static CuaRuntime> {
    let res = LIVE_RUNTIME.get_or_init(|| create_live_runtime(!cfg!(test)));
    match res {
        Ok(rt) => Ok(rt),
        Err(err) => Err(err.clone()),
    }
}

/// 纯元数据工具注册表（不启虚拟光标线程、不做交互桌面会话检查），供工具 schema 导出与离线测试使用。
pub(crate) fn schema_registry() -> &'static ToolRegistry {
    SCHEMA_REGISTRY.get_or_init(|| {
        let mut cursor_cfg = CursorConfig::default();
        cursor_cfg.enabled = false;
        let mut registry = build_platform_registry(cursor_cfg, false);
        // `run_steps` / `run_script` only inspect metadata here; no invocation occurs on schema_registry.
        let _ = &mut registry;
        registry
    })
}

/// 为每个 Nova 会话 `owner` 生成确定性且合法的 Cua Driver `session` 标签，
/// 使每个会话拥有独立的快照命名空间、`since:"latest"` diff 链与独立虚拟 Agent 光标。
pub(crate) fn session_label_for_owner(owner: &str) -> String {
    use std::hash::{Hash, Hasher};
    let path = Path::new(owner);
    if let Some(leaf) = path.file_name().and_then(|s| s.to_str()) {
        if crate::valid_lyra_session_id(leaf) {
            let cleaned: String = leaf
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(26)
                .collect();
            if !cleaned.is_empty() {
                return format!("nova-{cleaned}");
            }
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    owner.hash(&mut hasher);
    format!("nova-{:012x}", hasher.finish() & 0xffff_ffff_ffff)
}

/// 判断一次 Cua Driver 工具调用是否会触碰物理前台桌面（需要获取前台互斥锁与 Esc 监控）。
/// 默认 `background` 投递与所有只读查询均返回 `false`，实现零阻塞、零抢焦点的真正后台并发。
pub(crate) fn is_foreground_desktop_call(name: &str, args: &Value) -> bool {
    if matches!(name, "bring_to_front" | "get_desktop_state") {
        return true;
    }
    if args.get("delivery_mode").and_then(Value::as_str) == Some("foreground") {
        return true;
    }
    if args.pointer("/target/kind").and_then(Value::as_str) == Some("desktop")
        || args.get("scope").and_then(Value::as_str) == Some("desktop")
    {
        return true;
    }
    if name == "run_steps" {
        if args.get("foreground_fallback").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        if let Some(steps) = args.get("steps").and_then(Value::as_array) {
            for step in steps {
                let sargs = step.get("args").unwrap_or(step);
                if sargs.get("delivery_mode").and_then(Value::as_str) == Some("foreground")
                    || sargs.pointer("/target/kind").and_then(Value::as_str) == Some("desktop")
                    || sargs.get("scope").and_then(Value::as_str) == Some("desktop")
                {
                    return true;
                }
            }
        }
    }
    false
}

/// 结束指定 Nova 会话对应的 Cua Driver 会话（优雅淡出虚拟光标并回收快照）。
#[allow(dead_code)]
pub(crate) async fn end_owner_session(owner: &str) {
    let Ok(rt) = live_runtime() else {
        return;
    };
    let label = session_label_for_owner(owner);
    let _ = rt
        .registry
        .invoke_with_context_and_evidence(
            "end_session",
            json!({ "session": label }),
            rt.context.clone(),
            TrustedInvocationEvidence::default(),
        )
        .await;
}

struct DesktopOwnerGuard;
impl DesktopOwnerGuard {
    fn enter(owner: String) -> Self {
        compat::set_desktop_owner(Some(owner));
        Self
    }
}
impl Drop for DesktopOwnerGuard {
    fn drop(&mut self) {
        compat::set_desktop_owner(None);
    }
}

fn strip_nova_orchestration_keys(args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(map) = out.as_object_mut() {
        for key in [
            "_after",
            "_when",
            "_bind",
            "_comment",
            "_hostApprovedConfirmed",
            "viewportScreenRect",
        ] {
            map.remove(key);
        }
    }
    out
}

fn inject_session_if_missing(name: &str, args: &mut Value, owner: &str) {
    let Some(map) = args.as_object_mut() else {
        return;
    };
    let has_session = map
        .get("session")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if has_session {
        return;
    }
    // Check whether this tool's advertised schema accepts `session`.
    let accepts_session = crate::jianlai_tools::tool_accepts_session(name);
    if accepts_session {
        map.insert("session".into(), json!(session_label_for_owner(owner)));
    }
}

fn image_ext_for_mime(mime: &str) -> &'static str {
    let low = mime.to_ascii_lowercase();
    if low.contains("jpeg") || low.contains("jpg") {
        "jpg"
    } else if low.contains("webp") {
        "webp"
    } else {
        "png"
    }
}

fn infer_frame_stream(name: &str, args: &Value, structured: Option<&Value>) -> String {
    if name == "get_desktop_state" {
        return "desktop".to_owned();
    }
    let wid = structured
        .and_then(|v| {
            v.get("window_id")
                .or_else(|| v.pointer("/observation/window_id"))
                .or_else(|| v.get("windowId"))
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            args.get("window_id")
                .or_else(|| args.pointer("/target/window_id"))
                .and_then(Value::as_u64)
        });
    if let Some(id) = wid.filter(|&v| v > 0) {
        return format!("window-{id}");
    }
    let pid = structured
        .and_then(|v| {
            v.get("pid")
                .or_else(|| v.pointer("/observation/pid"))
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            args.get("pid")
                .or_else(|| args.pointer("/target/pid"))
                .and_then(Value::as_u64)
        });
    if let Some(p) = pid.filter(|&v| v > 0) {
        return format!("pid-{p}");
    }
    "desktop".to_owned()
}

fn save_cua_image(
    owner: &str,
    data_b64: &str,
    mime_type: &str,
    frame_stream: &str,
    snapshot_id: Option<&str>,
) -> Option<Value> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64.trim())
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    let dir = shot_folder(owner, "desktop-shots");
    std::fs::create_dir_all(&dir).ok()?;
    let ext = image_ext_for_mime(mime_type);
    let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = chrono::Utc::now().timestamp_millis();
    let filename = format!("cua-{ts}-{seq}.{ext}");
    let path = dir.join(filename);
    std::fs::write(&path, &bytes).ok()?;

    let dims = image::load_from_memory(&bytes)
        .ok()
        .map(|img| (img.width(), img.height()));

    let mut entry = json!({
        "path": path.to_string_lossy(),
        "mimeType": mime_type,
        "frameStream": frame_stream,
    });
    if let Some((w, h)) = dims {
        entry["width"] = json!(w);
        entry["height"] = json!(h);
    }
    if let Some(sid) = snapshot_id {
        entry["snapshotId"] = json!(sid);
    }
    Some(entry)
}

fn is_chromium_app_summary(summary: &Value) -> bool {
    let exe = summary["exe"].as_str().unwrap_or_default().to_ascii_lowercase();
    let app = summary["app"].as_str().unwrap_or_default().to_ascii_lowercase();
    matches!(exe.as_str(), "chrome" | "msedge" | "brave" | "arc" | "chromium")
        || app.contains("chrome")
        || app.contains("edge")
}

fn is_dialog_summary(summary: &Value) -> bool {
    matches!(
        summary["class"].as_str().unwrap_or_default(),
        "#32770" | "#32768" | "Credential Dialog Xaml Host"
    )
}

fn detect_browser_reverse_handoff(fg_before: Option<&Value>, fg_after: Option<&Value>) -> Option<Value> {
    let before = fg_before?;
    let after = fg_after?;
    if !is_dialog_summary(before) {
        return None;
    }
    if is_dialog_summary(after) || !is_chromium_app_summary(after) {
        return None;
    }
    let wid = after["hwnd"].as_u64().filter(|&v| v > 0)?;
    Some(json!({
        "target": "browser",
        "reason": "dialog_closed_to_browser",
        "windowId": wid,
        "app": after["app"],
        "title": after["title"],
        "nextTool": "browser_view"
    }))
}

fn cua_result_to_nova_json(
    name: &str,
    args: &Value,
    owner: &str,
    raw: CuaToolResult,
    fg_before: Option<&Value>,
    fg_after: Option<&Value>,
) -> Value {
    let is_error = raw.is_error == Some(true);
    let mut obj = match raw.structured_content {
        Some(Value::Object(map)) => map,
        Some(other) => {
            let mut m = Map::new();
            m.insert("data".into(), other);
            m
        }
        None => Map::new(),
    };

    let mut text_parts: Vec<String> = Vec::new();
    let mut raw_images: Vec<(String, String)> = Vec::new();
    for item in raw.content {
        match item {
            Content::Text { text, .. } => {
                if !text.trim().is_empty() {
                    text_parts.push(text);
                }
            }
            Content::Image { data, mime_type, .. } => {
                raw_images.push((data, mime_type));
            }
        }
    }

    let snapshot_id = obj
        .get("snapshot_id")
        .or_else(|| obj.get("observation").and_then(|o| o.get("snapshot_id")))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let frame_stream = infer_frame_stream(name, args, Some(&Value::Object(obj.clone())));

    if !raw_images.is_empty() {
        let mut saved_images = Vec::with_capacity(raw_images.len());
        for (data, mime) in raw_images {
            if let Some(img) =
                save_cua_image(owner, &data, &mime, &frame_stream, snapshot_id.as_deref())
            {
                saved_images.push(img);
            }
        }
        if !saved_images.is_empty() {
            obj.insert("images".into(), Value::Array(saved_images));
        }
    }

    if !text_parts.is_empty() {
        let joined = text_parts.join("\n");
        if is_error && !obj.contains_key("error") {
            obj.insert("error".into(), json!(joined));
        }
        obj.entry("text".to_owned()).or_insert_with(|| json!(joined));
    }

    if let Some(wid) = obj
        .get("window_id")
        .or_else(|| obj.get("observation").and_then(|o| o.get("window_id")))
        .and_then(Value::as_u64)
    {
        obj.entry("windowId".to_owned()).or_insert_with(|| json!(wid));
    }

    if let Some(handoff) = detect_browser_reverse_handoff(fg_before, fg_after) {
        let delta = obj
            .entry("delta".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(dmap) = delta.as_object_mut() {
            dmap.insert("handoff".into(), handoff.clone());
        }
        obj.entry("handoff".to_owned()).or_insert(handoff);
    }

    // Attach learned experience hint for observed app (progressive disclosure, deduped per turn).
    if !is_error {
        let app_hint_key = obj
            .get("app_name")
            .or_else(|| obj.get("app"))
            .or_else(|| obj.get("observation").and_then(|o| o.get("app_name")))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(app_name) = app_hint_key.filter(|s| !s.trim().is_empty()) {
            if let Some(hint) =
                crate::tool_experience::hint(&crate::tool_experience::dir(), "jianlai", owner, &app_name)
            {
                obj.entry("experienceHint".to_owned()).or_insert(hint);
            }
        }
    }

    obj.insert("source".into(), json!("jianlai"));
    obj.insert("tool".into(), json!(name));
    if is_error {
        obj.insert("isError".into(), json!(true));
        obj.insert("ok".into(), json!(false));
    } else {
        obj.entry("ok".to_owned()).or_insert_with(|| json!(true));
    }

    Value::Object(obj)
}

fn execute_experience(args: &Value, owner: &str) -> Result<Value> {
    let mapped = crate::jianlai_tools::arguments("jianlai_experience", args)?;
    let operation = mapped["operation"]
        .as_str()
        .ok_or_else(|| "jianlai_experience 缺少 operation".to_string())?;
    let experience = mapped["experience"].clone();
    let mut snapshot_for_store = mapped
        .get("snapshotId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if operation == "experience_save" {
        if let Some(rec_id) = experience
            .get("recordingId")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            snapshot_for_store = Some(format!("demo:{rec_id}"));
        }
    }
    let exp_op = match operation {
        "experience_search" => "search",
        "experience_save" => "save",
        "experience_feedback" => "feedback",
        other => return Err(format!("不支持的经验操作：{other}")),
    };
    let mut payload = json!({
        "operation": exp_op,
        "experience": experience,
    });
    if let Some(sid) = snapshot_for_store {
        payload["snapshotId"] = json!(sid);
    }
    let scope_hint = payload
        .pointer("/experience/scope")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut res = crate::tool_experience::execute(
        &crate::tool_experience::dir(),
        "jianlai",
        owner,
        &payload,
        scope_hint.as_deref(),
    )?;
    if let Some(map) = res.as_object_mut() {
        map.insert("source".into(), json!("jianlai"));
        map.insert("tool".into(), json!("jianlai_experience"));
        map.entry("ok".to_owned()).or_insert_with(|| json!(true));
    }
    Ok(res)
}

/// 统一可取消桌面工具执行入口（供 `lyra/tools.rs`、`context_service.rs` 与 `automation_mcp.rs` 调用）。
pub(crate) async fn execute_tool_cancellable(
    _root: &Path,
    name: &str,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value> {
    if cancelled.as_ref().is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err("已取消".into());
    }
    if name == "jianlai_experience" {
        return execute_experience(args, owner);
    }
    if !crate::jianlai_tools::is_cua_tool(name) {
        return Err(format!("未知剑来桌面工具：{name}"));
    }
    if crate::jianpu::recording() {
        return Err(
            "剑谱录制中，桌面正由用户演示，本次未执行；等用户停止录制（Alt+R）后再调用".into(),
        );
    }

    let mut clean_args = strip_nova_orchestration_keys(args);
    inject_session_if_missing(name, &mut clean_args, owner);

    let foreground = is_foreground_desktop_call(name, &clean_args);
    let _lease = if foreground {
        Some(acquire_physical_desktop_lock("jianlai", Duration::from_secs(5), cancelled.clone()).await?)
    } else {
        None
    };
    let _owner_guard = foreground.then(|| DesktopOwnerGuard::enter(owner.to_owned()));
    let fg_before = foreground.then(foreground_window_summary).flatten();

    let rt = live_runtime()?;
    let call_name = name.to_owned();
    let call_args = clean_args.clone();
    let invoke_fut = rt.registry.invoke_with_context_and_evidence(
        &call_name,
        call_args,
        rt.context.clone(),
        TrustedInvocationEvidence::default(),
    );

    let raw_result = match cancelled {
        Some(flag) => {
            let cancel_fut = async move {
                loop {
                    if flag.load(Ordering::Acquire) {
                        break;
                    }
                    #[cfg(windows)]
                    if foreground && escape_requested(5000) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            };
            tokio::select! {
                res = invoke_fut => res,
                _ = cancel_fut => {
                    #[cfg(windows)]
                    if foreground && escape_requested(5000) {
                        return Ok(json!({
                            "source": "jianlai",
                            "tool": name,
                            "status": "user_intervened",
                            "ok": false,
                            "error": "用户按了 Esc 叫停操作电脑：本次桌面动作已中止。不要重试，等待用户确认。"
                        }));
                    }
                    return Err("已取消".into());
                }
            }
        }
        None => invoke_fut.await,
    };

    let fg_after = foreground.then(foreground_window_summary).flatten();
    Ok(cua_result_to_nova_json(
        name,
        &clean_args,
        owner,
        raw_result,
        fg_before.as_ref(),
        fg_after.as_ref(),
    ))
}

/// 兼容旧签名调用方：若 `args["tool"]` 存在则按原生工具名派发。
#[allow(dead_code)]
pub(crate) async fn execute_cancellable(
    root: &Path,
    args: &Value,
    owner: &str,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<Value> {
    let tool_name = args
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("list_windows");
    let inner_args = args.get("arguments").unwrap_or(args);
    execute_tool_cancellable(root, tool_name, inner_args, owner, cancelled).await
}

/// Cua Driver 注册表已知的所有工具名集合（用于测试与白名单校验）。
#[cfg(test)]
pub(crate) fn registered_cua_tool_names() -> std::collections::HashSet<String> {
    schema_registry()
        .iter_defs()
        .map(|(name, _)| name.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cua_driver_schema_registry_exposes_core_desktop_tools() {
        let names = registered_cua_tool_names();
        for required in [
            "list_apps",
            "list_windows",
            "launch_app",
            "get_window_state",
            "get_desktop_state",
            "run_steps",
            "run_script",
            "click",
            "double_click",
            "right_click",
            "type_text",
            "set_value",
            "press_key",
            "hotkey",
            "scroll",
            "drag",
            "move_cursor",
            "invoke_menu",
            "set_window_frame",
            "verify_state",
            "zoom",
            "clipboard_read",
            "clipboard_write",
            "bring_to_front",
            "kill_app",
            "get_screen_size",
            "get_cursor_position",
            "check_permissions",
            "set_agent_cursor_enabled",
            "set_agent_cursor_motion",
            "set_agent_cursor_theme",
            "set_agent_cursor_badge",
            "get_agent_cursor_state",
            "get_guide",
        ] {
            assert!(
                names.contains(required),
                "cua-driver registry missing expected desktop tool: {required}"
            );
        }
    }

    #[test]
    fn foreground_detection_keeps_default_background_calls_lock_free() {
        assert!(!is_foreground_desktop_call("list_windows", &json!({})));
        assert!(!is_foreground_desktop_call("get_window_state", &json!({"pid": 1, "window_id": 2})));
        assert!(!is_foreground_desktop_call("click", &json!({"pid": 1, "element_token": "s1:2"})));
        assert!(!is_foreground_desktop_call(
            "click",
            &json!({"pid": 1, "element_token": "s1:2", "delivery_mode": "background"})
        ));
        assert!(!is_foreground_desktop_call(
            "run_steps",
            &json!({"pid": 1, "window_id": 2, "steps": [{"tool": "click", "args": {"element_token": "s1:2"}}]})
        ));
        assert!(is_foreground_desktop_call("bring_to_front", &json!({"pid": 1, "window_id": 2})));
        assert!(is_foreground_desktop_call("get_desktop_state", &json!({})));
        assert!(is_foreground_desktop_call(
            "click",
            &json!({"pid": 1, "x": 10, "y": 20, "delivery_mode": "foreground"})
        ));
        assert!(is_foreground_desktop_call(
            "click",
            &json!({"target": {"kind": "desktop", "display_id": "primary"}, "x": 10, "y": 20})
        ));
        assert!(is_foreground_desktop_call(
            "run_steps",
            &json!({"pid": 1, "foreground_fallback": true, "steps": [{"tool": "click", "args": {"x": 1, "y": 2}}]})
        ));
    }

    #[test]
    fn session_label_for_owner_is_deterministic_and_sanitized() {
        let session = std::env::temp_dir()
            .join("alkaid")
            .join("tool-results")
            .join("abc-1");
        let label = session_label_for_owner(&session.to_string_lossy());
        assert_eq!(label, "nova-abc-1");
        assert_eq!(shot_folder(&session.to_string_lossy(), "browser-shots"), session.join("browser-shots"));

        let fallback = session_label_for_owner("arbitrary/owner with spaces");
        assert!(fallback.starts_with("nova-"));
        assert!(fallback.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(fallback, session_label_for_owner("arbitrary/owner with spaces"));
    }

    #[test]
    fn cua_result_saves_png_images_and_preserves_structured_contract() {
        let dir = tempfile::tempdir().unwrap();
        let owner = dir.path().join("alkaid").join("tool-results").join("sess-42");
        let img = image::RgbaImage::from_pixel(4, 3, image::Rgba([10, 20, 30, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let raw = CuaToolResult {
            content: vec![
                Content::Text {
                    text: "window_id=99 pid=123 snapshot_id=s00000001".into(),
                    annotations: None,
                },
                Content::Image {
                    data: b64,
                    mime_type: "image/png".into(),
                    annotations: None,
                },
            ],
            is_error: None,
            structured_content: Some(json!({
                "snapshot_id": "s00000001",
                "window_id": 99,
                "pid": 123,
                "tree_markdown": "- [1] Button \"OK\"",
                "effect": "confirmed",
                "route": "accessibility"
            })),
            action_record: None,
        };
        let out = cua_result_to_nova_json(
            "get_window_state",
            &json!({"pid": 123, "window_id": 99}),
            &owner.to_string_lossy(),
            raw,
            None,
            None,
        );
        assert_eq!(out["source"], "jianlai");
        assert_eq!(out["tool"], "get_window_state");
        assert_eq!(out["snapshot_id"], "s00000001");
        assert_eq!(out["windowId"], 99);
        assert_eq!(out["tree_markdown"], "- [1] Button \"OK\"");
        let imgs = out["images"].as_array().expect("saved image list");
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0]["width"], 4);
        assert_eq!(imgs[0]["height"], 3);
        assert_eq!(imgs[0]["frameStream"], "window-99");
        assert!(Path::new(imgs[0]["path"].as_str().unwrap()).is_file());
    }

    #[tokio::test]
    async fn live_cua_runtime_lists_windows_and_screen_size() {
        let dir = tempfile::tempdir().unwrap();
        let owner = dir.path().to_string_lossy().to_string();
        let apps = execute_tool_cancellable(dir.path(), "list_apps", &json!({}), &owner, None).await;
        // On interactive Windows/macOS/Linux desktop this succeeds with an apps list;
        // on headless Session 0 CI it may return a clear interactive-session error.
        let Ok(apps_val) = apps else {
            return;
        };
        assert_eq!(apps_val["source"], "jianlai");
        assert_eq!(apps_val["tool"], "list_apps");
        assert!(apps_val.get("apps").is_some() || apps_val.get("text").is_some());

        let screen = execute_tool_cancellable(dir.path(), "get_screen_size", &json!({}), &owner, None)
            .await
            .expect("get_screen_size");
        assert_eq!(screen["ok"], true);
        assert!(screen["width"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(screen["height"].as_f64().unwrap_or(0.0) > 0.0);

        // QuickJS embedded run_script end-to-end check (verifies init_self_weak + JS bindings).
        let script = execute_tool_cancellable(
            dir.path(),
            "run_script",
            &json!({
                "script": "const wins = await cua.listWindows(); return { count: wins.length, platform: cua.computer.target };"
            }),
            &owner,
            None,
        )
        .await
        .expect("run_script");
        assert_eq!(script["ok"], true, "run_script failed: {script}");
        assert!(script.pointer("/value/count").and_then(Value::as_u64).is_some()
            || script.pointer("/result/count").and_then(Value::as_u64).is_some());

        // Real background window observation + screenshot extraction + incremental diff read.
        let wins = execute_tool_cancellable(dir.path(), "list_windows", &json!({}), &owner, None)
            .await
            .expect("list_windows");
        if let Some(win) = wins
            .get("windows")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter().find(|w| {
                    w.get("is_on_screen").and_then(Value::as_bool) != Some(false)
                        && w.get("pid").and_then(Value::as_u64).unwrap_or(0) > 0
                        && w.get("window_id").and_then(Value::as_u64).unwrap_or(0) > 0
                })
            })
        {
            let pid = win["pid"].as_u64().unwrap();
            let wid = win["window_id"].as_u64().unwrap();
            let state = execute_tool_cancellable(
                dir.path(),
                "get_window_state",
                &json!({ "pid": pid, "window_id": wid, "max_elements": 60 }),
                &owner,
                None,
            )
            .await
            .expect("get_window_state");
            if state["ok"] == true {
                assert!(state["snapshot_id"].as_str().is_some_and(|s| !s.is_empty()));
                assert_eq!(state["windowId"], wid);
                if let Some(imgs) = state.get("images").and_then(Value::as_array) {
                    if let Some(img0) = imgs.first() {
                        assert!(Path::new(img0["path"].as_str().unwrap_or_default()).is_file());
                    }
                }
                let diff = execute_tool_cancellable(
                    dir.path(),
                    "get_window_state",
                    &json!({ "pid": pid, "window_id": wid, "since": "latest", "include_screenshot": false, "max_elements": 60 }),
                    &owner,
                    None,
                )
                .await
                .expect("get_window_state since=latest");
                assert_eq!(diff["ok"], true, "diff read failed: {diff}");
            }
        }
    }
}
