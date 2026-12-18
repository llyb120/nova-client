//! Local prompt routing and terminal helpers shared by the desktop and orchestrator.
use crate::{is_running, threads::PromptImage, AppState, SCRATCH_MARK};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

#[path = "remote_terminal_ask.rs"]
pub(crate) mod remote_terminal_ask;

pub(crate) use remote_terminal_ask::{
    parse_free_text_for_ask as parse_free_text_for_ask_public,
    ParsedAskAction as ParsedAskActionPublic,
};

pub const EV_FIRE_START: &str = "fire:start";
/// 有界面时，远程提示词交给前端统一输入入口处理内置/自定义指令。
pub const EV_REMOTE_PROMPT_DISPATCH: &str = "remote-prompt:dispatch";

pub(crate) fn make_scratch_dir() -> Result<String, String> {
    let name = format!(
        "remote-{}-{}",
        chrono::Local::now().format("%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().to_string()[..4]
    );
    let dir = std::env::temp_dir().join(SCRATCH_MARK).join(name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
    Ok(dir.to_string_lossy().to_string())
}

pub(crate) fn route_fire_command(
    app: &AppHandle,
    thread_id: &str,
    text: &str,
    images: &[PromptImage],
) -> Result<bool, String> {
    let trimmed = text.trim();
    if is_target_only_command(trimmed) {
        return Err("/target 只能与 /fire 一起发送".into());
    }
    if !is_fire_command(trimmed) {
        return Ok(false);
    }
    if crate::server::is_headless() {
        return Err("/fire 在无界面（headless）模式下暂不支持".into());
    }
    if !images.is_empty() {
        return Err("/fire 暂不支持附件".into());
    }
    // 与前端 startFireRelay 对齐的前置校验，避免无效事件进入 UI。
    validate_fire_input(trimmed)?;
    {
        let state = app.state::<AppState>();
        let store = state.store.lock().unwrap();
        let thread = store.get(thread_id).ok_or("会话不存在")?;
        if thread.roaming_role.is_some() {
            return Err("/fire 仅支持本地普通会话".into());
        }
        if !thread.agent_kind.is_supported() {
            return Err("已移除后端不可用，请先选择其他后端".into());
        }
        if is_running(&state, thread) {
            return Err("请等待当前会话结束后再启动 /fire".into());
        }
    }
    let _ = app.emit(
        EV_FIRE_START,
        json!({ "threadId": thread_id, "text": trimmed }),
    );
    Ok(true)
}

fn is_fire_command(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"/fire") {
        return false;
    }
    bytes.len() == 5 || matches!(bytes[5], b' ' | b'\t' | b'\n' | b'\r')
}

fn is_target_only_command(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 7 || !bytes[..7].eq_ignore_ascii_case(b"/target") {
        return false;
    }
    bytes.len() == 7 || matches!(bytes[7], b' ' | b'\t' | b'\n' | b'\r')
}

fn validate_fire_input(input: &str) -> Result<(), String> {
    let body = strip_fire_prefix(input);
    let mut target_starts = Vec::new();
    let lower = body.to_ascii_lowercase();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        let at_line_start = i == 0 || bytes[i - 1] == b'\n';
        if at_line_start && lower.as_bytes()[i..i + 7] == *b"/target" {
            let after = i + 7;
            if after == bytes.len() || matches!(bytes[after], b' ' | b'\t' | b'\n' | b'\r') {
                target_starts.push(i);
                i = after;
                continue;
            }
        }
        i += 1;
    }
    if target_starts.len() > 1 {
        return Err("每个 /fire 只能指定一次 /target".into());
    }
    if let Some(start) = target_starts.first().copied() {
        let goal = body[..start].trim();
        if goal.is_empty() {
            return Err("请在 /fire 后输入目标".into());
        }
        let after_keyword = body[start + 7..].trim_start_matches([' ', '\t']);
        if after_keyword.trim().is_empty() {
            return Err("请在 /target 后输入验收规则".into());
        }
        return Ok(());
    }
    if body.trim().is_empty() {
        return Err("请在 /fire 后输入目标".into());
    }
    Ok(())
}

fn strip_fire_prefix(input: &str) -> &str {
    let bytes = input.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"/fire") {
        return input;
    }
    let mut rest = &input[5..];
    if let Some(stripped) = rest.strip_prefix("\r\n") {
        return stripped;
    }
    if let Some(stripped) = rest.strip_prefix('\n').or_else(|| rest.strip_prefix('\r')) {
        return stripped;
    }
    while let Some(stripped) = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t')) {
        rest = stripped;
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_command_detection_matches_frontend() {
        assert!(is_fire_command("/fire"));
        assert!(is_fire_command("/FIRE do it"));
        assert!(is_fire_command("/fire\nline"));
        assert!(!is_fire_command("/firefox"));
        assert!(!is_fire_command("fire now"));
        assert!(is_target_only_command("/target rules"));
        assert!(!is_target_only_command("/fire\n/target rules"));
    }

    #[test]
    fn fire_input_validation_requires_goal_and_single_target() {
        assert!(validate_fire_input("/fire").is_err());
        assert!(validate_fire_input("/fire   ").is_err());
        assert!(validate_fire_input("/fire ship it").is_ok());
        assert!(validate_fire_input("/fire ship it\n/target must pass tests").is_ok());
        assert!(validate_fire_input("/fire ship it\n/target").is_err());
        assert!(validate_fire_input("/fire ship it\n/target a\n/target b").is_err());
    }
}
