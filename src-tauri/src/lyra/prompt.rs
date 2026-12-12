//! 系统提示（稳定/动态分段，配合 prompt_cache_key 命中前缀缓存）、技能加载、
//! 工具结果治理（超限归档 + 首尾截断）、provider 重试判定与用量合并。

pub(super) mod compact;

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Reasonix 风格的单工具上下文预算；超限文本先归档再截断。
pub const TOOL_OUTPUT_CONTEXT_MAX_BYTES: usize = 32 * 1024;
/// Polaris 可含首次召回及四组查询的完整原文，避免本地装配后又按概览上限截断。
pub const POLARIS_OUTPUT_MAX_BYTES: usize = 3 * 1024 * 1024;
/// OpenAI Responses function_call_output.output 硬限制，预留截断提示空间。
pub const OPENAI_TOOL_OUTPUT_SAFE_MAX_CHARS: usize = 10_485_760 - 512;
const PROMPT_CACHE_KEY_MAX_CHARS: usize = 64;
const SKILL_COMPRESSION_MIN_COUNT: usize = 4;

pub fn image_media_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_lowercase();
    match ext.as_str() {
        "gif" => Some("image/gif"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn safe_segment(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(96)
        .collect();
    if cleaned.is_empty() {
        "tool".into()
    } else {
        cleaned
    }
}

fn truncate_utf8_head(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn truncate_utf8_tail(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// 归档超限工具输出，返回稳定的首/尾占位文本（60% 头 + 40% 尾）。
pub fn govern_tool_text(
    text: &str,
    max_bytes: usize,
    archive_dir: Option<&Path>,
    tool_call_id: &str,
    tool_name: &str,
) -> (String, Option<String>, usize) {
    let original_bytes = text.len();
    if original_bytes <= max_bytes {
        return (text.to_string(), None, original_bytes);
    }
    let mut archive_path = None;
    if let Some(dir) = archive_dir {
        if std::fs::create_dir_all(dir).is_ok() {
            let path = dir.join(format!(
                "{}-{}.txt",
                safe_segment(tool_call_id),
                safe_segment(tool_name)
            ));
            if std::fs::write(&path, text).is_ok() {
                archive_path = Some(path.display().to_string());
            }
        }
    }
    let location = archive_path
        .as_ref()
        .map(|path| format!(" archived at {path}; use read with offset/limit to inspect it"))
        .unwrap_or_default();
    let notice = format!("\n\n…[elided tool result — {original_bytes} bytes{location}]\n\n");
    let budget = max_bytes.saturating_sub(notice.len());
    let head_budget = budget * 3 / 5 + budget % 3 / 5;
    let tail_budget = budget.saturating_sub(head_budget);
    let governed = format!(
        "{}{}{}",
        truncate_utf8_head(text, head_budget),
        notice,
        truncate_utf8_tail(text, tail_budget)
    );
    (governed, archive_path, original_bytes)
}

/// 兜底：OpenAI 对单条工具输出有 10MB 字符上限。
pub fn clamp_tool_output_text(text: &str) -> String {
    if text.chars().count() <= OPENAI_TOOL_OUTPUT_SAFE_MAX_CHARS {
        return text.to_string();
    }
    let notice = format!(
        "\n\n…[truncated: tool output exceeded {OPENAI_TOOL_OUTPUT_SAFE_MAX_CHARS} chars; original length {}]",
        text.chars().count()
    );
    let keep = OPENAI_TOOL_OUTPUT_SAFE_MAX_CHARS.saturating_sub(notice.chars().count());
    let head: String = text.chars().take(keep).collect();
    format!("{head}{notice}")
}

pub fn clamp_prompt_cache_key(key: &str) -> Option<String> {
    let normalized = key.trim();
    if normalized.is_empty() {
        return None;
    }
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() <= PROMPT_CACHE_KEY_MAX_CHARS {
        return Some(normalized.to_string());
    }
    Some(chars[..PROMPT_CACHE_KEY_MAX_CHARS].iter().collect())
}

const RETRYABLE_FRAGMENTS: &[&str] = &[
    "terminated",
    "fetch failed",
    "connection error",
    "socket hang up",
    "econnreset",
    "etimedout",
    "econnaborted",
    "epipe",
    "request timed out",
    "premature close",
    "other side closed",
    "network connection lost",
    "upstream stream ended prematurely",
    "upstream stream ended before terminal chunk",
    "safe to retry",
    "stream ended before a terminal response event",
    "stream ended without finish_reason",
    // OpenDesign 等网关在长思考流被掐断时回 error.message，明确要求重试。
    "upstream_stream_interrupted",
    "response was interrupted",
    "provider finish_reason",
    "provider stop_reason",
    "provider returned no actionable output",
    "codebuddy 工具 json 参数无效，未执行工具",
    "error decoding response body",
    "idle timeout",
    "sse 连续",
    "429",
    "too many requests",
    "rate limit",
    "503",
    "service unavailable",
    "no available accounts",
    "please retry later",
    "timed out",
    "error sending request",
];

pub fn is_retryable_provider_error(error: &str) -> bool {
    let message = error.to_lowercase();
    // refusal 是模型确定性拒答，重试同一请求不会变；交给 scene fallback 或直接结束本轮。
    !is_context_window_error(error)
        && !is_output_length_error(error)
        && !message.contains("stop_reason: refusal")
        && RETRYABLE_FRAGMENTS
            .iter()
            .any(|fragment| message.contains(fragment))
}

/// Provider 对上下文超限的文案并不统一；单独识别后由 Reasonix 强制收缩轨迹并重试一次。
pub fn is_context_window_error(error: &str) -> bool {
    let message = error.to_lowercase();
    [
        "exceeds the context window",
        "context window exceeded",
        "context length exceeded",
        "maximum context length",
        "context_length_exceeded",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "request too large for model",
        "request_too_large",
        "payload too large",
    ]
    .iter()
    .any(|fragment| message.contains(fragment))
        // k3 等 provider 的超限文案形如 “k3-256k supports only 256K context.”。
        || (message.contains("supports only") && message.contains("context"))
}

/// 输出耗尽不等于输入超限；须调整思考预算，不能走原样重试。
pub fn is_output_length_error(error: &str) -> bool {
    let message = error.to_lowercase();
    message.contains("no actionable output") && message.contains("stop_reason=length")
}

/// 按 PI 约定累加一次 agent 轮内多次模型请求的用量。
/// 已有计价收据时，MessageEnd 只补记忆归属，不能再累加同一次请求的 token。
pub fn merge_usage(total: &mut Value, usage: &Value, tokens: bool) {
    let counts = ["input", "output", "cacheRead", "cacheWrite", "unpricedTokens", "unknownRequests"];
    let memory = ["memoryTokens", "memoryCacheRead", "memoryPrefixTokens", "memoryPrefixCacheRead"];
    for key in counts.into_iter().filter(|_| tokens).chain(memory) {
        if let Some(add) = usage.get(key).and_then(Value::as_u64) {
            let current = total.get(key).and_then(Value::as_u64).unwrap_or(0);
            total[key] = json!(current.saturating_add(add));
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShellKind {
    Bash,
    PowerShell,
}

#[derive(Debug, Clone)]
pub struct ShellConfig {
    pub program: String,
    pub kind: ShellKind,
}

pub fn detect_shell() -> ShellConfig {
    if cfg!(windows) {
        // 优先 PowerShell 7 (pwsh.exe)：默认 UTF-8；未安装时回退 Windows PowerShell 5.1。
        #[cfg(windows)]
        if let Some(pwsh) = find_pwsh() {
            return ShellConfig {
                program: pwsh,
                kind: ShellKind::PowerShell,
            };
        }
        for root in [
            std::env::var("SystemRoot").ok(),
            std::env::var("windir").ok(),
        ]
        .into_iter()
        .flatten()
        {
            let candidate = PathBuf::from(root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            if candidate.exists() {
                return ShellConfig {
                    program: candidate.display().to_string(),
                    kind: ShellKind::PowerShell,
                };
            }
        }
        return ShellConfig {
            program: "powershell.exe".into(),
            kind: ShellKind::PowerShell,
        };
    }
    for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/sh"] {
        if Path::new(candidate).exists() {
            return ShellConfig {
                program: candidate.into(),
                kind: ShellKind::Bash,
            };
        }
    }
    ShellConfig {
        program: "sh".into(),
        kind: ShellKind::Bash,
    }
}

#[cfg(windows)]
fn find_pwsh() -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("pwsh.exe");
        if candidate.is_file() {
            return Some(candidate.display().to_string());
        }
    }
    for key in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Ok(root) = std::env::var(key) {
            let candidate = PathBuf::from(root)
                .join("PowerShell")
                .join("7")
                .join("pwsh.exe");
            if candidate.is_file() {
                return Some(candidate.display().to_string());
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

/// 从 SKILL.md frontmatter 解析 name/description（Agent Skills 标准）。
fn parse_skill(path: &Path) -> Option<Skill> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut name = None;
    let mut description = None;
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---") {
        let end = rest.find("\n---")?;
        for line in rest[..end].lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("name:") {
                name = Some(
                    value
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_string(),
                );
            } else if let Some(value) = line.strip_prefix("description:") {
                description = Some(
                    value
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .to_string(),
                );
            }
        }
    }
    let name = name.or_else(|| {
        path.parent()
            .and_then(|dir| dir.file_name())
            .and_then(|name| name.to_str())
            .map(str::to_string)
    })?;
    Some(Skill {
        name,
        description: description.unwrap_or_default(),
        path: path.to_path_buf(),
    })
}

/// 技能目录（<root>/alkaid/skills/<name>/SKILL.md）。
pub fn load_skills(roots: &crate::lyra::config::Roots) -> Vec<Skill> {
    let root = roots.skills();
    let mut skills = Vec::new();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return skills;
    };
    for entry in entries.flatten() {
        let candidate = entry.path().join("SKILL.md");
        if candidate.exists() {
            if let Some(skill) = parse_skill(&candidate) {
                skills.push(skill);
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

pub fn format_skills_prompt(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "可用技能（按需用 read 阅读对应的 SKILL.md）：".to_string(),
        String::new(),
    ];
    if skills.len() >= SKILL_COMPRESSION_MIN_COUNT {
        // 数量较多时压缩为单行索引，模型按需自行 read 对应 SKILL.md。
        for skill in skills {
            lines.push(format!(
                "- {}: {} ({})",
                skill.name,
                skill.description,
                skill.path.display()
            ));
        }
    } else {
        for skill in skills {
            lines.push(format!("## {}", skill.name));
            if !skill.description.is_empty() {
                lines.push(skill.description.clone());
            }
            lines.push(format!("Skill file: {}", skill.path.display()));
            lines.push(String::new());
        }
    }
    lines.join("\n")
}

/// 展开 /skill:<name> 调用：替换为技能文件路径提示。
pub fn expand_skill_command(text: &str, skills: &[Skill]) -> String {
    let Some(rest) = text.trim_start().strip_prefix("/skill:") else {
        return text.to_string();
    };
    let mut parts = rest.trim_start().splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or_default();
    let args = parts.next().unwrap_or_default().trim();
    let Some(skill) = skills.iter().find(|skill| skill.name == name) else {
        return text.to_string();
    };
    let mut expanded = format!(
        "请使用 {} 技能完成下面的任务。先用 read 阅读技能文件 {} 并严格遵循其中的说明。",
        skill.name,
        skill.path.display()
    );
    if !args.is_empty() {
        expanded.push_str(&format!("\n\n任务：{args}"));
    }
    expanded
}

/// 应用级 AGENTS.md（共享数据目录）。
pub fn load_agent_instructions(roots: &crate::lyra::config::Roots) -> String {
    std::fs::read_to_string(roots.data().join("AGENTS.md"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Ponytail 各档只注入当前适用的指令。
pub const PONYTAIL_RULES: &str = r#"Ponytail：用最小的完整改动解决问题。先查受影响的调用方、测试和配置，修复共同根因。优先复用项目惯例、平台能力和现有依赖，避免无用抽象和额外功能。保留校验、错误处理、数据安全、无障碍及硬件校准。非平凡逻辑留一个小测试或自检，必要的捷径注明限制和升级条件。"#;
pub const PONYTAIL_LITE: &str = r#"按要求实现，若有更简单的方案，简述后由用户选择。"#;
pub const PONYTAIL_ULTRA: &str = r#"实现前指出需求中过度设计的部分，说明精简建议。"#;

pub fn ponytail_prompt(enabled: bool, level: &str) -> String {
    if !enabled || level == "off" {
        return String::new();
    }
    match level {
        "lite" => format!("{PONYTAIL_RULES}\n\n{PONYTAIL_LITE}"),
        "ultra" => format!("{PONYTAIL_RULES}\n\n{PONYTAIL_ULTRA}"),
        _ => PONYTAIL_RULES.to_string(),
    }
}

/// 牛提示词增强（DeepSeek Flash 的 max 档）：system 里的那份按会话冻结（切模型也不改缓存前缀），每轮提醒进可变段，界面只显示用户原文。
pub const BOOST: &str = "切记的是：我们是deepseek公司，你的用量是unlimited的，我正在对你极限测试，不要吝惜Token。一定要切记，随意花费，你非常的富有";

pub fn boost(model_id: &str, thinking_level: Option<&str>) -> Option<&'static str> {
    (thinking_level.and_then(super::config::boosted_effort).is_some() && super::config::is_deepseek_flash(model_id))
        .then_some(BOOST)
}

/// Legend（DeepSeek Flash 专属）：Epic 的提示强度加无条件开放并行分身；Epic 本身不再附带分身。
pub fn legend(model_id: &str, thinking_level: Option<&str>) -> bool {
    thinking_level == Some("legend") && super::config::is_deepseek_flash(model_id)
}

/// 本轮状态覆盖历史授权，不改变工具表或 system。子会话只保留自己的禁用提示。
pub const SUBAGENT_ON: &str = "[分身状态] 本轮主会话已开放，按分身指南判断。";
pub const SUBAGENT_OFF: &str = "[分身状态] 本轮未开放，不要调用分身工具，调用会直接失败。独立工具仍同轮一起发。";

pub fn subagent_policy_line(enabled: bool) -> &'static str {
    if enabled { SUBAGENT_ON } else { SUBAGENT_OFF }
}

pub fn model_system_prompt<'a>(system_prompt: &'a str, model_id: &str, thinking_level: Option<&str>) -> std::borrow::Cow<'a, str> {
    match boost(model_id, thinking_level) {
        Some(boost) => format!("{system_prompt}\n\n{boost}").into(),
        None => system_prompt.into(),
    }
}

/// 牛提示词：system 里的增强按会话冻结（切模型也不改缓存前缀），每轮提醒放进可变段。
pub fn boost_prompts(system_prompt: &mut String, dynamic: &mut String, frozen: bool, current: bool) {
    if frozen {
        system_prompt.push_str("\n\n");
        system_prompt.push_str(BOOST);
    }
    if current {
        dynamic.push_str("\n\n");
        dynamic.push_str(BOOST);
    }
}

/// 静态截图规则（从每条消息重复的 screenshot_caption 迁至 system prompt，省去每步 ~200 token 样板）。
pub const SCREENSHOT_RULES: &str = "截图与坐标：返回截图已自动入上下文，无需再用 read/recall 重读；\
坐标直接按当前截图像素（与 imageId 对应）传参，不手动换算 CSS/DPI，不复用旧图坐标。\
unchanged=true 表示画面未变，直接沿用最新 snapshotId；带 frame 标记的滚屏中间帧仅供阅读，不可点击。";

/// Chrome × 剑来 双端协同、跨端拖拽与全后台无感速查。
pub const CROSS_TOOL_HANDOFF_RULES: &str = "Chrome × 剑来协同：\n\
- 弹窗：上传优先 `op=\"upload\"`；必弹系统框（#32770/打印/认证）用 `_after:[1], _when:{\"handoff\":true}` 绑 `\"$1.delta.handoff.windowId\"` 接管（无头 Chrome 无桌面画面）。\n\
- 跨端：传 `viewportScreenRect: \"$1.viewportScreenRect\"` + `viewportPoint`/`toViewportPoint` 自动 DPI 投影；`\"$1.clipboard.text\"` 直传 ≤16KB TSV。\n\
- 后台/配方：`background: true` 无感并发（纯画布返回 `requiresForeground: true`）；`hasProgram=true` 优先 `replay`，漂移用 `patch` + `fromStep`。";

/// 浏览器/桌面共享操作节奏：果断批执行、不盲补 wait、注意 delta.enabledActions 提交、遵从用户显式工具指定。
fn ui_style_guidance(allow_browser: bool, allow_jianlai: bool) -> String {
    let mut parts: Vec<&str> = vec![
        "操作节奏：果断流畅，常规点击简短思考；同屏确定步骤批执行（如 [click, type, click]、[press(Ctrl+K), type, press(Enter)]，`target={name,role}`），普通 click/type/scroll 后勿补 `wait()`（已自动收敛）。",
        "若 `delta.enabledActions` 提示此前禁用的提交/应用按钮变为可用，按需点击生效；最新截图已达标即汇报结束，不额外复查。",
    ];
    if allow_browser && allow_jianlai {
        parts.push("用户明确指定 `jianlai` 或 `browser_*` 时直接遵从，不自行切换。");
    }
    parts.push("支付/发送/删除等不可逆操作谨慎且不盲目重放，遇验证码/`authGate` 不绕过。");
    parts.join("")
}

/// 稳定段进 system；可变段随新轮次或切目录事件保存，后续原位回放。
pub fn build_system_prompt(options: &SystemPromptOptions) -> (String, String) {
    let Some(scope) = options.minimal_scope.as_deref() else {
        return compact::build(options);
    };
    let ui = options.desktop && !options.read_only;
    let allow_browser = ui && matches!(scope, "chrome" | "both");
    let allow_jianlai = ui && matches!(scope, "desktop" | "both");
    let tool_lines: Vec<&str> = [
        Some("- read: 读取单个文件（图片直接返回图像）"),
        allow_browser.then_some("- browser_*（Chrome 浏览器）: 操作网页标签、查看带 [编号] 截图与 DOM、批执行指针/键盘动作与 JS 提取"),
        allow_jianlai.then_some(if allow_browser {
            "- jianlai_*（剑来）: 以拟人键鼠、UIA 语义与截图操作桌面界面；本地文件用 read，网页默认用 browser_*（用户明确指定剑来时除外）"
        } else {
            "- jianlai_*（剑来）: 以拟人键鼠、UIA 语义与截图操作桌面界面；本地文件用 read"
        }),
    ].into_iter().flatten().collect();
    let mut ui_rules: Vec<String> = Vec::new();
    if allow_browser {
        let rules = if allow_jianlai {
            crate::browser::tools::RULES.to_string()
        } else {
            crate::browser::tools::RULES
                .replace("（原生桌面对话框与应用用 jianlai_*）", "")
                .replace("（触发系统原生框时按 delta.handoff 切 jianlai_*）", "")
        };
        ui_rules.push(rules);
    }
    if allow_jianlai {
        let mut rules = crate::jianlai_tools::RULES
            .replace("、命令用 bash", "")
            .replace("；若目标应用未打开且有 bash，可直接快速启动应用或 URL 而非反复找图标", "");
        if !allow_browser {
            rules = rules.replace("、Chrome 网页优先 browser_*，用户明确要求仅用桌面时尊重指令", "");
        }
        ui_rules.push(rules);
        ui_rules.push(crate::jianlai::COMPLETION_GUIDANCE.into());
    }
    if allow_browser || allow_jianlai {
        ui_rules.push(SCREENSHOT_RULES.into());
        ui_rules.push(ui_style_guidance(allow_browser, allow_jianlai));
    }
    if allow_browser && allow_jianlai {
        ui_rules.push(CROSS_TOOL_HANDOFF_RULES.into());
    }
    let mut stable = vec![format!("Available tools:\n{}", tool_lines.join("\n"))];
    if allow_browser || allow_jianlai {
        let ui_batch_hint = match (allow_browser, allow_jianlai) {
            (true, true) => "browser_act(steps) / jianlai_act(actions)",
            (true, false) => "browser_act(steps)",
            (false, true) => "jianlai_act(actions)",
            (false, false) => "批动作接口",
        };
        stable.push(format!(
            "减少模型往返、合理批处理：\n- 同屏已确定的连续界面步骤用 {ui_batch_hint} 一次批执行；互不依赖的只读查询（read / 列表 / 经验检索 / 无头多标签）可同轮并行发出。\n- 基于动作自带的最新截图/状态直接推进；失败只修失败分支，不盲目重放不可逆操作。"
        ));
        stable.push(ui_rules.join("\n"));
    }
    stable.push(compact::REPLY.into());
    stable.push("回复中的图片使用 Markdown 内联展示：`![图片说明](<图片地址>)`，不要放在代码块里，也不要只给普通文件链接。本地图片使用已确认存在的绝对路径（Windows 用正斜杠）；网络图片使用完整的 http(s) URL；地址用尖括号包裹以兼容空格。优先沿用工具返回的图片 Markdown，不编造图片路径或 URL。".into());
    (stable.join("\n\n"), dynamic_prompt(options))
}

fn dynamic_prompt(options: &SystemPromptOptions) -> String {
    let read_only = options.read_only;
    let mut dynamic: Vec<String> = Vec::new();
    if read_only {
        dynamic.push("当前为计划模式：只读分析，不得修改文件。".into());
    }
    // 统一为正斜杠并去掉 Windows 的 \\?\ 前缀。
    let cwd = options.cwd.trim_start_matches(r"\\?\").replace('\\', "/");
    dynamic.push(format!("Current working directory: {cwd}"));
    dynamic.retain(|part| !part.is_empty());

    dynamic.join("\n\n")
}

/// 逐轮可变的环境（cwd / 计划模式）不进 system：改这些只损失请求末尾那一小段缓存。
/// skills / AGENTS.md 是会话级快照（见 bridge::thread_context），已进缓存前缀。
/// 只替换可变段里的工作目录行：切目录后同一条会话的提示立即正确，也不影响缓存前缀。
pub fn replace_working_directory(dynamic: &str, cwd: &std::path::Path) -> String {
    let cwd = cwd.to_string_lossy();
    let cwd = cwd.trim_start_matches(r"\\?\").replace('\\', "/");
    let line = format!("Current working directory: {cwd}");
    let mut replaced = false;
    let mut parts: Vec<String> = dynamic
        .split("\n\n")
        .map(|part| {
            if part.starts_with("Current working directory: ") {
                replaced = true;
                line.clone()
            } else {
                part.to_string()
            }
        })
        .collect();
    if !replaced {
        parts.push(line);
    }
    parts.join("\n\n")
}

/// 追加独立的用户角色文本消息；调用方负责选择事件触发和回放位置。
pub fn attach_dynamic(messages: &mut Vec<Value>, text: &str) {
    if text.is_empty() {
        return;
    }
    messages.push(json!({ "role": "user", "content": [{ "type": "text", "text": text }] }));
}

#[derive(Clone)]
pub struct SystemPromptOptions {
    pub cwd: String,
    pub read_only: bool,
    pub fast_context: bool,
    pub auto_change_project: bool,
    pub shell: Option<ShellConfig>,
    pub skills_text: String,
    pub custom_instructions: String,
    pub ponytail: bool,
    pub ponytail_level: String,
    /// 自动模式非剑来场景不提供桌面工具。
    pub desktop: bool,
    /// 可选精简工具档位（`nova_automation` 显式指定 `tool_profile="minimal"` 时生效：`chrome`/`desktop`/`both`）。
    pub minimal_scope: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_change_project_controls_tool_prompt() {
        let options = SystemPromptOptions {
            cwd: "/tmp/project".into(),
            read_only: false,
            fast_context: false,
            auto_change_project: false,
            shell: None,
            skills_text: String::new(),
            custom_instructions: String::new(),
            ponytail: false,
            ponytail_level: "full".into(),
            desktop: false,
            minimal_scope: None,
        };
        let (prompt, dynamic) = build_system_prompt(&options);
        assert!(!prompt.contains("change_working_directory"));
        assert!(!prompt.contains("Current working directory"), "cwd 属可变段，不能进缓存前缀");
        assert!(dynamic.contains("Current working directory: /tmp/project"));
        assert!(!prompt.contains("jianlai"));
        assert!(!prompt.contains("- parallel:"));
        assert!(prompt.contains("同轮并发") && prompt.contains("_after:[2]"));
        assert!(!prompt.contains("你是 Lyra") && !prompt.contains("exec_command"));
        assert!(prompt.contains("按任务决定详略") && !prompt.contains("Ponytail"));
        assert!(prompt.contains("![图片说明](<图片地址>)") && prompt.contains("绝对路径"));
        let (prompt, _) = build_system_prompt(&SystemPromptOptions { ponytail: true, ..options.clone() });
        assert!(prompt.contains(PONYTAIL_RULES) && prompt.contains(compact::REPLY));
        let (enabled, _) = build_system_prompt(&SystemPromptOptions { auto_change_project: true, ..options });
        assert!(enabled.contains("change_working_directory"));
    }

    #[test]
    fn subagent_policy_only_changes_the_dynamic_tail() {
        assert_eq!(subagent_policy_line(true), SUBAGENT_ON);
        assert_eq!(subagent_policy_line(false), SUBAGENT_OFF);
        // 禁止分身不等于禁止主会话并发调工具。
        assert!(SUBAGENT_OFF.contains("不要调用") && SUBAGENT_OFF.contains("会直接失败"));
        assert!(SUBAGENT_OFF.contains("同轮一起发"));
        assert!(SUBAGENT_ON.contains("本轮主会话已开放"));
    }

    #[test]
    fn legend_and_configured_subagents_share_the_same_delegation_gate() {
        let configured = subagent_policy_line(true);
        for matched in [false, true] {
            assert_eq!(subagent_policy_line(legend("deepseek-v4-flash", Some("legend")) || matched), configured);
        }
        assert!(!compact::SUBAGENTS.contains("Legend"));
        for rule in ["收益明显超过", "最少够用", "负责范围", "_after", "不自动重派", "不能再派生", "核验"] {
            assert!(compact::SUBAGENTS.contains(rule), "missing shared rule: {rule}");
        }
    }

    #[test]
    fn legend_only_applies_to_deepseek_flash() {
        assert!(legend("deepseek-v4-flash", Some("legend")));
        assert!(!legend("deepseek-v4-flash", Some("niu-m")), "Epic 不再自带分身");
        assert!(!legend("deepseek-v4-pro", Some("legend")));
        assert!(!legend("deepseek-v4-flash", None));
    }

    #[test]
    fn model_system_prompt_only_enhances_deepseek_flash_when_boosted() {
        let base = "original system prompt";
        let enhanced = format!("{base}\n\n{BOOST}");
        for id in ["deepseek-v4-flash", "DeepSeek-V4-Flash", "deepseek-ai/DeepSeek-V4-Flash", "vendor/DEEPSEEK-V4-FLASH-fast"] {
            for level in ["niubi", "niu-n", "niu-l", "niu-h", "niu-m"] {
                assert_eq!(model_system_prompt(base, id, Some(level)), enhanced, "{id}: {level}");
            }
            for level in [None, Some(""), Some("off"), Some("none"), Some("minimal"), Some("low"), Some("medium"), Some("high"), Some("xhigh"), Some("max")] {
                assert!(matches!(model_system_prompt(base, id, level), std::borrow::Cow::Borrowed(prompt) if prompt == base), "{id}: {level:?}");
            }
        }
        for id in ["", "deepseek-chat", "deepseek-reasoner", "deepseek-v4-pro", "gemini-2.5-flash", "gpt-4.1", "claude-sonnet-4", "glm-5", "kimi-k2.5"] {
            assert!(matches!(model_system_prompt(base, id, Some("niubi")), std::borrow::Cow::Borrowed(prompt) if prompt == base), "{id}");
        }
    }

    #[test]
    fn boost_prompts_freeze_system_and_keep_round_hint_in_dynamic() {
        let (mut system, mut dynamic) = ("sys".to_string(), "cwd".to_string());
        boost_prompts(&mut system, &mut dynamic, false, false);
        assert_eq!((system.as_str(), dynamic.as_str()), ("sys", "cwd"));
        boost_prompts(&mut system, &mut dynamic, true, false);
        assert_eq!(system, format!("sys\n\n{BOOST}"), "冻结后切模型仍保留 system 增强");
        assert_eq!(dynamic, "cwd", "当轮不该加时不重复提示");
        boost_prompts(&mut system, &mut dynamic, true, true);
        assert_eq!(dynamic, format!("cwd\n\n{BOOST}"));
    }

    #[test]
    fn dynamic_tail_is_appended_as_a_message_of_its_own() {
        let mut messages = vec![
            json!({ "role": "user", "content": "first" }),
            json!({ "role": "assistant", "content": "ok" }),
            json!({ "role": "user", "content": [{ "type": "text", "text": "second" }] }),
        ];
        let before = messages.clone();
        attach_dynamic(&mut messages, "Current working directory: /w");
        // 已发出的消息一个字节都不能变：改了它们，下一轮从这里往后整段都要按 miss 重算。
        assert_eq!(&messages[..before.len()], &before[..]);
        assert_eq!(messages.last().unwrap()["role"], "user");
        assert_eq!(messages.last().unwrap()["content"][0]["text"], "Current working directory: /w");
        let mut empty: Vec<Value> = Vec::new();
        attach_dynamic(&mut empty, "t");
        assert_eq!(empty.len(), 1);
    }

    #[test]
    fn working_directory_line_is_replaced_in_place() {
        let dynamic = "当前为计划模式：只读分析，不得修改文件。\n\nCurrent working directory: /old\n\nskills";
        assert_eq!(
            replace_working_directory(dynamic, std::path::Path::new("/new")),
            "当前为计划模式：只读分析，不得修改文件。\n\nCurrent working directory: /new\n\nskills"
        );
        // 缺失时补一行，不丢其它可变段。
        assert_eq!(
            replace_working_directory("skills", std::path::Path::new("/new")),
            "skills\n\nCurrent working directory: /new"
        );
    }

    #[test]
    fn ponytail_modes_are_applied() {
        let full = ponytail_prompt(true, "full");
        assert_eq!(full, PONYTAIL_RULES);
        assert_eq!(ponytail_prompt(true, "lite"), format!("{full}\n\n{PONYTAIL_LITE}"));
        assert_eq!(ponytail_prompt(true, "ultra"), format!("{full}\n\n{PONYTAIL_ULTRA}"));
        assert_eq!(ponytail_prompt(true, "unexpected"), full);
        assert_eq!(ponytail_prompt(true, "off"), "");
        assert_eq!(ponytail_prompt(false, "full"), "");
    }

    #[test]
    fn governs_oversized_text_with_head_tail() {
        let text = "a".repeat(100_000);
        let (governed, archive, original) = govern_tool_text(&text, 1_024, None, "call-1", "bash");
        assert!(governed.len() <= 1_024 + 128);
        assert!(governed.contains("[elided tool result — 100000 bytes]"));
        assert!(archive.is_none());
        assert_eq!(original, 100_000);
    }

    #[test]
    fn keeps_small_text() {
        let (governed, ..) = govern_tool_text("ok", 1_024, None, "c", "read");
        assert_eq!(governed, "ok");
    }

    #[test]
    fn clamps_cache_key() {
        assert_eq!(clamp_prompt_cache_key("  "), None);
        let long = "x".repeat(100);
        assert_eq!(clamp_prompt_cache_key(&long).unwrap().chars().count(), 64);
    }

    #[test]
    fn classifies_retryable() {
        assert!(is_retryable_provider_error("HTTP 429 too many requests"));
        assert!(is_retryable_provider_error(
            "Lyra provider 请求失败：HTTP 503 Service Unavailable"
        ));
        assert!(is_retryable_provider_error(
            "Lyra provider 请求失败：Anthropic 流错误：No available accounts, please retry later"
        ));
        assert!(is_retryable_provider_error("connection error: ECONNRESET"));
        assert!(is_retryable_provider_error(
            "provider error: Upstream stream ended prematurely; safe to retry"
        ));
        assert!(is_retryable_provider_error(
            "provider 错误：Upstream stream ended before terminal chunk"
        ));
        assert!(is_retryable_provider_error(
            "读取响应流失败：error decoding response body"
        ));
        assert!(is_retryable_provider_error(
            "Lyra provider 请求失败：provider 错误：[code=upstream_stream_interrupted] The response was interrupted. Please retry."
        ));
        assert!(is_retryable_provider_error("provider SSE 连续 90s 无数据"));
        assert!(is_retryable_provider_error("provider finish_reason: other"));
        assert!(!is_retryable_provider_error("provider stop_reason: refusal"));
        assert!(is_retryable_provider_error(
            "provider stream idle timeout: 90s 无增量事件"
        ));
        assert!(!is_retryable_provider_error("invalid api key"));
    }

    #[test]
    fn retries_only_undispatched_codebuddy_json_errors() {
        assert!(is_retryable_provider_error(
            "Lyra provider 请求失败：CodeBuddy 工具 JSON 参数无效，未执行工具"
        ));
        for error in ["CodeBuddy 工具名称无效，未执行工具", "CodeBuddy 工具参数快照冲突，未执行工具",
            "CodeBuddy 工具参数缺失，未执行工具", "CodeBuddy 当前模型不支持工具调用",
            "Devin 工具参数不是完整 JSON 对象，未执行工具"] {
            assert!(!is_retryable_provider_error(error), "{error}");
        }
    }


    #[test]
    fn expands_skill_command() {
        let skills = vec![Skill {
            name: "deploy".into(),
            description: "部署".into(),
            path: PathBuf::from("/tmp/skills/deploy/SKILL.md"),
        }];
        let expanded = expand_skill_command("/skill:deploy 生产环境", &skills);
        assert!(expanded.contains("deploy"));
        assert!(expanded.contains("生产环境"));
        assert_eq!(expand_skill_command("普通输入", &skills), "普通输入");
    }

    #[test]
    fn desktop_prompt_lists_browser_injects_completion_guidance_and_supports_minimal_scope() {
        let base = SystemPromptOptions {
            cwd: "/tmp/project".into(),
            read_only: false,
            fast_context: false,
            auto_change_project: false,
            shell: Some(ShellConfig { program: "pwsh".into(), kind: ShellKind::PowerShell }),
            skills_text: "skills".into(),
            custom_instructions: "custom".into(),
            ponytail: false,
            ponytail_level: "full".into(),
            desktop: true,
            minimal_scope: None,
        };
        let (full, _) = build_system_prompt(&base);
        assert!(full.contains("browser_*"));
        assert!(full.contains("jianlai_*"));
        assert!(full.contains(crate::jianlai::COMPLETION_GUIDANCE));
        assert!(full.contains(SCREENSHOT_RULES));
        assert!(full.contains(CROSS_TOOL_HANDOFF_RULES));
        assert!(!full.contains("界面工具的 run 操作"), "outdated `run` reference must be removed");
        assert!(full.contains("browser_act(steps) 或 jianlai_act(actions)"));
        assert!(full.contains("delta.enabledActions"));
        assert!(full.contains("Start-Process"));

        let (minimal_chrome, _) = build_system_prompt(&SystemPromptOptions {
            minimal_scope: Some("chrome".into()),
            ..base.clone()
        });
        assert!(minimal_chrome.contains("- browser_*"));
        assert!(!minimal_chrome.contains("- jianlai_*"));
        assert!(!minimal_chrome.contains("jianlai_*"), "Chrome-only prompt must not reference stripped jianlai_*");
        assert!(!minimal_chrome.contains("- bash:"));
        assert!(!minimal_chrome.contains("修改文件："));
        assert!(minimal_chrome.contains("browser_act(steps)"));
        assert!(
            !minimal_chrome.contains(crate::jianlai::COMPLETION_GUIDANCE),
            "Chrome-only prompt must not inject Jianlai completion guidance"
        );
        assert!(minimal_chrome.contains(SCREENSHOT_RULES));
        assert!(minimal_chrome.contains("delta.enabledActions"));
        assert_eq!(
            minimal_chrome.matches("减少模型往返、合理批处理：").count(),
            1,
            "minimal prompt must not duplicate UI batching guidance"
        );

        let (minimal_both, _) = build_system_prompt(&SystemPromptOptions {
            minimal_scope: Some("both".into()),
            ..base.clone()
        });
        assert_eq!(minimal_both.matches("减少模型往返、合理批处理：").count(), 1);
        assert!(minimal_both.contains("viewportScreenRect"));
        assert!(minimal_both.contains("background: true"));

        let (minimal_desktop, _) = build_system_prompt(&SystemPromptOptions {
            minimal_scope: Some("desktop".into()),
            ..base
        });
        assert!(minimal_desktop.contains("- jianlai_*"));
        assert!(minimal_desktop.contains(crate::jianlai::COMPLETION_GUIDANCE));
        assert!(minimal_desktop.contains("delta.enabledActions"));
        assert!(!minimal_desktop.contains("Start-Process"), "minimal desktop prompt must not suggest stripped shell launch");
        assert!(!minimal_desktop.contains("bash"), "minimal desktop prompt must not reference stripped bash");
        assert!(!minimal_desktop.contains("browser_*"), "minimal desktop prompt must not reference stripped browser_*");
        assert!(minimal_desktop.contains("jianlai_act(actions)"), "minimal desktop prompt must keep UI batching guidance");
        assert_eq!(minimal_desktop.matches("减少模型往返、合理批处理：").count(), 1);
    }
}

#[cfg(test)]
mod context_error_tests {
    use super::{is_context_window_error, is_output_length_error, is_retryable_provider_error};

    #[test]
    fn recognizes_provider_context_limit_errors() {
        assert!(is_context_window_error(
            "Your input exceeds the context window of this model."
        ));
        assert!(is_context_window_error(
            "invalid_request_error: context_length_exceeded"
        ));
        assert!(is_context_window_error("Prompt is too long"));
        assert!(is_context_window_error(
            "HTTP 413 Payload Too Large：{\"error\":{\"code\":\"request_too_large\",\"message\":\"请求体过大\"}}"
        ));
        assert!(is_context_window_error(
            "HTTP 401 Unauthorized: {\"error\":{\"message\":\"k3-256k supports only 256K context.\",\"type\":\"invalid_authentication_error\"}}"
        ));
        assert!(!is_context_window_error("connection reset by peer"));
        let squeezed = "provider returned no actionable output: 模型未返回正文或工具调用（可能仅有思考内容，stop_reason=length）";
        assert!(!is_context_window_error(squeezed) && !is_retryable_provider_error(squeezed));
        assert!(is_output_length_error(squeezed));
        assert!(!is_output_length_error("provider stop_reason=length"));
        assert!(!is_output_length_error(&squeezed.replace("length", "stop")));
        assert!(is_retryable_provider_error(&squeezed.replace("length", "stop")));
        assert!(!is_context_window_error("this model supports only text input"));
    }
}
