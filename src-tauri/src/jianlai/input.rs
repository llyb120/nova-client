//! Action coordinate mapping, key parsing & validation, batch pacing, physical mouse/keyboard input,
//! live UIA target resolution & semantic action dispatch, background actions, and `wait_until`.

use super::*;
use crate::visual_guard::changed_tiles;
use enigo::{Axis, Button, Direction, Key, Keyboard, Mouse};
use xcap::{Monitor, Window};

/// Tracks physical left-click focus continuity `(sx, sy, fg_hwnd)` within a single `jianlai_act` batch
/// so `[click(p), type(p, text)]` or `[click(id=1), type(id=1, text)]` never double-glides or double-clicks!
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BatchClickFocusState {
    pub(super) last_clicked_id: Option<u32>,
    pub(super) last_clicked_screen_pt: Option<(i32, i32, u32)>,
}

impl BatchClickFocusState {
    pub(super) fn clear(&mut self) {
        self.last_clicked_id = None;
        self.last_clicked_screen_pt = None;
    }

    pub(super) fn record_click(&mut self, id: Option<u32>, screen_pt: Option<(i32, i32)>, fg_hwnd: Option<u32>) {
        match (screen_pt, fg_hwnd.filter(|&h| h != 0)) {
            (Some((sx, sy)), Some(fg)) => {
                self.last_clicked_id = id;
                self.last_clicked_screen_pt = Some((sx, sy, fg));
            }
            _ => self.clear(),
        }
    }

    /// Pure predicate deciding whether `type` can skip its redundant pointer glide + left click + post-click sleep.
    pub(super) fn should_skip_type_click(
        &self,
        type_id: Option<u32>,
        type_screen_pt: Option<(i32, i32)>,
        current_fg_hwnd: Option<u32>,
    ) -> bool {
        let Some((lx, ly, lfg)) = self.last_clicked_screen_pt else {
            return false;
        };
        if lfg == 0 || current_fg_hwnd != Some(lfg) {
            return false;
        }
        if type_id.is_some() && type_id == self.last_clicked_id {
            return true;
        }
        type_screen_pt.is_some_and(|(sx, sy)| {
            let dx = sx as i64 - lx as i64;
            let dy = sy as i64 - ly as i64;
            dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy)) <= 36
        })
    }
}

pub(super) fn action_shot<'a>(shots: &'a [Shot], image_id: Option<&str>) -> Result<&'a Shot> {
    if let Some(id) = image_id {
        if let Some(shot) = shots.iter().find(|s| s.image_id == id) { return Ok(shot); }
    } else if let [only] = shots {
        return Ok(only);
    }
    // Coordinates are per image: list each id with its pixel size/region so the caller can re-map x,y instead of guessing.
    let list = shots.iter().map(|s| format!("{}（{}x{}{}）", s.image_id, s.pixels.0, s.pixels.1,
        s.region.map(|r| format!("，原始区域x{} y{} {}x{}", r.x, r.y, r.width, r.height)).unwrap_or_default())).collect::<Vec<_>>().join(", ");
    Err(format!("imageId缺失或不属于此截图；可用imageId：{list}。x/y须按所选图片的像素坐标重算；沿用当前snapshotId并修正imageId，无需重新截图"))
}

pub(super) fn point(shot: &Shot, x: Option<i32>, y: Option<i32>) -> Result<(i32, i32)> {
    let (x, y) = (x.ok_or("缺少x坐标")?, y.ok_or("缺少y坐标")?);
    let (pw, ph) = shot.pixels;
    if x < 0 || y < 0 || x as u32 >= pw || y as u32 >= ph || pw == 0 || ph == 0
        || shot.source_pixels.0 == 0 || shot.source_pixels.1 == 0 {
        return Err("坐标超出原始截图范围".into());
    }
    let (x, y) = (x as i128, y as i128);
    let s = &shot.surface;
    let r = shot.region.unwrap_or(Region { x:0, y:0, width:shot.source_pixels.0, height:shot.source_pixels.1 });
    // Aim at the image pixel's centre (x+0.5): flooring the corner biases clicks up-left on downscaled shots.
    let px = s.x as i128 + (2 * r.x as i128 * pw as i128 + (2 * x + 1) * r.width as i128)
        * s.width as i128 / (2 * pw as i128 * shot.source_pixels.0 as i128);
    let py = s.y as i128 + (2 * r.y as i128 * ph as i128 + (2 * y + 1) * r.height as i128)
        * s.height as i128 / (2 * ph as i128 * shot.source_pixels.1 as i128);
    Ok((
        i32::try_from(px).map_err(err)?,
        i32::try_from(py).map_err(err)?,
    ))
}
/// act 的坐标空间：图片像素（默认，需一张观察）或屏幕物理像素（UIA 控件矩形，免截图）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Space {
    Image,
    Screen,
}

pub(super) fn resolve_point(
    shot: Option<&Shot>,
    space: Space,
    x: Option<i32>,
    y: Option<i32>,
) -> Result<(i32, i32)> {
    match space {
        // 屏幕空间允许负坐标（多显示器在左/上）；范围由调用方按当前显示器布局另行校验。
        Space::Screen => Ok((x.ok_or("缺少x坐标")?, y.ok_or("缺少y坐标")?)),
        Space::Image => point(shot.ok_or("坐标动作需要截图")?, x, y),
    }
}

pub(super) fn action_activity(a: &Action) -> &'static str {
    match a.action.as_str() {
        "click" | "double_click" | "toggle" | "select" => "点击控件",
        "type" => "输入内容",
        "press" => "发送按键",
        "scroll" => "滚动页面",
        "drag" => "拖动控件",
        "dismiss" => "关闭弹层",
        "wait" | "wait_until" => "等待界面",
        "move" => "移动指针",
        _ => "操作桌面",
    }
}

/// Splits a key combination string on `+` while preserving literal `+` as a key token
/// (e.g. `"Ctrl++"` -> `["Ctrl", "+"]`, `"Ctrl+Shift++"` -> `["Ctrl", "Shift", "+"]`, `"+"` -> `["+"]`).
pub(super) fn split_key_combo(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            if i == start {
                // Leading `+` or `+` right after another `+` is a literal `+` key token.
                parts.push("+");
                i += 1;
                start = i;
                continue;
            }
            parts.push(&raw[start..i]);
            i += 1;
            start = i;
            // Trailing `+` (e.g. "Ctrl++") means the main key is literal `+`.
            if i == bytes.len() {
                parts.push("+");
                break;
            }
            continue;
        }
        i += 1;
    }
    if start < bytes.len() {
        parts.push(&raw[start..]);
    }
    parts
}

#[cfg(windows)]
pub(super) fn windows_shifted_punctuation_vk(token: &str) -> Option<u32> {
    Some(match token {
        "!" => 0x31, // Shift+1
        "@" => 0x32, // Shift+2
        "#" => 0x33, // Shift+3
        "$" => 0x34, // Shift+4
        "%" => 0x35, // Shift+5
        "^" => 0x36, // Shift+6
        "&" => 0x37, // Shift+7
        "*" => 0x38, // Shift+8
        "(" => 0x39, // Shift+9
        ")" => 0x30, // Shift+0
        "_" => 0xBD, // Shift+VK_OEM_MINUS
        "{" => 0xDB, // Shift+VK_OEM_4
        "}" => 0xDD, // Shift+VK_OEM_6
        "|" => 0xDC, // Shift+VK_OEM_5
        ":" => 0xBA, // Shift+VK_OEM_1
        "\"" => 0xDE, // Shift+VK_OEM_7
        "<" => 0xBC, // Shift+VK_OEM_COMMA
        ">" => 0xBE, // Shift+VK_OEM_PERIOD
        "?" => 0xBF, // Shift+VK_OEM_2
        "~" => 0xC0, // Shift+VK_OEM_3
        _ => return None,
    })
}

pub(super) fn keys(raw: &str) -> Result<Vec<Key>> {
    let tokens = split_key_combo(raw);
    if tokens.is_empty() {
        return Err("按键不能为空".into());
    }
    let mut result = Vec::with_capacity(tokens.len() + 1);
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut needs_extra_shift = false;
    for s in tokens {
        let low = s.to_ascii_lowercase();
        let key = match low.as_str() {
            "ctrl" | "control" => Key::Control,
            "alt" | "option" => Key::Alt,
            "shift" => Key::Shift,
            "meta" | "super" | "cmd" | "win" => Key::Meta,
            "enter" | "return" => Key::Return,
            "tab" => Key::Tab,
            "escape" | "esc" => Key::Escape,
            "space" => Key::Space,
            "backspace" => Key::Backspace,
            "delete" => Key::Delete,
            "left" | "arrowleft" => Key::LeftArrow,
            "right" | "arrowright" => Key::RightArrow,
            "up" | "arrowup" => Key::UpArrow,
            "down" | "arrowdown" => Key::DownArrow,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "f1" => Key::F1,
            "f2" => Key::F2,
            "f3" => Key::F3,
            "f4" => Key::F4,
            "f5" => Key::F5,
            "f6" => Key::F6,
            "f7" => Key::F7,
            "f8" => Key::F8,
            "f9" => Key::F9,
            "f10" => Key::F10,
            "f11" => Key::F11,
            "f12" => Key::F12,
            // Windows physical OEM, shifted punctuation & special virtual keys (bypasses Enigo 0.6 VkKeyScanExW bug).
            #[cfg(windows)]
            "-" | "minus" => Key::Other(0xBD), // VK_OEM_MINUS
            #[cfg(windows)]
            "=" | "equal" | "+" | "plus" => Key::Other(0xBB), // VK_OEM_PLUS
            #[cfg(windows)]
            "," | "comma" => Key::Other(0xBC), // VK_OEM_COMMA
            #[cfg(windows)]
            "." | "period" => Key::Other(0xBE), // VK_OEM_PERIOD
            #[cfg(windows)]
            "/" | "slash" => Key::Other(0xBF), // VK_OEM_2
            #[cfg(windows)]
            "`" | "backquote" | "grave" => Key::Other(0xC0), // VK_OEM_3
            #[cfg(windows)]
            "[" | "bracketleft" => Key::Other(0xDB), // VK_OEM_4
            #[cfg(windows)]
            "\\" | "backslash" => Key::Other(0xDC), // VK_OEM_5
            #[cfg(windows)]
            "]" | "bracketright" => Key::Other(0xDD), // VK_OEM_6
            #[cfg(windows)]
            "'" | "quote" => Key::Other(0xDE), // VK_OEM_7
            #[cfg(windows)]
            ";" | "semicolon" => Key::Other(0xBA), // VK_OEM_1
            #[cfg(windows)]
            "insert" => Key::Other(0x2D), // VK_INSERT
            #[cfg(windows)]
            "printscreen" | "prtsc" => Key::Other(0x2C), // VK_SNAPSHOT
            #[cfg(windows)]
            "pause" => Key::Other(0x13), // VK_PAUSE
            #[cfg(windows)]
            "capslock" => Key::Other(0x14), // VK_CAPITAL
            #[cfg(windows)]
            "numlock" => Key::Other(0x90), // VK_NUMLOCK
            #[cfg(windows)]
            "menu" | "apps" | "contextmenu" => Key::Other(0x5D), // VK_APPS
            #[cfg(windows)]
            _ if windows_shifted_punctuation_vk(s).is_some() => {
                needs_extra_shift = true;
                Key::Other(windows_shifted_punctuation_vk(s).unwrap())
            }
            #[cfg(windows)]
            _ if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                Key::Other(s.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            // macOS: map ALL printable keys to physical ANSI CGKeyCodes (`Key::Other`) to completely
            // bypass `enigo` Carbon `TISCopyCurrentKeyboardInputSource` SIGTRAP on Tokio blocking threads!
            #[cfg(target_os = "macos")]
            _ => match background::mac_key_code(&low) {
                Some((shift, code)) => {
                    if shift {
                        needs_extra_shift = true;
                    }
                    Key::Other(code as u32)
                }
                None => return Err(format!("不支持的按键：{s}")),
            },
            #[cfg(not(any(windows, target_os = "macos")))]
            "plus" => Key::Unicode('+'),
            #[cfg(not(any(windows, target_os = "macos")))]
            "minus" => Key::Unicode('-'),
            #[cfg(not(any(windows, target_os = "macos")))]
            "equal" => Key::Unicode('='),
            #[cfg(not(target_os = "macos"))]
            _ if s.chars().count() == 1 => Key::Unicode(s.chars().next().unwrap()),
            #[cfg(not(target_os = "macos"))]
            _ => return Err(format!("不支持的按键：{s}")),
        };
        result.push(key);
    }
    if needs_extra_shift && !result.contains(&Key::Shift) {
        // Insert Shift before the final main key so press/release ordering matches physical combos.
        let pos = result.len().saturating_sub(1);
        result.insert(pos, Key::Shift);
    }
    if result.len() > 4 {
        return Err("组合键最多4键".into());
    }
    Ok(result)
}

pub(super) fn apply_drag_to_alias(a: &mut Action) -> Result<()> {
    let Some(dest) = a.to.take() else {
        return Ok(());
    };
    if a.action != "drag" {
        return Err("to 仅用于 drag".into());
    }
    if dest.id.is_none() && dest.x.is_none() && dest.y.is_none() {
        return Err("drag.to 需要提供 id 或 x/y".into());
    }
    if dest.x.is_some() != dest.y.is_some() {
        return Err("drag.to 的 x 与 y 必须同时提供".into());
    }
    if dest.id.is_some() && (dest.x.is_some() || a.to_x.is_some() || a.to_y.is_some()) {
        return Err("drag 终点 id 与 toX/toY 不能同时提供".into());
    }
    if let Some(tid) = dest.id {
        if a.to_id.is_some_and(|old| old != tid) {
            return Err("drag.to.id 与 toId 冲突".into());
        }
        a.to_id = Some(tid);
    }
    if let (Some(tx), Some(ty)) = (dest.x, dest.y) {
        if a.to_x.is_some_and(|old| old != tx) || a.to_y.is_some_and(|old| old != ty) {
            return Err("drag.to.x/y 与 toX/toY 冲突".into());
        }
        a.to_x = Some(tx);
        a.to_y = Some(ty);
    }
    Ok(())
}

pub(super) fn canonical_role_group(raw: &str) -> &'static str {
    let trimmed = raw.trim().to_lowercase();
    let compact: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
        .collect();
    match compact.as_str() {
        "button" | "btn" | "splitbutton" | "按钮" | "拆分按钮" => "button",
        "menuitem" | "menu" | "菜单项" | "菜单" => "menuitem",
        "edit" | "input" | "textbox" | "textfield" | "textarea" | "编辑" | "编辑框" | "输入框" => "edit",
        "checkbox" | "check" | "复选框" => "checkbox",
        "radiobutton" | "radio" | "单选按钮" => "radiobutton",
        "tabitem" | "tab" | "选项卡项目" | "选项卡" | "标签页" => "tabitem",
        "listitem" | "list" | "option" | "列表项目" | "列表项" | "列表" => "listitem",
        "treeitem" | "tree" | "树项目" | "树节点" | "树" => "treeitem",
        "dataitem" | "row" | "cell" | "数据项" | "行" | "单元格" => "dataitem",
        "combobox" | "select" | "dropdown" | "组合框" | "下拉框" => "combobox",
        "hyperlink" | "link" | "超链接" | "链接" => "hyperlink",
        "slider" | "滑块" => "slider",
        "text" | "label" | "文本" | "静态文本" => "text",
        "window" | "dialog" | "窗口" | "对话框" => "window",
        _ => "",
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn role_matches_selector(item_role: &str, wanted_role: &str) -> bool {
    let w = wanted_role.trim();
    if w.is_empty() {
        return true;
    }
    let il = item_role.trim().to_lowercase();
    if il.is_empty() { return false; }
    let wl = w.to_lowercase();
    if il.contains(&wl) || wl.contains(&il) {
        return true;
    }
    let g_item = canonical_role_group(item_role);
    let g_want = canonical_role_group(w);
    !g_item.is_empty() && g_item == g_want
}

/// Coalesces wheel ticks into smooth human flick chunks (`<= 3` notches per event, `<= 4` on long scrolls)
/// so a 15-notch scroll finishes in ~40ms instead of 120ms of single-notch `SendInput` spam.
pub(super) fn coalesce_scroll_chunks(delta: i32) -> Vec<i32> {
    if delta == 0 {
        return Vec::new();
    }
    let sign = delta.signum();
    let mut rem = delta.unsigned_abs() as i32;
    let mut chunks = Vec::new();
    while rem > 0 {
        let step = if rem > 9 { 4 } else { rem.min(3) };
        chunks.push(step * sign);
        rem -= step;
    }
    chunks
}

pub(super) fn validate(a: &Action, shot: Option<&Shot>) -> Result<()> {
    validate_in(a, shot, Space::Image)
}

pub(super) fn validate_in(orig: &Action, shot: Option<&Shot>, space: Space) -> Result<()> {
    let mut a = orig.clone();
    apply_drag_to_alias(&mut a)?;
    if !matches!(
        a.action.as_str(),
        "click"
            | "double_click"
            | "move"
            | "drag"
            | "type"
            | "press"
            | "scroll"
            | "dismiss"
            | "wait"
            | "wait_until"
            | "toggle"
            | "select"
    ) {
        return Err("未知剑来动作；可用：click/double_click/move/drag/type/press/scroll/dismiss/wait/wait_until/toggle/select，按键用press+key".into());
    }
    if let Some(ref tgt) = a.target {
        if !matches!(
            a.action.as_str(),
            "click" | "double_click" | "move" | "drag" | "type" | "scroll" | "toggle" | "select"
        ) {
            return Err("target仅用于click/double_click/move/drag/type/scroll/toggle/select".into());
        }
        if !tgt.has_criteria() {
            return Err("target 至少需要提供非空的 name、role 或 automationId".into());
        }
        if a.id.is_some() || a.x.is_some() || a.y.is_some() {
            return Err("target 与 id 或 x/y 不能同时提供".into());
        }
    }
    if a.button
        .as_deref()
        .is_some_and(|b| !matches!(b, "left" | "right" | "middle"))
        || a.axis
            .as_deref()
            .is_some_and(|v| !matches!(v, "vertical" | "horizontal"))
    {
        return Err("button仅允许left/right/middle；axis仅允许vertical/horizontal".into());
    }
    if a.mode
        .as_deref()
        .is_some_and(|m| !matches!(m, "auto" | "semantic" | "physical"))
    {
        return Err("mode仅允许auto/semantic/physical".into());
    }
    if a.mode.is_some()
        && !matches!(a.action.as_str(), "click" | "type" | "toggle" | "select" | "scroll")
    {
        return Err("mode仅用于click/type/toggle/select/scroll".into());
    }
    if a.glide.is_some()
        && !matches!(
            a.action.as_str(),
            "click" | "double_click" | "move" | "drag" | "type" | "dismiss" | "toggle" | "select"
        )
    {
        return Err("glide仅用于click/double_click/move/drag/type/dismiss/toggle/select".into());
    }
    if (a.clear.is_some() || a.submit.is_some()) && a.action != "type" {
        return Err("clear/submit仅用于type".into());
    }
    if (a.condition.is_some() || a.timeout_ms.is_some() || a.poll_ms.is_some()) && a.action != "wait_until" {
        return Err("condition/timeoutMs/pollMs仅用于wait_until".into());
    }
    if a.ms.unwrap_or(0) > 10000 {
        return Err(format!("ms={}，允许范围为 0–10000", a.ms.unwrap()));
    }
    if a.action == "wait_until" {
        let cond = a.condition.as_deref().ok_or("wait_until 缺少 condition")?;
        if !matches!(cond, "control_appear" | "control_disappear" | "window_title" | "screen_change") {
            return Err(format!("wait_until 无效 condition={cond}；允许 control_appear/control_disappear/window_title/screen_change"));
        }
        if matches!(cond, "control_appear" | "control_disappear" | "window_title")
            && a.text.as_deref().map(str::trim).is_none_or(str::is_empty)
        {
            return Err(format!("wait_until({cond}) 需要非空 text 匹配关键词"));
        }
        if let Some(t) = a.timeout_ms {
            if !(500..=60000).contains(&t) {
                return Err(format!("timeoutMs={t}，允许范围为 500–60000"));
            }
        }
        if let Some(p) = a.poll_ms {
            if !(100..=2000).contains(&p) {
                return Err(format!("pollMs={p}，允许范围为 100–2000"));
            }
        }
        return Ok(());
    }
    if matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    ) && a.target.is_none()
    {
        resolve_point(shot, space, a.x, a.y)?;
    }
    if matches!(a.action.as_str(), "type" | "dismiss") && (a.x.is_some() || a.y.is_some()) {
        resolve_point(shot, space, a.x, a.y)?;
    }
    if a.action == "drag" {
        resolve_point(shot, space, a.to_x, a.to_y)?;
    }
    if a.action == "press" {
        keys(a.key.as_deref().ok_or("press 缺少key")?)?;
    }
    if a.action == "type" {
        let text = a.text.as_deref().ok_or("type 缺少text")?;
        if text.chars().count() > 10000 || text.contains('\0') {
            return Err("文本过长或含NUL".into());
        }
    }
    if a.action == "scroll" && !(-100..=100).contains(&a.delta.ok_or("scroll 缺少delta")?) {
        return Err("滚动刻度必须在-100至100之间".into());
    }
    Ok(())
}

/// Resolve snapshot-bound `id`/`toId`/`to`, `scroll` default target, and `dismiss` outside point into concrete coordinates.
pub(super) fn resolve_actions(raw: &[Action], snap: &Snapshot, shot: &Shot, bg: bool) -> Result<Vec<Action>> {
    let find_ctrl = |index: usize, field: &str, cid: u32| -> Result<&ControlTarget> {
        let found = snap.controls.iter().find(|c| c.id == cid && c.image_id == shot.image_id)
            .or_else(|| (snap.shots.len() == 1).then(|| snap.controls.iter().find(|c| c.id == cid)).flatten());
        if let Some(ctrl) = found {
            return Ok(ctrl);
        }
        if let Some(other) = snap.controls.iter().find(|c| c.id == cid) {
            return Err(format!(
                "actions[{index}].控件 {field}={cid} 属于 {}，请传 imageId=\"{}\" 或改用当前图坐标",
                other.image_id, other.image_id
            ));
        }
        Err(format!("actions[{index}].控件编号 {field}={cid} 不在最新截图的控件清单中，请核对最新 elements 或直接传 x/y"))
    };
    let mut out = Vec::with_capacity(raw.len());
    for (index, orig) in raw.iter().enumerate() {
        let mut a = orig.clone();
        apply_drag_to_alias(&mut a).map_err(|e| format!("actions[{index}].{e}"))?;
        if a.target.is_some() && (a.id.is_some() || a.x.is_some() || a.y.is_some()) {
            return Err(format!("actions[{index}].target 与 id 或 x/y 不能同时提供"));
        }
        if let Some(cid) = a.id {
            if !matches!(
                a.action.as_str(),
                "click" | "double_click" | "move" | "drag" | "type" | "scroll" | "toggle" | "select"
            ) {
                return Err(format!("actions[{index}].id 仅用于 click/double_click/move/drag/type/scroll/toggle/select"));
            }
            let ctrl = find_ctrl(index, "id", cid)?;
            a.x = Some(ctrl.x);
            a.y = Some(ctrl.y);
            a.exact_screen = Some((ctrl.screen_x, ctrl.screen_y));
            a.target_pid = ctrl.target_pid;
            a.semantic_target = ctrl.semantic.clone();
        }
        if let Some(tid) = a.to_id {
            if a.action != "drag" {
                return Err(format!("actions[{index}].toId 仅用于 drag"));
            }
            let ctrl = find_ctrl(index, "toId", tid)?;
            a.to_x = Some(ctrl.x);
            a.to_y = Some(ctrl.y);
            a.exact_to_screen = Some((ctrl.screen_x, ctrl.screen_y));
            a.to_target_pid = ctrl.target_pid;
        }
        if a.action == "scroll" && a.x.is_none() && a.y.is_none() && a.target.is_none() {
            let (sx, sy) = snap.primary_scroll.as_ref()
                .filter(|(img, _, _)| img == &shot.image_id)
                .map(|(_, x, y)| (*x, *y))
                .unwrap_or(((shot.pixels.0 / 2) as i32, (shot.pixels.1 / 2) as i32));
            a.x = Some(sx);
            a.y = Some(sy);
            a.scroll_implicit_target = true;
        }
        #[cfg(not(windows))]
        if bg && matches!(a.action.as_str(), "toggle" | "select") {
            a.action = "click".into();
        }
        if a.action == "dismiss" {
            if a.x.is_none() && a.y.is_none() {
                if let Some((_, ox, oy)) = snap.overlay_outside.as_ref().filter(|(img, _, _)| img == &shot.image_id) {
                    a.x = Some(*ox);
                    a.y = Some(*oy);
                    a.dismiss_auto_outside = true;
                }
            }
            if bg {
                if a.x.is_some() && a.y.is_some() {
                    a.action = "click".into();
                } else {
                    a.action = "press".into();
                    a.key = Some("Escape".into());
                }
            }
        }
        out.push(a);
    }
    Ok(out)
}
pub(super) fn source_point(shot: &Shot, x: f64, y: f64) -> (f64, f64) {
    let r=shot.region.unwrap_or(Region{x:0,y:0,width:shot.source_pixels.0,height:shot.source_pixels.1});
    (r.x as f64+x as f64*r.width as f64/shot.pixels.0 as f64,
     r.y as f64+y as f64*r.height as f64/shot.pixels.1 as f64)
}
/// Symmetrically expands ultra-tiny `zoom` image-space crops (`width < 64` or `height < 48`) to at least
/// `64 × 48` image pixels around their center (clamped to `bounds`) so deliberate narrow strips like
/// `620 × 60` toolbars/address bars are never silently inflated 3×.
pub(super) fn pad_zoom_image_region(region: Region, bounds: (u32, u32)) -> Region {
    const MIN_TRIGGER_W: u32 = 64;
    const MIN_TRIGGER_H: u32 = 48;
    const PADDED_W: u32 = 64;
    const PADDED_H: u32 = 48;
    let (bw, bh) = bounds;
    if bw == 0 || bh == 0 || (region.width >= MIN_TRIGGER_W && region.height >= MIN_TRIGGER_H) {
        return region;
    }
    let target_w = if region.width < MIN_TRIGGER_W {
        region.width.max(PADDED_W).min(bw)
    } else {
        region.width.min(bw)
    };
    let target_h = if region.height < MIN_TRIGGER_H {
        region.height.max(PADDED_H).min(bh)
    } else {
        region.height.min(bh)
    };
    let cx2 = (region.x as u64) * 2 + (region.width as u64);
    let cy2 = (region.y as u64) * 2 + (region.height as u64);
    let x = ((cx2.saturating_sub(target_w as u64)) / 2)
        .min(bw.saturating_sub(target_w) as u64) as u32;
    let y = ((cy2.saturating_sub(target_h as u64)) / 2)
        .min(bh.saturating_sub(target_h) as u64) as u32;
    Region {
        x,
        y,
        width: target_w,
        height: target_h,
    }
}

pub(super) fn image_region(shot: &Shot, region: Region) -> Result<Region> {
    region.validate(shot.pixels)?;
    let (x,y)=source_point(shot,region.x as f64,region.y as f64);
    let (right,bottom)=source_point(shot,region.x.saturating_add(region.width) as f64,region.y.saturating_add(region.height) as f64);
    let (cx, cy) = (x.floor().max(0.0) as u32, y.floor().max(0.0) as u32);
    let crop=Region{x:cx,y:cy,width:(right.ceil().max(0.0) as u32).saturating_sub(cx),height:(bottom.ceil().max(0.0) as u32).saturating_sub(cy)};
    crop.validate(shot.source_pixels)?;
    Ok(crop)
}

pub(super) fn is_tab_or_window_open_shortcut(key: &str) -> bool {
    let norm: String = key
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        norm.as_str(),
        "ctrl+t"
            | "control+t"
            | "cmd+t"
            | "meta+t"
            | "ctrl+n"
            | "control+n"
            | "cmd+n"
            | "meta+n"
            | "ctrl+shift+n"
            | "control+shift+n"
            | "ctrl+shift+t"
            | "control+shift+t"
    )
}

/// Minimum guaranteed inter-step settle floor after `Ctrl+T` / `Ctrl+N` when immediately
/// followed by another step (such as `press("Ctrl+L")` or `type(...)`) without an explicit
/// `wait`, preventing Edge/Chrome's async New Tab Page renderer from racing Omnibox focus.
pub(super) fn min_step_settle_floor(actions: &[Action], index: usize) -> Duration {
    let cur = &actions[index];
    let Some(next) = actions.get(index + 1) else {
        return Duration::ZERO;
    };
    if matches!(next.action.as_str(), "wait" | "wait_until") {
        return Duration::ZERO;
    }
    if cur.action == "press" && cur.key.as_deref().is_some_and(is_tab_or_window_open_shortcut) {
        Duration::from_millis(110)
    } else {
        Duration::ZERO
    }
}

pub(super) fn action_delay(actions: &[Action], index: usize) -> Duration {
    let redundant = matches!(actions[index].action.as_str(), "wait" | "wait_until" | "move")
        || actions.get(index + 1).is_some_and(|a| matches!(a.action.as_str(), "wait" | "wait_until"));
    let reacts = index + 1 == actions.len()
        || matches!(actions[index].action.as_str(), "click" | "double_click" | "type" | "scroll" | "dismiss" | "toggle" | "select")
        || (actions[index].action == "press"
            && actions[index].key.as_deref().is_some_and(is_tab_or_window_open_shortcut));
    Duration::from_millis(if redundant { 0 } else if reacts { 65 } else { 25 })
}

/// Keeps a crisp reaction pause before post-action settle sampling so Sample 1 never fires at `t ≈ 0ms`.
pub(super) fn action_delay_for_batch(actions: &[Action], index: usize, will_settle_after: bool) -> Duration {
    if will_settle_after && index + 1 == actions.len() {
        if matches!(actions[index].action.as_str(), "wait" | "wait_until" | "move") {
            return Duration::ZERO;
        }
        if actions[index].action == "scroll" {
            return Duration::from_millis(SCROLL_INITIAL_SETTLE_WAIT_MS.min(45));
        }
        return Duration::from_millis(65);
    }
    action_delay(actions, index)
}

/// J5.1 + M1: Verified semantic actions (`SetValue`/`Toggle`/`SelectionItem`/`Scroll`/`ExpandCollapse`)
/// already read back their state mutation synchronously inside the target process, so they only need
/// a crisp `15ms` (mid-batch) / `25ms` (batch-end) beat instead of 130–150ms blind sleep.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn semantic_verified_delay(base: Duration, is_last: bool) -> Duration {
    if base.is_zero() {
        Duration::ZERO
    } else if is_last {
        base.min(Duration::from_millis(25))
    } else {
        base.min(Duration::from_millis(15))
    }
}

// 只概括已完成的输入；不回显调用方自己的 notes。
pub(super) fn executed_notice(actions: &[Action], completed: usize, _notes: Option<&str>) -> Option<String> {
    let done: Vec<String> = actions.iter().take(completed).flat_map(|a| {
        let mut items = Vec::with_capacity(2);
        if let Some(ref pre) = a.predismiss_note {
            items.push(pre.clone());
        }
        let step = (|| Some(match a.action.as_str() {
        "click" | "double_click" | "move" | "toggle" | "select" => {
            let x = a.x.or_else(|| a.exact_screen.map(|p| p.0))?;
            let y = a.y.or_else(|| a.exact_screen.map(|p| p.1))?;
            format!("{}({},{})", a.action, x, y)
        }
        "drag" => {
            let x = a.x.or_else(|| a.exact_screen.map(|p| p.0))?;
            let y = a.y.or_else(|| a.exact_screen.map(|p| p.1))?;
            let tx = a.to_x.or_else(|| a.exact_to_screen.map(|p| p.0))?;
            let ty = a.to_y.or_else(|| a.exact_to_screen.map(|p| p.1))?;
            format!("drag({},{}→{},{})", x, y, tx, ty)
        }
        "type" => {
            let n = a.text.as_deref()?.chars().count();
            let prefix = if a.clear == Some(true) { "clear+type" } else { "type" };
            let suffix = if a.submit == Some(true) { "+Enter" } else { "" };
            format!("{prefix}({n}字符{suffix})")
        }
        "press" => format!("press({})", a.key.as_deref()?),
        "scroll" => format!("scroll({},{})", a.axis.as_deref().unwrap_or("vertical"), a.delta?),
        "dismiss" => match (a.x.or_else(|| a.exact_screen.map(|p| p.0)), a.y.or_else(|| a.exact_screen.map(|p| p.1))) {
            (Some(x), Some(y)) => format!("dismiss({x},{y})"),
            _ if a.dismiss_noop => "dismiss(noop)".into(),
            _ => "dismiss(Escape)".into(),
        },
        "wait_until" => format!("wait_until({})", a.condition.as_deref().unwrap_or("?")),
        _ => return None,
    }))();
        if let Some(s) = step { items.push(s); }
        items
    }).collect();
    if done.is_empty() { return None; }
    Some(format!("本批已执行：{}。", done.join("、")))
}

pub(super) fn attach_action_receipts(actions: &[Action], completed: usize, result: &mut Value) {
    let receipts: Vec<_> = actions.iter().enumerate().filter_map(|(index, a)| {
        let input = a.target_input?;
        let preparation = a.preparation.unwrap_or("none");
        let is_failure = matches!(input, "not_dispatched" | "semantic_unconfirmed");
        let is_readback = a.evidence == Some("control_readback");
        // Omit routine dispatched clicks/invokes; the next screenshot already speaks for them.
        if !is_failure && !is_readback && preparation == "none" {
            return None;
        }
        let mut row = json!({"index":index,"action":a.action,"preparation":preparation,"targetInput":input});
        if is_failure {
            row["evidence"] = json!(a.evidence.unwrap_or("target_unresolved"));
            if let Some(detail) = a.detail.as_ref() {
                row["detail"] = json!(detail);
            }
        } else if is_readback {
            row["evidence"] = json!("control_readback");
        }
        Some(row)
    }).collect();
    if let Some(a) = actions.get(completed).filter(|a| a.target_input == Some("not_dispatched")) {
        let notice = format!("{}目标未派发：{}；后续步骤未执行。", a.predismiss_note.as_deref().unwrap_or(""), a.evidence.unwrap_or("target_unresolved"));
        let prev = result["executedNotice"].as_str().unwrap_or("");
        result["executedNotice"] = json!(format!("{prev}{notice}"));
    }
    // A wait inside a mixed batch used to vanish; keep every completed wait verbatim.
    let waits: Vec<Value> = actions.iter().take(completed).filter_map(|a| a.wait_report.clone()).collect();
    if !waits.is_empty() { result["waitUntil"] = json!(waits); }
    if !receipts.is_empty() { result["actionReceipts"] = json!(receipts); }
}

pub(super) fn record_semantic_input(a: &mut Action, method: &'static str, verified: bool) {
    a.target_input = Some(method);
    a.evidence = Some(if verified { "control_readback" } else { "activation_unverified" });
}

/// A blocked click keeps `inputAttempted` true only when the blur barrier really pressed the pointer.
pub(super) fn attempted_after_failed_step(previously_attempted: bool, a: &Action) -> bool {
    previously_attempted || (a.target_input == Some("not_dispatched") && a.predismiss_note.is_some())
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn block_click(a: &mut Action, reason: &'static str) -> String {
    a.target_input = Some("not_dispatched");
    a.evidence = Some(reason);
    if reason == "target_still_disabled" { "目标当前禁用，未点击".into() } else { format!("目标未点击：{reason}") }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn foreground_semantic_mode(action: &str, mode: &str, bg: bool) -> bool {
    // Foreground `click` and `type` are physical by default: a real press focuses and a real keyboard writes,
    // so a field that only commits on blur still sees genuine input. `semantic` opts back into UIA patterns;
    // toggles/selects/scroll carry real state readback and stay semantic.
    !bg
        && mode != "physical"
        && if matches!(action, "click" | "type") { mode == "semantic" } else { true }
}

pub(super) fn scroll_frame_index(actions: &[Action], index: usize, feedback: Option<&str>) -> Option<usize> {
    if matches!(feedback, Some("none" | "elements"))
        || actions.get(index + 1).is_some_and(|a| a.action == "wait")
    {
        return None;
    }
    let next_real = actions[index + 1..].iter().find(|a| a.action != "wait")?;
    if next_real.action == "scroll" {
        return None;
    }
    // Honour explicit waits before the intermediate frame, but label it with the originating scroll.
    actions[..=index].iter().rposition(|a| a.action != "wait").filter(|&i| actions[i].action == "scroll")
}
/// Desktop pixel -> SendInput VIRTUALDESK normalized value; ceil so floor(n*size/65536) lands on the pixel.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn virtual_desk_coordinate(p: i32, origin: i32, size: i32) -> i32 {
    if size <= 0 { return 0; }
    ((p as i64 - origin as i64) * 65536 + size as i64 - 1).div_euclid(size as i64).clamp(0, 65535) as i32
}
/// `input_event`: glide/drag path points must be real input (hover, drag thresholds, hooks, raw input).
pub(super) fn move_pointer(_enigo: &mut Enigo, x: i32, y: i32, input_event: bool) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
        if input_event {
            // J10.3: Use cached `EnumDisplayMonitors` physical virtual-screen union bounds instead of
            // primary-DPI-virtualized `GetSystemMetrics(SM_*VIRTUALSCREEN)` so mixed-DPI glides have 0 seam jump!
            let (vx, vy, vw, vh) = privilege::physical_virtual_screen_bounds();
            let mut input = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            input.Anonymous.mi = MOUSEINPUT {
                dx: virtual_desk_coordinate(x, vx, vw),
                dy: virtual_desk_coordinate(y, vy, vh),
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ..Default::default()
            };
            if SendInput(1, &input, size_of::<INPUT>() as i32) != 1 {
                return Err(err(std::io::Error::last_os_error()));
            }
        }
        // Exact landing in desktop coordinates (incl. negative monitors), immune to normalization rounding.
        crate::agent_glow::record_bot_cursor_pos(x, y);
        if SetCursorPos(x, y) == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        // Mixed-DPI multi-monitor transitions can misplace the cursor by monitor scale on the first call; nudge once.
        let mut landed = windows_sys::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut landed) != 0 {
            if (landed.x as i64 - x as i64).abs() > 1 || (landed.y as i64 - y as i64).abs() > 1 {
                let _ = SetCursorPos(x, y);
                let _ = GetCursorPos(&mut landed);
            }
            crate::agent_glow::record_bot_cursor_pos(landed.x, landed.y);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = input_event;
        _enigo.move_mouse(x, y, enigo::Coordinate::Abs).map_err(err)
    }
}
/// Wave B3 mixed-DPI endpoint landing: positions cursor synchronously via `SetCursorPos`
/// (with mixed-DPI nudge) and emits a zero-delta relative `MOUSEEVENTF_MOVE` hover pulse so
/// async `ABSOLUTE | VIRTUALDESK` quantization can NEVER overwrite the settled endpoint.
pub(super) fn finalize_pointer_landing(_enigo: &mut Enigo, x: i32, y: i32) -> Result<()> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
        crate::agent_glow::record_bot_cursor_pos(x, y);
        if SetCursorPos(x, y) == 0 {
            return Err(err(std::io::Error::last_os_error()));
        }
        let mut landed = windows_sys::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut landed) != 0 {
            if (landed.x as i64 - x as i64).abs() > 1 || (landed.y as i64 - y as i64).abs() > 1 {
                let _ = SetCursorPos(x, y);
                let _ = GetCursorPos(&mut landed);
            }
            crate::agent_glow::record_bot_cursor_pos(landed.x, landed.y);
        }
        let mut hover = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
        hover.Anonymous.mi = MOUSEINPUT {
            dx: 0,
            dy: 0,
            dwFlags: MOUSEEVENTF_MOVE,
            ..Default::default()
        };
        let _ = SendInput(1, &hover, size_of::<INPUT>() as i32);
        Ok(())
    }
    #[cfg(not(windows))]
    _enigo.move_mouse(x, y, enigo::Coordinate::Abs).map_err(err)
}

#[cfg(windows)]
struct HighResTimerGuard(bool);

#[cfg(windows)]
impl HighResTimerGuard {
    fn acquire() -> Self {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(uperiod: u32) -> u32;
        }
        Self(unsafe { timeBeginPeriod(1) == 0 })
    }
}

#[cfg(windows)]
impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        if self.0 {
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(uperiod: u32) -> u32;
            }
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

pub(super) const CLICK_HOVER_DWELL: Duration = Duration::from_millis(10);
pub(super) const CLICK_PRESS_HOLD_DWELL: Duration = Duration::from_millis(12);

pub(super) fn click_button(enigo: &mut Enigo, button: Button) -> Result<()> {
    click_button_checked(enigo, button, |_| Ok(()))
}

fn click_button_checked(enigo: &mut Enigo, button: Button, before_down: impl FnOnce(&mut Enigo) -> Result<()>) -> Result<()> {
    #[cfg(windows)]
    let _timer = HighResTimerGuard::acquire();
    // J7: Anthropomorphic click dwell — 10ms post-landing hover beat so Chromium/Electron/React
    // hit-testing settles before mousedown, plus 12ms press-hold before mouseup so custom
    // <Select>/popover triggers never drop 0ms synthetic down/up pairs.
    sleep_cancellable(CLICK_HOVER_DWELL)?;
    before_down(enigo)?;
    if let Err(error) = enigo.button(button, Direction::Press) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    // Always release once pressed, even if cancellation arrives mid-hold.
    std::thread::sleep(CLICK_PRESS_HOLD_DWELL);
    if let Err(error) = enigo.button(button, Direction::Release) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    if is_cancelled() {
        return Err(CANCELLED.into());
    }
    Ok(())
}

/// Immediate press/release without hover dwell (used for the second tap of `double_click`).
fn click_button_immediate(enigo: &mut Enigo, button: Button) -> Result<()> {
    #[cfg(windows)]
    let _timer = HighResTimerGuard::acquire();
    if let Err(error) = enigo.button(button, Direction::Press) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    std::thread::sleep(CLICK_PRESS_HOLD_DWELL);
    if let Err(error) = enigo.button(button, Direction::Release) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    if is_cancelled() {
        return Err(CANCELLED.into());
    }
    Ok(())
}

/// Anthropomorphic drag choreography (`J4.3, J4.4`):
/// 1) ~35ms hover dwell before `Button::Press` so source item hit-testing settles;
/// 2) ~20ms grab beat + deliberate 6px drag-threshold initiation step (`SM_CXDRAG`/`SM_CYDRAG`);
/// 3) Smooth trajectory + `finalize_pointer_landing` on BOTH `glide: true` and `glide: false` (`J4.4`);
/// 4) ~45ms OLE `DragEnter` / `DragOver` destination dwell before `Button::Release`;
/// 5) Safe mid-drag abort (`J4.3`): if cancelled or `user_intervened` while button is held, sends
///    `VK_ESCAPE` + 15ms pause BEFORE `Button::Release` so dragged files never drop onto random folders!
pub(super) fn perform_human_drag(
    enigo: &mut Enigo,
    button: Button,
    from: (i32, i32),
    to: (i32, i32),
    use_glide: bool,
) -> Result<()> {
    #[cfg(windows)]
    let _timer = HighResTimerGuard::acquire();
    sleep_cancellable(Duration::from_millis(35))?;
    check_user_intervened()?;
    if let Err(error) = enigo.button(button, Direction::Press) {
        let _ = enigo.button(button, Direction::Release);
        return Err(err(error));
    }
    let drag_body = (|| -> Result<()> {
        sleep_cancellable(Duration::from_millis(20))?;
        check_user_intervened()?;
        let dx = to.0 as f64 - from.0 as f64;
        let dy = to.1 as f64 - from.1 as f64;
        let dist = dx.hypot(dy);
        let mut cur = from;
        if dist > 8.0 {
            let step = (6.0 / dist).min(0.35);
            let ix = (from.0 as f64 + dx * step).round() as i32;
            let iy = (from.1 as f64 + dy * step).round() as i32;
            move_pointer(enigo, ix, iy, true)?;
            cur = (ix, iy);
            sleep_cancellable(Duration::from_millis(12))?;
            check_user_intervened()?;
        }
        if use_glide {
            glide_with_mode(enigo, cur, to, false, true)?;
        } else {
            for i in 1..=14 {
                if is_cancelled() {
                    return Err(CANCELLED.into());
                }
                check_user_intervened()?;
                let u = i as f64 / 14.0;
                let s = u * u * (3.0 - 2.0 * u);
                move_pointer(
                    enigo,
                    (cur.0 as f64 + (to.0 as f64 - cur.0 as f64) * s).round() as i32,
                    (cur.1 as f64 + (to.1 as f64 - cur.1 as f64) * s).round() as i32,
                    true,
                )?;
                std::thread::sleep(Duration::from_millis(10));
            }
            // J4.4: Always finalize mixed-DPI landing on `glide: false` drags too!
            finalize_pointer_landing(enigo, to.0, to.1)?;
        }
        // OLE IDropTarget::DragEnter / DragOver + HTML5 dragover settle before releasing button!
        sleep_cancellable(Duration::from_millis(45))?;
        check_user_intervened()?;
        finalize_pointer_landing(enigo, to.0, to.1)?;
        Ok(())
    })();

    match drag_body {
        Ok(()) => enigo.button(button, Direction::Release).map_err(err),
        Err(abort_err) => {
            // J4.3: Abort active OLE/shell drag via Escape BEFORE releasing mouse button!
            let _ = enigo.key(Key::Escape, Direction::Click);
            std::thread::sleep(Duration::from_millis(15));
            let _ = enigo.button(button, Direction::Release);
            Err(abort_err)
        }
    }
}

pub(super) fn scroll_wheel_coalesced(enigo: &mut Enigo, delta: i32, axis: Axis) -> Result<()> {
    #[cfg(windows)]
    let _timer = HighResTimerGuard::acquire();
    let chunks = coalesce_scroll_chunks(delta);
    for (idx, chunk) in chunks.into_iter().enumerate() {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        check_user_intervened()?;
        if idx > 0 {
            std::thread::sleep(Duration::from_millis(12));
        }
        enigo.scroll(chunk, axis).map_err(err)?;
    }
    Ok(())
}

/// Human-like Fitts's Law pointer duration (55..=210ms); intermediate batch steps use a smooth
/// adaptive short glide (45..=110ms) so cross-screen motion stays crisp without stalling batches.
pub(super) fn glide_ms(from: (i32, i32), to: (i32, i32)) -> f64 {
    let d = (to.0 as f64 - from.0 as f64).hypot(to.1 as f64 - from.1 as f64);
    if d < 1.0 {
        return 55.0;
    }
    (60.0 + 30.0 * (1.0 + d / 28.0).log2()).clamp(55.0, 210.0)
}

/// Maximum lateral Bezier control-point offset in physical pixels so cross-screen glides
/// stay natural and crisp instead of bowing wildly across unrelated UI on HiDPI/4K monitors.
pub(super) const MAX_GLIDE_ARC_PX: f64 = 20.0;

pub(super) fn glide_ms_adaptive(from: (i32, i32), to: (i32, i32), short_batch_step: bool) -> f64 {
    if short_batch_step {
        let d = (to.0 as f64 - from.0 as f64).hypot(to.1 as f64 - from.1 as f64);
        (45.0 + 14.0 * (1.0 + d / 120.0).log2()).clamp(45.0, 110.0)
    } else {
        glide_ms(from, to)
    }
}
/// Flash-Hogan asymmetric minimum-jerk + pixel-capped asymmetric cubic Bezier curve.
pub(super) fn glide_at(from: (i32, i32), to: (i32, i32), bend: f64, t: f64) -> (i32, i32) {
    let u = t.clamp(0.0, 1.0);
    if u <= 0.0 { return from; }
    if u >= 1.0 { return to; }
    let (fx, fy, dx, dy) = (from.0 as f64, from.1 as f64, to.0 as f64 - from.0 as f64, to.1 as f64 - from.1 as f64);
    let dist = dx.hypot(dy);
    if dist < 1e-6 { return to; }
    // Unit perpendicular vector with lateral control points strictly capped to `±MAX_GLIDE_ARC_PX`.
    let (nx, ny) = (-dy / dist, dx / dist);
    let lat1 = (dist * bend * 1.12).clamp(-MAX_GLIDE_ARC_PX, MAX_GLIDE_ARC_PX);
    let lat2 = (dist * bend * 0.42).clamp(-MAX_GLIDE_ARC_PX * 0.5, MAX_GLIDE_ARC_PX * 0.5);
    // Asymmetric Flash-Hogan minimum-jerk: brisk launch, smooth precision landing.
    let w = u.powf(0.86);
    let s = w * w * w * (10.0 - 15.0 * w + 6.0 * w * w);
    let r = 1.0 - s;
    // Asymmetric cubic Bezier control points (subtle early arc, straight precision landing).
    let (c1x, c1y) = (fx + dx * 0.30 + nx * lat1, fy + dy * 0.30 + ny * lat1);
    let (c2x, c2y) = (fx + dx * 0.74 + nx * lat2, fy + dy * 0.74 + ny * lat2);
    let x = r * r * r * fx + 3.0 * r * r * s * c1x + 3.0 * r * s * s * c2x + s * s * s * to.0 as f64;
    let y = r * r * r * fy + 3.0 * r * r * s * c1y + 3.0 * r * s * s * c2y + s * s * s * to.1 as f64;
    (x.round() as i32, y.round() as i32)
}

pub(super) fn glide(enigo: &mut Enigo, from: (i32, i32), to: (i32, i32), short_batch_step: bool) -> Result<()> {
    glide_with_mode(enigo, from, to, short_batch_step, false)
}

fn glide_with_mode(
    enigo: &mut Enigo,
    from: (i32, i32),
    to: (i32, i32),
    short_batch_step: bool,
    raw_input_event: bool,
) -> Result<()> {
    use rand_core::{OsRng, RngCore};
    #[cfg(windows)]
    let _timer = HighResTimerGuard::acquire();
    check_user_intervened()?;
    let dx = to.0 as f64 - from.0 as f64;
    let dy = to.1 as f64 - from.1 as f64;
    let dist = dx.hypot(dy);
    if dist < 2.0 {
        return finalize_pointer_landing(enigo, to.0, to.1);
    }
    let rand01 = || OsRng.next_u32() as f64 / u32::MAX as f64;
    let sign = if rand01() < 0.5 { -1.0 } else { 1.0 };
    let scale = (dist / 120.0).clamp(0.35, 1.0);
    let bend = sign * (0.015 + rand01() * 0.030) * scale;
    let total_ms = glide_ms_adaptive(from, to, short_batch_step);
    let started = Instant::now();
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        // Wave A2: 8ms physical human input graceful yield!
        check_user_intervened()?;
        let t = (started.elapsed().as_secs_f64() * 1000.0 / total_ms).min(1.0);
        if t >= 1.0 { break; }
        let (x, y) = glide_at(from, to, bend, t);
        if raw_input_event {
            move_pointer(enigo, x, y, true)?;
        } else {
            // Synchronous `SetCursorPos` + relative `(0,0)` hover pulse avoids mixed-DPI
            // `SendInput(ABSOLUTE|VIRTUALDESK)` vs `SetCursorPos` per-frame ping-pong.
            finalize_pointer_landing(enigo, x, y)?;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    check_user_intervened()?;
    // Wave B3: synchronous mixed-DPI endpoint landing + zero-delta hover pulse.
    finalize_pointer_landing(enigo, to.0, to.1)?;
    if dist > 40.0 && !short_batch_step {
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

/// Returns `true` when `cursor` already sits comfortably inside `bounds` (away from borders
/// and top titlebar/tab chrome), so coordinate-less `scroll` can scroll in place without jumping.
pub(super) fn should_scroll_in_place(cursor: (i32, i32), bounds: (i32, i32, i32, i32)) -> bool {
    let (l, t, w, h) = bounds;
    if w <= 32 || h <= 64 {
        return false;
    }
    let mx = (w / 10).clamp(16, 48);
    let top_inset = if h >= 240 { (h / 8).clamp(48, 120) } else { (h / 6).clamp(16, 48) };
    let bottom_inset = (h / 10).clamp(16, 48);
    let (x, y) = (cursor.0 as i64, cursor.1 as i64);
    let min_x = l as i64 + mx as i64;
    let max_x = l as i64 + w as i64 - mx as i64;
    let min_y = t as i64 + top_inset as i64;
    let max_y = t as i64 + h as i64 - bottom_inset as i64;
    min_x < max_x && min_y < max_y && x >= min_x && x < max_x && y >= min_y && y < max_y
}

pub(super) fn send_keys(enigo: &mut Enigo, raw: &str) -> Result<()> {
    #[cfg(windows)]
    let _ime_guard = {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        for attempt in 0..8 {
            let held = [0x11, 0x10, 0x12, 0x5B, 0x5C]
                .iter()
                .any(|key| unsafe { GetAsyncKeyState(*key) } < 0);
            if !held {
                break;
            }
            if is_cancelled() {
                return Err(CANCELLED.into());
            }
            if attempt == 7 {
                return Err("Ctrl/Shift/Alt/Win仍被按下，请松开后再发送按键".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Wave B3: Temporarily switch Chinese IME to English alphanumeric mode so shortcuts/hotkeys
        // are never swallowed or converted into IME composition candidates.
        privilege::ImeEnglishGuard::acquire()
    };
    let ks = keys(raw)?;
    let pressed = ks.iter().try_for_each(|k| enigo.key(*k, Direction::Press).map_err(err));
    let mut release_error = None;
    for k in ks.iter().rev() {
        if let Err(e) = enigo.key(*k, Direction::Release) {
            release_error = Some(err(e));
        }
    }
    pressed?;
    if let Some(e) = release_error {
        return Err(e);
    }
    Ok(())
}

// Bind the click to the actual top-level window. A different window in the
// same process (e.g. another conversation) is not a safe keyboard target.
#[cfg(windows)]
fn wait_for_focus_ready(
    expected: (u32, u32),
    max_wait: Duration,
    mut current: impl FnMut() -> Result<Option<(u32, u32)>>,
) -> Result<()> {
    let deadline = Instant::now() + max_wait;
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        if current()? == Some(expected) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("目标窗口未获得焦点，未输入。请重新观察窗口和输入位置".into());
        }
        sleep_cancellable(Duration::from_millis(10))?;
    }
}

#[cfg(all(test, windows))]
#[test]
fn typing_requires_the_clicked_window_even_within_one_process() {
    let target = (11, 7);
    for other in [None, Some((12, 7)), Some((11, 8))] {
        assert!(wait_for_focus_ready(target, Duration::ZERO, || Ok(other)).is_err());
    }
    assert!(wait_for_focus_ready(target, Duration::ZERO, || Ok(Some(target))).is_ok());
}

fn click_for_typing(enigo: &mut Enigo, _point: (i32, i32)) -> Result<Option<(u32, u32)>> {
    #[cfg(windows)]
    let clicked = privilege::top_window_at_point(_point.0, _point.1)
        .ok_or("无法确认输入位置的窗口，未点击")?;
    click_button_checked(enigo, Button::Left, |_| {
        check_user_intervened()?;
        #[cfg(windows)]
        if privilege::top_window_at_point(_point.0, _point.1) != Some(clicked) {
            return Err("输入位置的窗口已改变，未点击".into());
        }
        Ok(())
    })?;
    sleep_cancellable(Duration::from_millis(15))?;
    #[cfg(windows)]
    {
        wait_for_focus_ready(clicked, Duration::from_millis(40), foreground)?;
        Ok(Some(clicked))
    }
    #[cfg(not(windows))]
    foreground()
}

// A wait between type and Enter does not release the original editor binding.
// Any other intervening action can intentionally change the target.
#[cfg(windows)]
pub(super) fn editor_before_enter<'a>(previous: &'a [Action], next: &Action) -> Option<&'a Action> {
    if next.action != "press" || !keys(next.key.as_deref()?).ok()?.contains(&Key::Return) {
        return None;
    }
    previous.iter().rev()
        .find(|a| !matches!(a.action.as_str(), "wait" | "wait_until"))
        .filter(|a| a.action == "type" && a.submit != Some(true))
}

#[cfg(windows)]
pub(super) fn verify_editor_before_enter(a: &Action) -> Result<()> {
    if let Some(meta) = a.semantic_target.as_ref().filter(|m| !m.runtime_id.is_empty()) {
        if let Some(f) = uia::focused_element() {
            if (!f.runtime_id.is_empty() && f.runtime_id != meta.runtime_id)
                || input_readback(a, &f) == Some(false)
            {
                return Err("输入值或焦点与目标不符，未按回车。请核对当前内容，勿重复输入".into());
            }
        }
    }
    Ok(())
}

fn type_at_focus(
    enigo: &mut Enigo,
    a: &Action,
    _expected: Option<(u32, u32)>,
    #[cfg(windows)] batch: &mut text_input::BatchClipboard,
) -> Result<()> {
    let text = a.text.as_deref().unwrap_or_default();
    #[cfg(windows)]
    let target = text_input::focus(_expected)?;
    if a.clear == Some(true) {
        send_keys(enigo, if cfg!(target_os = "macos") { "Meta+A" } else { "Ctrl+A" })?;
        sleep_cancellable(Duration::from_millis(12))?;
        if text.is_empty() {
            #[cfg(windows)]
            text_input::verify_focus(_expected, target)?;
            send_keys(enigo, "Backspace")?;
            sleep_cancellable(Duration::from_millis(12))?;
        }
    }
    #[cfg(windows)]
    batch.paste(enigo, text, _expected, target)?;
    #[cfg(target_os = "macos")]
    background::mac_paste_text(enigo, text)?;
    #[cfg(not(any(windows, target_os = "macos")))]
    enigo.text(text).map_err(err)?;
    if a.submit == Some(true) {
        #[cfg(windows)]
        {
            batch.wait_grace()?;
            batch.clear_focus_guard();
        }
        sleep_cancellable(Duration::from_millis(25))?;
        #[cfg(windows)]
        {
            verify_editor_before_enter(a)?;
            text_input::verify_focus(_expected, target)
                .map_err(|e| format!("可能已输入，未按回车，请核验，勿重放：{e}"))?;
        }
        send_keys(enigo, "Enter")?;
    }
    Ok(())
}

/// Scores a UIA `Item` against a live `TargetSelector` (`None` when rejected, higher score = better match).
#[cfg(windows)]
pub(super) fn match_uia_item_score(item: &uia::Item, sel: &TargetSelector) -> Option<u32> {
    let mut score = 10u32;
    if let Some(aid) = sel.automation_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !item.automation_id.eq_ignore_ascii_case(aid) {
            return None;
        }
        score += 120;
    }
    if let Some(role) = sel.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !role_matches_selector(&item.role, role) {
            return None;
        }
        score += 40;
    }
    if let Some(name) = sel.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let item_name = item.name.trim();
        let in_low = item_name.to_lowercase();
        let want_low = name.to_lowercase();
        let raw_want = uia::strip_contextual_in_suffix(name);
        let has_ctx_suffix = raw_want != name;
        if in_low == want_low {
            score += 100;
        } else if has_ctx_suffix && !raw_want.is_empty() && in_low == raw_want.to_lowercase() {
            // Fallback (`+30 < +100`) when `(in: ...)` came from an OCR-only chip so live UIA
            // only carries the raw `close`/`clear` label; UIA-contextualized matches (`+100`) always
            // win, while mismatched `(in: Other)` controls (`in_low != raw_want`) still return `None`!
            score += 30;
        } else if sel.exact == Some(true) {
            return None;
        } else if in_low.starts_with(&want_low) {
            score += 70;
        } else if in_low.contains(&want_low) {
            score += 45;
        } else {
            return None;
        }
    }
    if item.in_overlay {
        score += 25;
    }
    Some(score)
}

/// Don't let UIA traversal order decide which same-name control receives input.
#[cfg(any(windows, test))]
pub(super) fn unique_best_target<T>(candidates: impl Iterator<Item = (u32, T)>) -> Result<Option<T>> {
    let mut best = None;
    let mut score = 0;
    let mut count = 0;
    for (s, item) in candidates {
        if best.is_none() || s > score {
            score = s;
            best = Some(item);
            count = 1;
        } else if s == score {
            count += 1;
        }
    }
    if count > 1 {
        return Err(format!("有 {count} 个同等匹配的控件，未执行此步。请根据最新视图的上下文选择编号，或指定唯一 automationId；必要时用 zoom 核对"));
    }
    Ok(best)
}

/// R3 M3: Resolves `a.target` (`{ name, role?, automationId?, exact? }`) live against the current
/// target window (event-driven wakeup with bounded polling for newly opened menus/dialogs).
#[cfg(windows)]
pub(super) fn resolve_live_target(
    a: &mut Action,
    shot: Option<&Shot>,
    bound_hwnd: Option<u32>,
    bg: bool,
) -> Result<()> {
    let Some(sel) = a.target.clone() else {
        return Ok(());
    };
    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut saw_disabled = false;
    let initial_foreground = if bg { None } else { real_foreground()? };
    let filter_hint = sel
        .automation_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            sel.name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && uia::strip_contextual_in_suffix(s) == *s)
        });

    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        if !bg {
            check_user_intervened()?;
        }
        let mut candidates: Vec<u32> = Vec::with_capacity(2);
        if bg {
            if let Some(h) = bound_hwnd {
                candidates.push(h);
            }
        } else {
            if let Some((fg_h, fg_p)) = real_foreground()? {
                if let Some((old_h, old_p)) = initial_foreground {
                    if !privilege::is_same_window_or_owned_modal(old_h, old_p, fg_h, fg_p) {
                        return Err("定位期间前台窗口已改变，已停止本步。请核对新窗口，勿重放已完成动作".into());
                    }
                }
                if fg_p != 0 && fg_p != std::process::id() {
                    candidates.push(fg_h);
                }
            }
            if let Some(h) = bound_hwnd.filter(|h| !candidates.contains(h)) {
                candidates.push(h);
            }
        }

        let epoch = reactive_bus::begin_action_epoch(candidates.first().copied());
        uia::invalidate_cache();
        for hwnd in &candidates {
            if Instant::now() >= deadline { break; }
            if let Ok(rep) = uia::start_fast(*hwnd, DEFAULT_FAST_UIA_MAX_ITEMS, filter_hint).and_then(|p| p.wait_before(Some(deadline))) {
                let best = unique_best_target(rep
                    .items
                    .iter()
                    .filter_map(|it| match_uia_item_score(it, &sel).map(|sc| (sc, it))))?;
                if let Some(item) = best {
                    if item.disabled && matches!(a.action.as_str(), "click" | "double_click" | "type" | "toggle" | "select") {
                        saw_disabled = true;
                        break;
                    }
                    if !bg && real_foreground()?.map(|(h, _)| h) != candidates.first().copied() {
                        break;
                    }
                    let scx = item.rect.0 + item.rect.2 / 2;
                    let scy = item.rect.1 + item.rect.3 / 2;
                    let owner_h = if item.owner_hwnd != 0 {
                        item.owner_hwnd
                    } else {
                        *hwnd
                    };
                    let owner_p = if item.owner_pid != 0 {
                        Some(item.owner_pid)
                    } else {
                        privilege::window_info_fast(owner_h).map(|w| w.pid)
                    };
                    a.exact_screen = Some((scx, scy));
                    a.target_pid = owner_p;
                    a.semantic_target = Some(SemanticMeta {
                        hwnd: owner_h,
                        runtime_id: item.runtime_id.clone(),
                        role: item.role.clone(),
                        name: item.name.clone(),
                        automation_id: item.automation_id.clone(),
                        patterns: item.patterns,
                        in_overlay: item.in_overlay,
                        disabled: item.disabled,
                        checked: item.checked,
                        sort: item.sort,
                        is_plain_button: item.is_plain_button,
                    });
                    if let Some(sh) = shot {
                        if let Some((ix, iy)) = map_screen_pt_to_shot(sh, (scx, scy)) {
                            a.x = Some(ix);
                            a.y = Some(iy);
                        }
                    } else {
                        a.x = Some(scx);
                        a.y = Some(scy);
                    }
                    return Ok(());
                }
            }
        }

        let now = Instant::now();
        if now >= deadline {
            if saw_disabled {
                return Err("匹配控件尚未确认可用，未派发本步。请核对必填项和最新控件状态".into());
            }
            // Foreground-only OCR fallback on the last attempt when looking up a plain text label on a canvas app!
            if !bg
                && sel.role.is_none()
                && sel.automation_id.is_none()
                && sel.name.as_deref().is_some_and(|s| !s.trim().is_empty())
            {
                let want = sel.name.as_deref().unwrap().trim().to_lowercase();
                if let Some(&hwnd) = candidates.first() {
                    if let (Some(info), Ok(grab)) = (
                        privilege::window_info_fast(hwnd),
                        wgc::capture_window_meta(hwnd, false),
                    ) {
                        let ocr_items = ocr::recognize_controls_owned(
                            (*grab.image).clone(),
                            40,
                            ocr::DEFAULT_OCR_TIMEOUT,
                        );
                        if let Some(hit) = unique_best_target(ocr_items.iter().filter_map(|it| {
                            let t = it.text.trim().to_lowercase();
                            if t == want { Some((2, it)) }
                            else if sel.exact != Some(true) && t.contains(&want) { Some((1, it)) }
                            else { None }
                        }))? {
                            let scx = info.rect.0 + (hit.rect[0] + hit.rect[2] / 2) as i32;
                            let scy = info.rect.1 + (hit.rect[1] + hit.rect[3] / 2) as i32;
                            a.exact_screen = Some((scx, scy));
                            a.target_pid = Some(info.pid);
                            if let Some(sh) = shot {
                                if let Some((ix, iy)) = map_screen_pt_to_shot(sh, (scx, scy)) {
                                    a.x = Some(ix);
                                    a.y = Some(iy);
                                }
                            } else {
                                a.x = Some(scx);
                                a.y = Some(scy);
                            }
                            return Ok(());
                        }
                    }
                }
            }
            return Err(format!(
                "未能在 1200ms 内定位到目标控件 target={:?}；请先观察确认弹层/对话框已打开",
                sel
            ));
        }
        let cap = Duration::from_millis(90).min(deadline.saturating_duration_since(now));
        reactive_bus::wait_causal_quiet_with_min_floor(
            epoch, Duration::from_millis(20), cap, Duration::from_millis(12), cap,
        )?;
    }
}

/// Wave B1: attempts UIA Semantic Direct Action for standard Windows controls before falling back
/// to physical mouse/keyboard input. Returns:
/// - `Ok(Some((method, detail, verified)))`: action applied via UIA pattern (0 mouse movement, 0 clipboard touch)
/// - `Ok(None)`: not applicable or fell back cleanly under `mode="auto"`
/// - `Err(msg)`: explicit failure under `mode="semantic"`
#[cfg(windows)]
pub(super) fn try_semantic_action(a: &Action) -> Result<Option<(&'static str, String, bool)>> {
    let mode = a.mode.as_deref().unwrap_or("auto");
    if !foreground_semantic_mode(&a.action, mode, background::active()) {
        return Ok(None);
    }
    let Some(meta) = a.semantic_target.as_ref() else {
        if mode == "semantic" {
            return Err("mode=semantic 需要绑定带 UIA 节点的控件编号 id 或 target".into());
        }
        return Ok(None);
    };
    let Some((sx, sy)) = a.exact_screen else {
        return Ok(None);
    };
    let op = match a.action.as_str() {
        "click" if a.button.as_deref().unwrap_or("left") == "left" => uia::SemanticOp::Click,
        "toggle" => uia::SemanticOp::Toggle,
        "select" => uia::SemanticOp::Select,
        "type" if a.submit != Some(true) => uia::SemanticOp::SetValue {
            text: a.text.clone().unwrap_or_default(),
            clear: a.clear == Some(true),
        },
        "scroll" => uia::SemanticOp::Scroll {
            delta: a.delta.unwrap_or(0),
            horizontal: a.axis.as_deref() == Some("horizontal"),
        },
        _ => {
            if mode == "semantic" {
                return Err(format!("动作 {}（或带 submit/right-click）不支持纯语义直调，请改用 mode=auto 或 physical", a.action));
            }
            return Ok(None);
        }
    };
    let target = uia::SemanticTarget {
        hwnd: meta.hwnd,
        pid: a.target_pid,
        runtime_id: meta.runtime_id.clone(),
        name: meta.name.clone(),
        automation_id: meta.automation_id.clone(),
        screen_pt: (sx, sy),
        patterns: meta.patterns,
        allow_point_probe: true,
    };
    match uia::perform_semantic_action(target, op) {
        uia::SemanticOutcome::Applied {
            method,
            detail,
            verified,
        } => Ok(Some((method, detail, verified))),
        uia::SemanticOutcome::Fallback(reason) => {
            if reason == CANCELLED {
                Err(CANCELLED.into())
            } else if should_fallback_semantic_to_physical(&a.action, mode, &reason) {
                Ok(None)
            } else {
                Err(format!("UIA 语义动作未确认；未重放物理输入：{reason}"))
            }
        }
    }
}

/// Returns `true` when an unconfirmed `mode="auto"` semantic action may safely fall back to
/// physical input. Never replays physical input after an in-flight UIA worker timeout or channel
/// disconnect on non-idempotent `toggle`/`click` (the hung COM call may still commit late!).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn should_fallback_semantic_to_physical(action: &str, mode: &str, reason: &str) -> bool {
    if mode == "semantic" || reason == CANCELLED {
        return false;
    }
    if matches!(action, "toggle" | "click")
        && !reason.contains("排程超时")
        && (reason.contains("超时") || reason.contains("通道断开"))
    {
        return false;
    }
    true
}

#[cfg(windows)]
pub(super) enum WinBgStepError {
    RequiresForeground {
        reason: &'static str,
        detail: String,
        hint: &'static str,
    },
    Fatal(String),
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn format_requires_foreground_result(
    reason: &str,
    detail: &str,
    hint: &str,
    window_id: Option<u32>,
    completed: usize,
    snapshot_id: Option<&str>,
) -> Value {
    let mut out = json!({
        "ok": false,
        "status": "requires_foreground",
        "requiresForeground": true,
        "reason": reason,
        "detail": detail,
        "hint": hint,
        "background": true,
        "windowId": window_id,
        "completedActions": completed,
        "inputAttempted": completed > 0,
    });
    if completed == 0 {
        if let Some(sid) = snapshot_id {
            out["snapshotId"] = json!(sid);
            out["snapshotPreserved"] = json!(true);
        }
    }
    out
}

/// R3 M4 (`WinBgEngine` — Windows 全后台无感):
/// Executes one action strictly via UIA Semantic Direct Action against `target_hwnd`.
/// STRICT INVARIANT: 0 `SetForegroundWindow`, 0 `INPUT_LEASE`, 0 `SendInput`/cursor move, 0 clipboard touch!
#[cfg(windows)]
pub(super) fn execute_win_bg_action(
    a: &mut Action,
    target_hwnd: u32,
    shot: &Shot,
    snap: &Snapshot,
) -> std::result::Result<Option<(&'static str, String, bool)>, WinBgStepError> {
    if is_cancelled() {
        return Err(WinBgStepError::Fatal(CANCELLED.into()));
    }
    if a.action == "wait" {
        sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250)))
            .map_err(WinBgStepError::Fatal)?;
        return Ok(None);
    }
    if a.action == "wait_until" {
        let base_raw = snap
            .raw_resize_cache
            .iter()
            .find(|c| c.stream == shot.image_id)
            .map(|c| &c.raw);
        a.wait_report = Some(execute_wait_until(a, Some(shot), base_raw, Some(target_hwnd))
            .map_err(WinBgStepError::Fatal)?);
        return Ok(None);
    }
    if a.mode.as_deref() == Some("physical") {
        block_click(a, "physical_input_requested");
        return Err(WinBgStepError::RequiresForeground { reason: "physical_input_requested", detail: "后台未派发物理输入".into(), hint: "真实指针需要前台。" });
    }
    privilege::check_window_writable(target_hwnd).map_err(WinBgStepError::Fatal)?;
    let Some(info) = privilege::window_info_fast(target_hwnd) else {
        wgc::evict_window(target_hwnd);
        return Err(WinBgStepError::Fatal(closed_window_error(Some(target_hwnd))));
    };
    if info.minimized {
        return Err(WinBgStepError::Fatal(
            "后台目标窗口已最小化，请先恢复窗口后再后台操作".into(),
        ));
    }
    if a.target.is_some() {
        resolve_live_target(a, Some(shot), Some(target_hwnd), true)
            .map_err(WinBgStepError::Fatal)?;
    }

    let op = match a.action.as_str() {
        "click" if a.button.as_deref().unwrap_or("left") == "left" => uia::SemanticOp::Click,
        "toggle" => uia::SemanticOp::Toggle,
        "select" => uia::SemanticOp::Select,
        "type" if a.submit != Some(true) => uia::SemanticOp::SetValue {
            text: a.text.clone().unwrap_or_default(),
            clear: a.clear == Some(true),
        },
        "scroll" => uia::SemanticOp::Scroll {
            delta: a.delta.unwrap_or(0),
            horizontal: a.axis.as_deref() == Some("horizontal"),
        },
        _ => {
            return Err(WinBgStepError::RequiresForeground {
                reason: "control_lacks_semantic_pattern",
                detail: format!(
                    "动作 {}（含拖拽/物理按键/回车提交/右键双击）需要真实键鼠焦点，Windows 后台无感模式拒绝触碰物理键鼠",
                    a.action
                ),
                hint: "Windows 后台无感模式严格零光标、零切窗、零剪贴板；需执行拖拽、物理按键或回车提交时，请改用 background=false 前台模式。",
            });
        }
    };

    let (sx, sy) = a
        .exact_screen
        .map(Ok)
        .unwrap_or_else(|| point(shot, a.x, a.y))
        .map_err(WinBgStepError::Fatal)?;
    if matches!(
        a.action.as_str(),
        "click" | "toggle" | "select" | "scroll" | "type"
    ) {
        maybe_mark_direct_browser_engagement_at_point(&snap.owner, Some(target_hwnd), sx, sy);
    }

    let (target, search_by_coord_if_unbound) = if let Some(ref meta) = a.semantic_target {
        (
            uia::SemanticTarget {
                hwnd: meta.hwnd,
                pid: a.target_pid.or(Some(info.pid)),
                runtime_id: meta.runtime_id.clone(),
                name: meta.name.clone(),
                automation_id: meta.automation_id.clone(),
                screen_pt: (sx, sy),
                patterns: meta.patterns,
                allow_point_probe: false,
            },
            false,
        )
    } else {
        (
            uia::SemanticTarget {
                hwnd: target_hwnd,
                pid: Some(info.pid),
                runtime_id: Vec::new(),
                name: String::new(),
                automation_id: String::new(),
                screen_pt: (sx, sy),
                patterns: 0,
                allow_point_probe: false,
            },
            true,
        )
    };

    match uia::perform_semantic_action_ex(target, op, search_by_coord_if_unbound) {
        uia::SemanticOutcome::Applied {
            method,
            detail,
            verified,
        } => Ok(Some((method, detail, verified))),
        uia::SemanticOutcome::Fallback(detail) => {
            if detail == CANCELLED {
                Err(WinBgStepError::Fatal(detail))
            } else {
                Err(WinBgStepError::RequiresForeground {
                    reason: "control_lacks_semantic_pattern",
                    detail,
                    hint: "目标控件缺少可用的 UIA 语义直调模式（如自绘画布、DirectUI 或受保护密码框）；Windows 后台无感模式绝不抢夺用户鼠标或切前台，请改用 background=false（配合 jianlai_windows(action=\"activate\")）在前台执行。",
                })
            }
        }
    }
}

// None means the provider could not establish absence. Never negate a failed query.
#[cfg(any(windows, test))]
pub(super) fn control_presence(found: bool, truncated: bool) -> Option<bool> {
    (found || !truncated).then_some(found)
}

/// Wave A3: Cancellable conditional wait (`wait_until`) up to 60s for window title,
/// control appear/disappear, or screen pixel change (foreground DXGI + Windows background WGC).
pub(super) fn execute_wait_until(
    a: &Action,
    baseline_shot: Option<&Shot>,
    baseline_raw: Option<&Arc<xcap::image::RgbaImage>>,
    target_hwnd: Option<u32>,
) -> Result<Value> {
    let cond = a.condition.as_deref().ok_or("wait_until 缺少 condition")?;
    let needle = a.text.as_deref().unwrap_or("").trim().to_lowercase();
    let timeout = Duration::from_millis(a.timeout_ms.unwrap_or(15000).clamp(500, 60000));
    let poll = Duration::from_millis(a.poll_ms.unwrap_or(250).clamp(100, 2000));
    let started = Instant::now();
    let deadline = started + timeout;
    let bg = background::active();

    #[cfg(windows)]
    let wgc_base: Option<(u32, Arc<xcap::image::RgbaImage>)> =
        if cond == "screen_change" && bg {
            if let Some(wid) = target_hwnd.or_else(|| baseline_shot.and_then(|s| s.wgc_window)) {
                let base = match baseline_raw {
                    Some(raw) => Arc::clone(raw),
                    None => wgc::capture_window_meta(wid, true)?.image,
                };
                Some((wid, base))
            } else {
                None
            }
        } else {
            None
        };

    let mut screen_base: Option<(Monitor, Arc<xcap::image::RgbaImage>)> = None;
    if cond == "screen_change" && !bg {
        let wanted_mon = baseline_shot.and_then(|s| s.host_monitor_id.or(Some(s.surface.id)));
        if let Ok(monitors) = Monitor::all() {
            let mon = wanted_mon
                .and_then(|id| monitors.iter().find(|m| m.id().ok() == Some(id)).cloned())
                .or_else(|| monitors.into_iter().next());
            if let Some(m) = mon {
                let base = match baseline_raw {
                    Some(raw) => Arc::clone(raw),
                    None => capture_monitor_meta(&m)?.image,
                };
                screen_base = Some((m, base));
            }
        }
    }

    let mut unknown = false;
    loop {
        if is_cancelled() {
            return Err(CANCELLED.into());
        }
        if !bg {
            check_user_intervened()?;
        }
        if Instant::now() >= deadline {
            let detail = if unknown { "；控件读取失败或不完整，无法确认状态，请重新观察" } else { "" };
            return Err(format!("wait_until({cond}) 在 {}ms 内未满足条件{detail}", timeout.as_millis()));
        }
        #[cfg(windows)]
        let mut watch = None;
        let matched = match cond {
            "window_title" => {
                let bound_match = target_hwnd
                    .and_then(window_label)
                    .is_some_and(|(app, title)| {
                        title.to_lowercase().contains(&needle)
                            || app.to_lowercase().contains(&needle)
                    });
                let fg_match = (!bg)
                    .then(|| foreground().ok().flatten())
                    .flatten()
                    .and_then(|(h, _)| window_label(h))
                    .is_some_and(|(app, title)| {
                        title.to_lowercase().contains(&needle) || app.to_lowercase().contains(&needle)
                    });
                bound_match
                    || fg_match
                    || (!bg && Window::all().ok().is_some_and(|all| {
                        all.into_iter().any(|w| {
                            w.is_minimized().ok() == Some(false)
                                && (w.title().ok().is_some_and(|t| t.to_lowercase().contains(&needle))
                                    || w.app_name().ok().is_some_and(|a| a.to_lowercase().contains(&needle)))
                        })
                    }))
            }
            "control_appear" | "control_disappear" => {
                #[cfg(windows)]
                let has_ctrl = {
                    uia::invalidate_cache();
                    let hwnd = target_hwnd.or_else(|| (!bg).then(|| foreground().ok().flatten().map(|(h, _)| h)).flatten());
                    watch = hwnd.map(|h| reactive_bus::begin_action_epoch(Some(h)));
                    let raw_needle = uia::strip_contextual_in_suffix(&needle);
                    let fast_filter = (raw_needle == needle.trim()).then_some(needle.as_str());
                    hwnd.and_then(|h| uia::start_fast(h, DEFAULT_FAST_UIA_MAX_ITEMS, fast_filter).ok())
                        .and_then(|p| p.wait_before(Some(deadline)).ok())
                        .and_then(|rep| {
                            let found = if fast_filter.is_some() {
                                !rep.items.is_empty()
                            } else {
                                rep.items
                                    .iter()
                                    .any(|it| it.name.trim().to_lowercase().contains(&needle))
                                    || (cond == "control_appear"
                                        && !raw_needle.is_empty()
                                        && !rep.items.iter().any(|it| it.name.contains(" (in: "))
                                        && rep.items.iter().any(|it| it.name.trim().to_lowercase() == raw_needle))
                            };
                            control_presence(found, rep.truncated)
                        })
                };
                #[cfg(target_os = "macos")]
                let has_ctrl = {
                    let pid = match target_hwnd {
                        Some(wid) => window(wid).ok().and_then(|w| w.pid().ok()),
                        None if !bg => foreground().ok().flatten().map(|(_, p)| p),
                        None => None,
                    };
                    pid.and_then(|p| background::mac_collect_ax(p, 6, 80, Some(&needle)).ok())
                        .map(|items| !items.is_empty())
                };
                #[cfg(not(any(windows, target_os = "macos")))]
                let has_ctrl: Option<bool> = None;
                unknown = has_ctrl.is_none();
                has_ctrl == Some(cond == "control_appear")
            }
            "screen_change" => {
                #[cfg(windows)]
                let changed = if let Some((wid, ref base)) = wgc_base {
                    wgc::capture_window_meta(wid, true).ok().is_some_and(|cur| {
                        !Arc::ptr_eq(base, &cur.image)
                            && changed_tiles(base, &cur.image, None)
                                .is_some_and(|tiles| tiles.into_iter().filter(|&c| c).count() > SETTLE_NOISE_TILES)
                    })
                } else if let Some((ref mon, ref base)) = screen_base {
                    capture_monitor_meta(mon).ok().is_some_and(|cur| {
                        !Arc::ptr_eq(base, &cur.image)
                            && changed_tiles(base, &cur.image, None)
                                .is_some_and(|tiles| tiles.into_iter().filter(|&c| c).count() > SETTLE_NOISE_TILES)
                    })
                } else {
                    false
                };
                #[cfg(not(windows))]
                let changed = if let Some((ref mon, ref base)) = screen_base {
                    capture_monitor_meta(mon).ok().is_some_and(|cur| {
                        !Arc::ptr_eq(base, &cur.image)
                            && changed_tiles(base, &cur.image, None)
                                .is_some_and(|tiles| tiles.into_iter().filter(|&c| c).count() > SETTLE_NOISE_TILES)
                    })
                } else {
                    false
                };
                changed
            }
            _ => false,
        };
        if matched {
            return Ok(json!({
                "matched": true,
                "condition": cond,
                "elapsedMs": started.elapsed().as_millis(),
            }));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        #[cfg(windows)]
        if let Some(epoch) = watch {
            // Events can arrive during the query. Debounce noisy applications
            // and still re-query at the requested interval if events are lost.
            let cap = poll.min(rem);
            reactive_bus::wait_causal_quiet_with_min_floor(
                epoch, Duration::from_millis(35), cap, Duration::from_millis(18), cap,
            )?;
            continue;
        }
        sleep_cancellable(poll.min(rem))?;
    }
}

#[cfg(windows)]
pub(super) fn resolve_host_window_rect(raw_hwnd: u32) -> Option<(u32, (i32, i32, i32, i32))> {
    if raw_hwnd == 0 { return None; }
    let host_h = privilege::is_popup_or_menu_window(raw_hwnd).and_then(|p| p.parent_hwnd).unwrap_or(raw_hwnd);
    let r = privilege::window_info_fast(host_h)?.rect;
    Some((host_h, (r.0, r.1, r.2 as i32, r.3 as i32)))
}

#[cfg(windows)]
fn physical_click_outside_pt(
    enigo: &mut Enigo, pt: (i32, i32), use_glide: bool, short_glide: bool, click_focus: &mut BatchClickFocusState,
) -> Result<bool> {
    if use_glide {
        glide(enigo, enigo.location().ok().unwrap_or(pt), pt, short_glide)?;
    } else {
        finalize_pointer_landing(enigo, pt.0, pt.1)?;
    }
    if !pointer_matches(pt, enigo.location().map_err(err)?) { return Ok(false); }
    click_button(enigo, Button::Left)?;
    LAST_OBSERVED_OVERLAY_HWND.store(0, Ordering::Release);
    click_focus.clear();
    Ok(true)
}

#[cfg(windows)]
#[inline]
fn is_allowed_outside_pt(
    shot: &Shot,
    cur_tb: Option<crate::taskbar_status::Rect>,
    x: i32,
    y: i32,
) -> bool {
    ![shot.overlay, cur_tb]
        .into_iter()
        .flatten()
        .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        && privilege::check_point_target(x, y, None).is_ok()
}

/// Maps `shot`-scoped `ControlTarget` image-pixel rectangles back to physical screen rectangles
/// so blank click-outside candidate generation filters out known controls before live UIA probing.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn shot_control_screen_rects(
    shot: &Shot,
    controls: &[ControlTarget],
) -> Vec<(i32, i32, i32, i32)> {
    let (pw, ph) = shot.pixels;
    let (spw, sph) = shot.source_pixels;
    if pw == 0 || ph == 0 || spw == 0 || sph == 0 || shot.surface.width == 0 || shot.surface.height == 0 {
        return Vec::new();
    }
    let reg = shot.region.unwrap_or(Region {
        x: 0,
        y: 0,
        width: spw,
        height: sph,
    });
    let origin_x = shot.surface.x as f64 + (reg.x as f64 / spw as f64) * shot.surface.width as f64;
    let origin_y = shot.surface.y as f64 + (reg.y as f64 / sph as f64) * shot.surface.height as f64;
    let scale_x = (reg.width as f64 / spw as f64) * (shot.surface.width as f64 / pw as f64);
    let scale_y = (reg.height as f64 / sph as f64) * (shot.surface.height as f64 / ph as f64);
    controls
        .iter()
        .filter(|c| c.image_id == shot.image_id && c.rect[2] > 0 && c.rect[3] > 0)
        .map(|c| {
            let sx = (origin_x + c.rect[0] as f64 * scale_x).floor() as i32;
            let sy = (origin_y + c.rect[1] as f64 * scale_y).floor() as i32;
            let sw = (c.rect[2] as f64 * scale_x).ceil().max(1.0) as i32;
            let sh = (c.rect[3] as f64 * scale_y).ceil().max(1.0) as i32;
            (sx, sy, sw, sh)
        })
        .collect()
}

/// Maps a physical screen coordinate into a strictly valid `0..shot.pixels` image-pixel point
/// accepted by `point(shot, Some(x), Some(y))` (avoiding `.round() == pixels` boundary overshoot).
#[cfg(windows)]
pub(super) fn map_screen_pt_to_shot_strict(shot: &Shot, pt: (i32, i32)) -> Option<(i32, i32)> {
    let (ix, iy) = map_screen_pt_to_shot(shot, pt)?;
    (ix >= 0 && iy >= 0 && (ix as u32) < shot.pixels.0 && (iy as u32) < shot.pixels.1)
        .then_some((ix, iy))
}

/// Allows bare `dismiss` to probe a verified blank point on the host window whenever a non-confirm
/// popover is open and neither Win32 menu mode nor a separately focused popup owns foreground
/// (including when a passive/non-focused popup HWND floats above the host window).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn should_probe_bare_dismiss_outside(
    fg_hwnd: u32,
    tried_live_outside: bool,
    has_menu_mode: bool,
    fg_is_popup: bool,
    is_non_confirm_popover: bool,
) -> bool {
    fg_hwnd != 0 && !tried_live_outside && !has_menu_mode && !fg_is_popup && is_non_confirm_popover
}

/// Probes `host_hwnd` via bounded live UIA hit-testing (`<=120ms`, `<=12` interleaved pts) for a
/// safe blank click-outside coordinate strictly outside `ov_rect` and `extra_excluded` and avoiding
/// `control_rects`. Never returns an unverified geometric point.
#[cfg(windows)]
pub(super) fn probe_live_outside_point(
    shot: &Shot,
    host_hwnd: u32,
    host_rect: (i32, i32, i32, i32),
    ov_rect: Option<(i32, i32, i32, i32)>,
    extra_excluded: &[(i32, i32, i32, i32)],
    control_rects: &[(i32, i32, i32, i32)],
    preferred: Option<(i32, i32)>,
) -> Option<(i32, i32)> {
    let cur_tb = overlay_on_surface(&shot.surface, overlay_bounds(shot.desktop_capture));
    let mut cands: Vec<(i32, i32)> = Vec::new();
    if let Some((px, py)) = preferred {
        let inside_ov = ov_rect.is_some_and(|r| uia::point_excluded_by_rects((px, py), &[r], 6));
        let inside_extra = uia::point_excluded_by_rects((px, py), extra_excluded, 6);
        if !inside_ov && !inside_extra && is_allowed_outside_pt(shot, cur_tb, px, py) {
            cands.push((px, py));
        }
    }
    if let Some(ov_r) = ov_rect {
        for pt in uia::compute_outside_point_candidates_excluding_rects(
            host_rect,
            ov_r,
            extra_excluded,
            control_rects,
        ) {
            if is_allowed_outside_pt(shot, cur_tb, pt.0, pt.1) && !cands.contains(&pt) {
                cands.push(pt);
            }
        }
    }
    uia::find_safe_outside_point(host_hwnd, &cands)
}

pub(super) fn input(
    enigo: &mut Enigo,
    shot: &Shot,
    a: &mut Action,
    snap: &mut Snapshot,
    short_glide: bool,
    click_focus: &mut BatchClickFocusState,
    #[cfg(windows)] batch: &mut text_input::BatchClipboard,
) -> Result<(Option<(u32, u32)>, Option<(&'static str, String, bool)>)> {
    if a.action == "wait_until" {
        let fg_hwnd = snap.foreground.map(|(h, _)| h);
        let base_raw = snap
            .raw_resize_cache
            .iter()
            .find(|c| c.stream == shot.image_id)
            .map(|c| &c.raw);
        a.wait_report = Some(execute_wait_until(a, Some(shot), base_raw, fg_hwnd)?);
        return Ok((None, None));
    }
    check_user_intervened()?;
    #[cfg(windows)]
    if a.target.is_some() && a.exact_screen.is_none() {
        let bound_h = shot
            .wgc_window
            .or(snap.window)
            .or_else(|| snap.foreground.map(|(h, _)| h));
        resolve_live_target(a, Some(shot), bound_h, false)?;
    }
    #[cfg(not(windows))]
    if a.target.is_some() {
        return Err("实时 target 定位当前支持 Windows，其它平台请使用 id 或 x/y".into());
    }

    // Wave B1: Try fast UIA Semantic Direct Action first when `mode` is `"auto"` (default) or `"semantic"`.
    #[cfg(windows)]
    {
        let bound_h = shot
            .wgc_window
            .or(snap.window)
            .or_else(|| snap.foreground.map(|(h, _)| h));
        let eng_pt = a
            .exact_screen
            .or_else(|| point(shot, a.x, a.y).ok());
        if let Some((sx, sy)) = eng_pt {
            if matches!(
                a.action.as_str(),
                "click" | "double_click" | "scroll" | "drag" | "toggle" | "select" | "type"
            ) {
                maybe_mark_direct_browser_engagement_at_point(&snap.owner, bound_h, sx, sy);
            }
        }
        if action_engages_browser_navigation(a) {
            let nav_h = foreground().ok().flatten().map(|(h, _)| h).or(bound_h);
            maybe_mark_direct_browser_engagement_for_hwnd(&snap.owner, nav_h);
        }
    }
    #[cfg(windows)]
    let mut tried_live_outside = false;
    #[cfg(windows)]
    {
        if a.action == "dismiss" || action_engages_browser_navigation(a) {
            snap.last_focused = None;
        }
    }
    #[cfg(windows)]
    if a.action == "dismiss" && a.dismiss_auto_outside && !background::active() {
        tried_live_outside = true;
        let raw_h = shot.wgc_window.or(snap.window).or_else(|| snap.foreground.map(|(h, _)| h)).unwrap_or(0);
        let orig = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y)).ok();
        let ctrl_rects = shot_control_screen_rects(shot, &snap.controls);
        let safe = resolve_host_window_rect(raw_h).and_then(|(hh, hr)| {
            let popup_rects: Vec<(i32, i32, i32, i32)> = uia::discover_popup_hwnds(hh, hr)
                .into_iter()
                .map(|(_, _, _, r)| r)
                .collect();
            let base_ov = snap.overlay_rect.or_else(|| popup_rects.first().copied());
            probe_live_outside_point(shot, hh, hr, base_ov, &popup_rects, &ctrl_rects, orig)
        });
        if let Some(safe) = safe {
            a.exact_screen = Some(safe);
            if let Some((ix, iy)) = map_screen_pt_to_shot_strict(shot, safe) {
                (a.x, a.y) = (Some(ix), Some(iy));
            }
        } else {
            // No verified blank surface: fall through cleanly to bare `dismiss` (Escape).
            a.x = None;
            a.y = None;
            a.exact_screen = None;
        }
    }
    #[cfg(windows)]
    if let Some((method, detail, verified)) = try_semantic_recorded(a)? {
        click_focus.clear();
        return Ok((None, Some((method, detail, verified))));
    }

    let mut expected_foreground = snap.foreground;
    let _activity = crate::taskbar_status::activity(action_activity(a));
    let button = match a.button.as_deref() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    };
    let has_target_pt = a.exact_screen.is_some() || (a.x.is_some() && a.y.is_some());
    let resolved_target_screen = if has_target_pt {
        Some(a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?)
    } else {
        None
    };
    let skip_type_click = if a.action == "type" && has_target_pt {
        let live_fg = foreground()?;
        let skip = click_focus.should_skip_type_click(
            a.id,
            resolved_target_screen,
            live_fg.map(|(h, _)| h),
        );
        if skip {
            expected_foreground = live_fg;
            snap.foreground = live_fg;
        }
        skip
    } else {
        false
    };
    let has_pointer = matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    ) || (a.action == "dismiss" && has_target_pt)
        || (a.action == "type" && has_target_pt && !skip_type_click);
    #[cfg_attr(not(windows), allow(unused_variables, unused_assignments))]
    let mut pointer_target_screen: Option<(i32, i32)> = resolved_target_screen;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut clicked_window: Option<(u32, u32)> = None;
    let mut moved_for_scroll = false;
    if has_pointer {
        let (x, y) = resolved_target_screen
            .map(Ok)
            .unwrap_or_else(|| a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y)))?;
        pointer_target_screen = Some((x, y));
        #[cfg(windows)]
        if matches!(a.action.as_str(), "click" | "double_click" | "toggle" | "select") {
            clicked_window = privilege::top_window_at_point(x, y);
        }
        let cur_before = enigo.location().ok();
        let scroll_in_place = a.action == "scroll"
            && a.scroll_implicit_target
            && cur_before.is_some_and(|cur| {
                #[cfg(windows)]
                let (scroll_bounds, owner_ok) = {
                    let bound_h = shot
                        .wgc_window
                        .or(snap.window)
                        .or_else(|| snap.foreground.map(|(h, _)| h))
                        .unwrap_or(0);
                    let expected_pid = snap
                        .foreground
                        .filter(|&(h, _)| h == bound_h || bound_h == 0)
                        .map(|(_, p)| p)
                        .or_else(|| {
                            (bound_h != 0)
                                .then(|| privilege::window_info_fast(bound_h).map(|w| w.pid))
                                .flatten()
                        });
                    let bounds = resolve_host_window_rect(bound_h)
                        .map(|(_, hr)| hr)
                        .unwrap_or((
                            shot.surface.x,
                            shot.surface.y,
                            shot.surface.width as i32,
                            shot.surface.height as i32,
                        ));
                    let ok = privilege::top_window_at_point(cur.0, cur.1).is_some_and(|(th, tp)| {
                        (bound_h != 0 && th == bound_h)
                            || expected_pid.is_some_and(|ep| ep != 0 && tp == ep)
                            || (bound_h == 0 && expected_pid.is_none())
                    });
                    (bounds, ok)
                };
                #[cfg(not(windows))]
                let (scroll_bounds, owner_ok) = (
                    (
                        shot.surface.x,
                        shot.surface.y,
                        shot.surface.width as i32,
                        shot.surface.height as i32,
                    ),
                    true,
                );
                owner_ok && should_scroll_in_place(cur, scroll_bounds)
            });
        if !scroll_in_place {
            if a.glide.unwrap_or(a.action != "scroll") {
                glide(enigo, cur_before.unwrap_or((x, y)), (x, y), short_glide)?;
            } else {
                finalize_pointer_landing(enigo, x, y)?;
                if a.action == "scroll"
                    && cur_before.is_none_or(|(cx, cy)| {
                        (cx as i64 - x as i64).abs() > 4 || (cy as i64 - y as i64).abs() > 4
                    })
                {
                    moved_for_scroll = true;
                }
            }
            let actual = enigo.location().map_err(err)?;
            if !pointer_matches((x, y), actual) {
                return Err(format!("系统鼠标落点与请求不符（请求{x},{y}，实际{},{}），未按下按钮；请根据新图继续", actual.0, actual.1));
            }
        }
    }
    if (a.action == "type" && !has_target_pt) || a.action == "press" || (a.action == "dismiss" && !has_target_pt) {
        regain(expected_foreground)?;
    }
    match a.action.as_str() {
        "click" | "toggle" | "select" => {
            click_button_checked(enigo, button, |_enigo| {
                check_user_intervened()?;
                a.target_input = Some("pointer_attempted");
                Ok(())
            })?;
            a.target_input = Some("pointer_dispatched");
            if a.action == "click" && button == Button::Left {
                let fg_after = foreground()
                    .ok()
                    .flatten()
                    .or(clicked_window)
                    .map(|(h, _)| h);
                click_focus.record_click(a.id, pointer_target_screen, fg_after);
            } else {
                click_focus.clear();
            }
        }
        "double_click" => {
            click_button(enigo, button)?;
            sleep_cancellable(Duration::from_millis(45))?;
            click_button_immediate(enigo, button)?;
            click_focus.clear();
        }
        "drag" => {
            let (x, y) = a.exact_screen.map(Ok).unwrap_or_else(|| point(shot, a.x, a.y))?;
            let (tx, ty) = a.exact_to_screen.map(Ok).unwrap_or_else(|| point(shot, a.to_x, a.to_y))?;
            perform_human_drag(enigo, button, (x, y), (tx, ty), a.glide.unwrap_or(true))?;
            click_focus.clear();
        }
        "type" => {
            #[cfg(windows)]
            batch.wait_grace()?;
            if has_target_pt && !skip_type_click {
                expected_foreground = click_for_typing(enigo, pointer_target_screen.ok_or("缺少输入位置")?)?;
                snap.foreground = expected_foreground;
            }
            type_at_focus(enigo, a, expected_foreground, #[cfg(windows)] batch)?;
            if a.submit == Some(true) {
                click_focus.clear();
            } else if has_target_pt && !skip_type_click {
                click_focus.record_click(
                    a.id,
                    pointer_target_screen,
                    expected_foreground.map(|(h, _)| h),
                );
            }
        }
        "press" => {
            send_keys(enigo, a.key.as_deref().unwrap())?;
            click_focus.clear();
        }
        "dismiss" => {
            if has_target_pt {
                click_button(enigo, Button::Left)?;
                LAST_OBSERVED_OVERLAY_HWND.store(0, Ordering::Release);
                click_focus.clear();
            } else {
                #[cfg(windows)]
                {
                    let fg_hwnd = foreground()?
                        .map(|(h, _)| h)
                        .or_else(|| expected_foreground.map(|(h, _)| h))
                        .unwrap_or(0);
                    let (has_menu_mode, fg_is_popup) = if fg_hwnd != 0 {
                        privilege::window_menu_and_popup_state(fg_hwnd)
                    } else {
                        (false, false)
                    };
                    let host_info = (fg_hwnd != 0).then(|| resolve_host_window_rect(fg_hwnd)).flatten();
                    let (has_popup_hwnd, popup_rects) = match host_info {
                        Some((hh, hr)) if hh == fg_hwnd => {
                            let rects: Vec<(i32, i32, i32, i32)> = uia::discover_popup_hwnds(hh, hr)
                                .into_iter()
                                .map(|(_, _, _, r)| r)
                                .collect();
                            (!rects.is_empty(), rects)
                        }
                        _ => (fg_hwnd != 0 && uia::has_open_popup_hwnd(fg_hwnd), Vec::new()),
                    };
                    let snap_had_overlay = snap.overlay_outside.is_some()
                        || snap.overlay_is_non_confirm_popover
                        || snap.overlay_rect.is_some()
                        || (fg_hwnd != 0
                            && LAST_OBSERVED_OVERLAY_HWND.load(Ordering::Acquire) == fg_hwnd);
                    let mut outside_clicked = false;
                    if should_probe_bare_dismiss_outside(
                        fg_hwnd,
                        tried_live_outside,
                        has_menu_mode,
                        fg_is_popup,
                        snap.overlay_is_non_confirm_popover,
                    ) {
                        let ctrl_rects = shot_control_screen_rects(shot, &snap.controls);
                        let chosen_out = host_info.and_then(|(hh, hr)| {
                            let host_popups: Vec<(i32, i32, i32, i32)> = if hh == fg_hwnd {
                                popup_rects.clone()
                            } else {
                                uia::discover_popup_hwnds(hh, hr)
                                    .into_iter()
                                    .map(|(_, _, _, r)| r)
                                    .collect()
                            };
                            let base_ov = snap.overlay_rect.or_else(|| host_popups.first().copied());
                            probe_live_outside_point(shot, hh, hr, base_ov, &host_popups, &ctrl_rects, None)
                        });
                        if let Some((ox, oy)) = chosen_out {
                            if physical_click_outside_pt(
                                enigo,
                                (ox, oy),
                                a.glide.unwrap_or(true),
                                short_glide,
                                click_focus,
                            )? {
                                if let Some((ix, iy)) = map_screen_pt_to_shot_strict(shot, (ox, oy)) {
                                    a.x = Some(ix);
                                    a.y = Some(iy);
                                }
                                a.exact_screen = Some((ox, oy));
                                outside_clicked = true;
                            }
                        }
                    }
                    let fg_is_browser = fg_hwnd != 0
                        && privilege::window_info_fast(fg_hwnd)
                            .is_some_and(|info| privilege::is_browser_exe_stem(&info.exe_stem));
                    if !outside_clicked {
                        if privilege::should_send_escape_for_bare_dismiss(
                            has_menu_mode,
                            fg_is_popup,
                            has_popup_hwnd,
                            snap_had_overlay,
                        ) || fg_is_browser
                        {
                            send_keys(enigo, "Escape")?;
                            LAST_OBSERVED_OVERLAY_HWND.store(0, Ordering::Release);
                            click_focus.clear();
                        } else {
                            // Clean top-level non-browser main window with zero active menus/popups/overlays:
                            // no-op prevents defensive `{"action": "dismiss"}` from hiding main windows to tray!
                            a.dismiss_noop = true;
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    send_keys(enigo, "Escape")?;
                    click_focus.clear();
                }
            }
        }
        "scroll" => {
            if moved_for_scroll {
                sleep_cancellable(Duration::from_millis(12))?;
            }
            let axis = if a.axis.as_deref() == Some("horizontal") { Axis::Horizontal } else { Axis::Vertical };
            scroll_wheel_coalesced(enigo, a.delta.unwrap(), axis)?;
            click_focus.clear();
        }
        "wait" => sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250)))?,
        "move" => click_focus.clear(),
        _ => unreachable!(),
    }
    Ok((clicked_window, None))
}

#[cfg(windows)]
fn try_semantic_recorded(a: &mut Action) -> Result<Option<(&'static str, String, bool)>> {
    let result = try_semantic_action(a);
    if result.is_err() {
        a.target_input = Some("semantic_unconfirmed");
    }
    result
}

/// 屏幕物理像素输入的纯前置校验：不碰桌面，便于单测。
/// 无坐标的键盘动作（bare `type`/`press`/`dismiss`）仍要求先有一张观察；但显式带屏幕 `(x, y)` 的
/// `type(x, y, text)` 与 `dismiss(x, y)` 可先点中目标落点再输入/关闭弹层（`J6.2`）。
pub(super) fn screen_precheck(request: &Request, actions: &[Action]) -> Result<()> {
    if request.background == Some(true) {
        return Err("屏幕坐标只支持普通桌面：后台输入要用快照绑定窗口".into());
    }
    if request.image_id.is_some() {
        return Err("屏幕坐标不使用 imageId；改用图片坐标或去掉它".into());
    }
    if request.snapshot_id.is_some() {
        return Err("屏幕坐标不使用 snapshotId；本模式不需要观察".into());
    }
    for (index, orig) in actions.iter().enumerate() {
        let mut a = orig.clone();
        apply_drag_to_alias(&mut a).map_err(|e| format!("actions[{index}].{e}"))?;
        if a.id.is_some() || a.to_id.is_some() {
            return Err(format!("actions[{index}].屏幕坐标不支持控件 id；先用 jianlai_view 观察再用快照 id，或直接传 screen x/y"));
        }
        let has_coords_or_target =
            a.target.is_some() || (a.x.is_some() && a.y.is_some());
        if a.action == "press"
            || (matches!(a.action.as_str(), "type" | "dismiss") && !has_coords_or_target)
        {
            return Err(format!(
                "actions[{index}].屏幕坐标无观察基准：无坐标的 type/press/dismiss 需要先观察，或为 type/dismiss 显式提供屏幕 x/y"
            ));
        }
        validate_in(&a, None, Space::Screen).map_err(|e| format!("actions[{index}].{e}"))?;
    }
    Ok(())
}

pub(super) fn finalize_status_and_error(
    failure: Option<String>,
    attempted: bool,
) -> (&'static str, Option<String>) {
    match failure {
        None => ("executed", None),
        Some(err_msg) => {
            if let Some(stripped) = err_msg.strip_prefix(USER_INTERVENED_PREFIX) {
                ("user_intervened", Some(stripped.to_string()))
            } else if attempted {
                ("needs_review", Some(err_msg))
            } else {
                ("not_executed", Some(err_msg))
            }
        }
    }
}

/// 屏幕坐标的单步执行：与 input() 共享同一套真实指针轨迹、双端权限校验、`type(x,y)` 整段粘贴与拟人拖拽。
pub(super) fn screen_input(
    enigo: &mut Enigo,
    a: &mut Action,
    short_glide: bool,
    click_focus: &mut BatchClickFocusState,
    #[cfg(windows)] batch: &mut text_input::BatchClipboard,
) -> Result<()> {
    if a.action == "wait_until" {
        a.wait_report = Some(execute_wait_until(a, None, None, None)?);
        return Ok(());
    }
    check_user_intervened()?;
    #[cfg(windows)]
    if a.target.is_some() {
        resolve_live_target(a, None, None, false)?;
    }
    #[cfg(windows)]
    {
        if a.mode.as_deref() == Some("semantic") {
            if let Some((method, _, verified)) = try_semantic_recorded(a)? { record_semantic_input(a, method, verified); }
            return Ok(());
        }
    }
    #[cfg(not(windows))]
    if a.target.is_some() {
        return Err("实时 target 定位当前支持 Windows，其它平台请使用屏幕 x/y".into());
    }
    let _activity = crate::taskbar_status::activity(action_activity(a));
    let button = match a.button.as_deref() {
        Some("right") => Button::Right,
        Some("middle") => Button::Middle,
        _ => Button::Left,
    };
    let has_xy = a.x.is_some() && a.y.is_some();
    let resolved_pt = if has_xy {
        Some(resolve_point(None, Space::Screen, a.x, a.y)?)
    } else {
        None
    };
    let mut skip_type_click = false;
    let mut pre_fg = None;
    if a.action == "type" && has_xy {
        let live_fg = foreground()?;
        if click_focus.should_skip_type_click(None, resolved_pt, live_fg.map(|(h, _)| h)) {
            #[cfg(windows)]
            if let Some((x, y)) = resolved_pt {
                privilege::check_point_target(x, y, a.target_pid)?;
            }
            skip_type_click = true;
            pre_fg = live_fg;
        }
    }
    let pointer = matches!(
        a.action.as_str(),
        "click" | "double_click" | "move" | "drag" | "scroll" | "toggle" | "select"
    ) || (a.action == "dismiss" && has_xy)
        || (a.action == "type" && has_xy && !skip_type_click);
    let mut at = resolved_pt.unwrap_or((0, 0));
    let mut moved_for_scroll = false;
    if pointer {
        let (x, y) = resolved_pt
            .map(Ok)
            .unwrap_or_else(|| resolve_point(None, Space::Screen, a.x, a.y))?;
        at = (x, y);
        #[cfg(windows)]
        if guarded_pointer(a) {
            privilege::check_point_target(x, y, a.target_pid)?;
            if a.action == "drag" {
                let (tx, ty) = resolve_point(None, Space::Screen, a.to_x, a.to_y)?;
                privilege::check_point_target(tx, ty, a.to_target_pid)?;
            }
        }
        let cur_before = enigo.location().ok();
        if a.glide.unwrap_or(a.action != "scroll") {
            glide(enigo, cur_before.unwrap_or((x, y)), (x, y), short_glide)?;
        } else {
            finalize_pointer_landing(enigo, x, y)?;
            if a.action == "scroll"
                && cur_before.is_none_or(|(cx, cy)| {
                    (cx as i64 - x as i64).abs() > 4 || (cy as i64 - y as i64).abs() > 4
                })
            {
                moved_for_scroll = true;
            }
        }
        let actual = enigo.location().map_err(err)?;
        if !pointer_matches((x, y), actual) {
            return Err(format!(
                "系统鼠标落点与请求不符（请求{x},{y}，实际{},{}），未按下按钮；请重新读取控件矩形",
                actual.0, actual.1
            ));
        }
    }
    match a.action.as_str() {
        "click" | "toggle" | "select" | "dismiss" => {
            click_button_checked(enigo, button, |_| {
                check_user_intervened()?;
                a.target_input = Some("pointer_attempted");
                Ok(())
            })?;
            a.target_input = Some("pointer_dispatched");
            if a.action == "click" && button == Button::Left {
                let fg_after = foreground().ok().flatten().map(|(h, _)| h);
                click_focus.record_click(None, Some(at), fg_after);
            } else {
                click_focus.clear();
            }
        }
        "double_click" => {
            click_button(enigo, button)?;
            sleep_cancellable(Duration::from_millis(45))?;
            click_button_immediate(enigo, button)?;
            click_focus.clear();
        }
        "drag" => {
            let (x, y) = at;
            let (tx, ty) = resolve_point(None, Space::Screen, a.to_x, a.to_y)?;
            perform_human_drag(enigo, button, (x, y), (tx, ty), a.glide.unwrap_or(true))?;
            click_focus.clear();
        }
        "type" => {
            #[cfg(windows)]
            batch.wait_grace()?;
            let expected_foreground = if skip_type_click {
                pre_fg
            } else {
                click_for_typing(enigo, at)?
            };
            type_at_focus(enigo, a, expected_foreground, #[cfg(windows)] batch)?;
            if a.submit == Some(true) {
                click_focus.clear();
            } else if has_xy && !skip_type_click {
                click_focus.record_click(None, Some(at), expected_foreground.map(|(h, _)| h));
            }
        }
        "scroll" => {
            if moved_for_scroll {
                sleep_cancellable(Duration::from_millis(12))?;
            }
            let axis = if a.axis.as_deref() == Some("horizontal") { Axis::Horizontal } else { Axis::Vertical };
            scroll_wheel_coalesced(enigo, a.delta.unwrap_or(0), axis)?;
            click_focus.clear();
        }
        "wait" => sleep_cancellable(Duration::from_millis(a.ms.unwrap_or(250)))?,
        _ => click_focus.clear(),
    }
    Ok(())
}

/// act 的屏幕坐标模式：不需要快照，直接按屏幕物理像素输入（UIA 控件矩形就是这个坐标系）。
pub(super) fn act_on_screen(request: &Request, raw_actions: &[Action]) -> Result<Value> {
    screen_precheck(request, raw_actions)?;
    let mut actions: Vec<Action> = raw_actions.to_vec();
    for a in &mut actions {
        apply_drag_to_alias(a)?;
    }
    let monitors = Monitor::all().map_err(err)?;
    let surfaces = monitors.iter().map(monitor_surface).collect::<Result<Vec<_>>>()?;
    let inside = |(x, y): (i32, i32)| {
        surfaces.iter().any(|s| {
            x >= s.x
                && y >= s.y
                && x < s.x.saturating_add(s.width as i32)
                && y < s.y.saturating_add(s.height as i32)
        })
    };
    for (index, a) in actions.iter().enumerate() {
        let targets = if a.action == "drag" { vec![(a.x, a.y), (a.to_x, a.to_y)] } else { vec![(a.x, a.y)] };
        for (x, y) in targets {
            if x.is_none() && y.is_none() {
                continue;
            }
            let at = resolve_point(None, Space::Screen, x, y).map_err(|e| format!("actions[{index}].{e}"))?;
            if !inside(at) {
                return Err(format!("actions[{index}].({},{}) 不在任何显示器内", at.0, at.1));
            }
        }
    }
    let _lease = lease_input_cancellable("jianlai", Duration::from_secs(5), None)?;
    let mut enigo = Enigo::new(&Settings::default()).map_err(err)?;
    #[cfg(windows)]
    let mut batch = text_input::BatchClipboard::new();
    let mut click_focus = BatchClickFocusState::default();
    let mut completed = 0;
    let mut failure = None;
    let mut attempted = false;
    #[cfg(windows)]
    let batch_started = crate::threads::now_ms();
    if let Err(e) = begin_mutating_desktop_action() {
        failure = Some(e);
    }
    let actions_len = actions.len();
    for index in 0..actions_len {
        if failure.is_some() {
            break;
        }
        if is_cancelled() {
            failure = Some(CANCELLED.to_string());
            break;
        }
        #[cfg(windows)]
        if crate::agent_glow::escaped_since(batch_started) {
            failure = Some(ESCAPED.to_string());
            break;
        }
        if let Err(e) = check_user_intervened() {
            failure = Some(e);
            break;
        }
        #[cfg(windows)]
        if !matches!(actions[index].action.as_str(), "type" | "wait" | "wait_until" | "move") && batch.active() {
            if let Err(e) = batch.finish() {
                failure = Some(e);
                break;
            }
        }
        if guarded_pointer(&actions[index]) && actions[index].target.is_none() {
            let start = resolve_point(None, Space::Screen, actions[index].x, actions[index].y)?;
            let end = if actions[index].action == "drag" {
                resolve_point(None, Space::Screen, actions[index].to_x, actions[index].to_y)?
            } else {
                start
            };
            if overlay_bounds(true).is_some_and(|r| {
                [start, end]
                    .iter()
                    .any(|&(x, y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            }) {
                failure = Some("工具不能点击或拖动任务栏状态提示，请选择提示区域之外的目标".into());
                break;
            }
        }
        let previously_attempted = attempted;
        attempted |= !matches!(actions[index].action.as_str(), "wait" | "wait_until");
        let short_glide = actions_len > 1 && index > 0;
        #[cfg(windows)]
        let fg_for_epoch = real_foreground().ok().flatten().map(|(h, _)| h);
        #[cfg(windows)]
        if action_engages_browser_navigation(&actions[index]) {
            if let Some(active_owner) = ACTIVE_JIANLAI_OWNER.with(|cell| cell.borrow().clone()) {
                maybe_mark_direct_browser_engagement_for_hwnd(&active_owner, fg_for_epoch);
            }
        }
        #[cfg(windows)]
        let epoch = reactive_bus::begin_action_epoch(fg_for_epoch);
        if let Err(e) = screen_input(
            &mut enigo,
            &mut actions[index],
            short_glide,
            &mut click_focus,
            #[cfg(windows)] &mut batch,
        ) {
            if actions[index].target_input == Some("not_dispatched") {
                attempted = attempted_after_failed_step(previously_attempted, &actions[index]);
            }
            failure = Some(e);
            break;
        }
        #[cfg(windows)]
        {
            uia::invalidate_cache();
            crate::agent_glow::mark_bot_control_active();
        }
        completed += 1;
        let delay = action_delay(&actions, index);
        let floor = min_step_settle_floor(&actions, index);
        #[cfg(windows)]
        let step_wait_res = if delay.is_zero() {
            Ok(())
        } else {
            let step_started = Instant::now();
            reactive_bus::wait_causal_quiet(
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
            })
        };
        #[cfg(not(windows))]
        let step_wait_res = sleep_cancellable(delay.max(floor));
        if let Err(e) = step_wait_res {
            failure = Some(e);
            break;
        }
    }
    #[cfg(windows)]
    if batch.active() {
        if let Err(e) = batch.finish() {
            failure.get_or_insert(e);
        }
    }
    let (status, error_out) = finalize_status_and_error(failure, attempted);
    let mut result = json!({
        "status": status,
        "completedActions": completed, "inputAttempted": attempted, "error": error_out,
        "coordinateSpace": "screen-pixels",
        "note": "屏幕坐标输入没有反馈图：需要确认画面时再截图，不要重放已执行动作。",
    });
    if let Some(notice) = executed_notice(&actions, completed, request.notes.as_deref()) {
        result["executedNotice"] = json!(notice);
    }
    attach_action_receipts(&actions, completed, &mut result);
    Ok(result)
}

/// macOS 后台：把动作按进程投递给窗口所属应用；坐标是屏幕全局点，不移动真实光标。
pub(super) fn post_background(shot: &Shot, a: &Action) -> Result<()> {
    let pid = shot.surface.pid.ok_or("后台窗口缺少pid")? as i32;
    let pointer = matches!(a.action.as_str(), "click" | "double_click" | "move" | "drag" | "scroll");
    let at = if pointer { point(shot, a.x, a.y)? } else { (0, 0) };
    let to = if a.action == "drag" { point(shot, a.to_x, a.to_y)? } else { at };
    background::post(pid, shot.surface.id, at, to, a)
}

