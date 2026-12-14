//! 桌面自动化经验工具（`jianlai_experience`）与跨模块共享原语。
//!
//! 桌面 UI 观察与键鼠执行已全部由内置 Cua Driver MCP（`lyra::mcp::cua`）承担，
//! 原有剑来桌面捕获/输入/OCR/UIA 引擎代码已彻底移除，此处仅保留：
//! - `jianlai_experience` 经验图谱读写；
//! - `browser::engine` / `agent_glow` / `jianpu` 复用的共享窗口探测、指针渲染与物理桌面锁原语（`compat`）。

use serde_json::{json, Value};

mod compat;

pub use compat::{
    browser_render_widget_screen_rect, foreground_window_summary, scan_browser_native_overlays,
};
#[cfg_attr(not(test), allow(unused_imports))]
pub use compat::{escape_requested, user_intervened_recently};
#[allow(unused_imports)]
pub(crate) use compat::{
    acquire_physical_desktop_lock, clear_direct_browser_engagement, desktop_owner, input_activity,
    paint_pointer, physical_desktop_lock, pointer_pixels, polygon_sd, set_desktop_owner,
    shot_folder, window_label, CURSOR_GLOW, MARKER_GLOW, POINTER_TIP,
};
#[cfg(windows)]
pub(crate) use compat::user_escaped;

pub(crate) const COMPLETION_GUIDANCE: &str = "默认全程后台投递（delivery_mode=\"background\"，不抢焦点、不动真鼠标）；同屏已确定步骤尽量合并为一次 run_steps(..., observe:{})，增量复查用 since:\"latest\"。核对最新截图/状态确认目标已达成即汇报结束，绝不重放发送/提交/删除等不可逆动作。";

/// 执行 `jianlai_experience`（桌面操作经验检索、保存与反馈）。
pub(crate) fn execute_experience(args: &Value, owner: &str) -> Result<Value, String> {
    let mapped = crate::jianlai_tools::experience_arguments(args)?;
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
        other => return Err(format!("未知经验操作：{other}")),
    };
    let mut store_args = json!({
        "operation": exp_op,
        "experience": experience,
    });
    if let Some(sid) = snapshot_for_store {
        store_args["snapshotId"] = json!(sid);
    }
    let scope_hint = experience.get("scope").and_then(Value::as_str);
    let mut res = crate::tool_experience::execute(
        &crate::tool_experience::dir(),
        "jianlai",
        owner,
        &store_args,
        scope_hint,
    )?;
    if let Some(map) = res.as_object_mut() {
        map.insert("source".into(), json!("jianlai_experience"));
        map.insert("tool".into(), json!("jianlai_experience"));
        map.entry("ok".to_owned()).or_insert_with(|| json!(true));
    }
    Ok(res)
}
