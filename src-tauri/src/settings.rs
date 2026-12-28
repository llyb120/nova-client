use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// 默认中转服务地址。relay_server 为空时回退到它；空字符串表示必须用户自填。
pub const DEFAULT_RELAY_SERVER: &str = "";

/// 新建会话 / 会话页快捷键：一键切到指定项目或模型、快速新会话、插入文本。
/// Esc 终止回合为内置行为，不作为可配置项。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionShortcut {
    pub id: String,
    /// 规范化按键，如 Ctrl+1 / Alt+P。
    pub keys: String,
    /// selectProject | selectModel | newSession | openUnread | insertText
    pub action: String,
    /// 项目绝对路径、`<agentKind>:<modelId>` / roam 编码，或 insertText 文本；newSession 可为空。
    pub target: String,
}

fn deserialize_session_shortcuts<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SessionShortcut>, D::Error> {
    let mut shortcuts = Vec::<SessionShortcut>::deserialize(deserializer)?;
    shortcuts.retain(|shortcut| matches!(shortcut.action.as_str(),
        "selectProject"
            | "selectModel"
            | "newSession"
            | "openUnread"
            | "insertText"
            | "closeTab"
            | "reopenClosedTab"
            | "nextTab"
            | "prevTab"
            | "openAllSessions"
            | "openProjects"
    ));
    Ok(shortcuts)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelTarget {
    pub agent_kind: String,
    /// 空 = 该后端默认模型。
    pub model: String,
}

/// Coding 只用于兼容旧记录；新设置只开放轻量与电脑操控。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    Lightweight,
    Coding,
    Computer,
}

impl Scene {
    pub const CONFIGURABLE: [Scene; 2] = [Scene::Lightweight, Scene::Computer];
    pub const ALL: [Scene; 3] = [Scene::Lightweight, Scene::Coding, Scene::Computer];

    pub fn key(self) -> &'static str {
        match self {
            Scene::Lightweight => "lightweight",
            Scene::Coding => "coding",
            Scene::Computer => "computer",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scene::Lightweight => "轻量化",
            Scene::Coding => "编码",
            Scene::Computer => "剑来",
        }
    }

    /// 适用条件，给模型判断是否转交。
    pub fn when(self) -> &'static str {
        match self {
            Scene::Lightweight => "简单问答、整理总结、标题摘要等轻量事务",
            Scene::Coding => "需要写代码、改仓库、调试或运行构建测试",
            Scene::Computer => "需要实际操控桌面应用或浏览器（点击、输入、截屏取证）；用户只是发来图片不算",
        }
    }

    /// 接受 key 或中文名。
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL.into_iter().find(|s| s.key().eq_ignore_ascii_case(value) || s.label() == value || (s == &Scene::Computer && value == "电脑操控"))
    }
}

/// 每个场景一个有序模型列表：按顺序取第一个可用的，失效时切换下一个。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SceneModels {
    pub lightweight: Vec<ModelTarget>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub coding: Vec<ModelTarget>,
    pub computer: Vec<ModelTarget>,
}

impl SceneModels {
    pub fn get(&self, scene: Scene) -> &[ModelTarget] {
        match scene {
            Scene::Lightweight => &self.lightweight,
            Scene::Coding => &self.coding,
            Scene::Computer => &self.computer,
        }
    }

    /// 请求失败的模型自动降到场景列表末尾（用户可在设置里改回）；返回顺序是否变化。
    pub fn demote(&mut self, scene: Scene, model: &str) -> bool {
        let list = match scene {
            Scene::Lightweight => &mut self.lightweight,
            Scene::Coding => &mut self.coding,
            Scene::Computer => &mut self.computer,
        };
        let Some(index) = list.iter().position(|t| t.agent_kind.trim() == "lyra" && t.model.trim() == model.trim()) else { return false };
        if index + 1 == list.len() {
            return false;
        }
        let target = list.remove(index);
        list.push(target);
        true
    }

    /// 先决条件：两个可配置场景都至少配置一个模型。
    pub fn ready(&self) -> bool {
        Scene::CONFIGURABLE.into_iter().all(|scene| !self.get(scene).is_empty())
    }
}

/// 上下文检索模式：none（默认）= 不注入工具，fast = 轻量模型一次查询 + 本地完整上下文。
/// 高级设置项，默认关。仅 "fast" 字面量视为开启；旧值 super/非法值在加载时迁移回 none。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContextRetrievalMode {
    #[default]
    None,
    #[serde(other)]
    Fast,
}

impl ContextRetrievalMode {
    // 兼容持久化的旧值（如 super）：#[serde(other)] 会把无法识别的变体反序列化为 Fast。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Fast => "fast",
        }
    }
}

/// Lyra 上下文压缩方式：acp = 模型主动 compress（默认），legacy = 旧的自动摘要折叠。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ContextCompaction {
    Legacy,
    #[default]
    #[serde(other)]
    Acp,
}

impl ContextCompaction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acp => "acp",
            Self::Legacy => "legacy",
        }
    }
}

/// Lyra 工具调度器：
/// - `default`：原始原生工具并发 + `_after`/`_when`/`_bind` 依赖图调度（默认）
/// - `ctf`：编译态事务流（Compiled Transaction Flow）微内核调度器
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LyraScheduler {
    Ctf,
    #[default]
    #[serde(other)]
    Default,
}

fn default_true() -> bool {
    true
}

/// 文件侧栏模式缺省为「文件」：旧配置只存了宽度时不能变成空字符串。
fn default_workspace_mode() -> String {
    "files".into()
}
fn default_powershell_utf8() -> bool {
    true
}
fn default_antigravity_path() -> String {
    "agy".into()
}
fn default_terminal_font_size() -> u16 {
    13
}

/// 侧边栏右键自定义终端菜单模式。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TerminalMenuMode {
    #[default]
    Command,
    Antigravity,
    Devin,
    Codex,
}

impl TerminalMenuMode {
    pub fn is_command(&self) -> bool {
        matches!(self, Self::Command)
    }
}

/// 外观 → 文件侧栏的全局偏好（跨机器同步；开合状态按会话记，不在这里）。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceLayoutPrefs {
    /// 侧栏宽度比例（0–0.7）；None = 自动（默认 480 px）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_ratio: Option<f64>,
    #[serde(default = "default_true")]
    pub minimap: bool,
    #[serde(default = "default_true")]
    pub soft_wrap: bool,
    /// layout / files / artifacts / git / browser / context / memory
    #[serde(default = "default_workspace_mode")]
    pub mode: String,
}

impl WorkspaceLayoutPrefs {
    pub const MODES: [&'static str; 7] = [
        "layout", "files", "artifacts", "git", "browser", "context", "memory",
    ];

    /// 越界宽度与未知 mode 归一化，避免把前端脏数据写进 settings.json 又回推给对端。
    pub fn normalized(mut self) -> Self {
        self.width_ratio = self
            .width_ratio
            .filter(|ratio| ratio.is_finite() && *ratio > 0.0 && *ratio <= 0.7);
        if !Self::MODES.contains(&self.mode.as_str()) {
            self.mode = "files".into();
        }
        self
    }
}

/// 侧边栏右键自定义终端菜单项。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalMenuItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub mode: TerminalMenuMode,
    #[serde(default = "default_true")]
    pub bypass_permissions: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_account_id: Option<String>,
    pub command: String,
    /// 解除地区限制：该菜单项启动的 agy（直启或自定义命令里的 agy）改用补丁副本（原二进制不改动）。
    #[serde(default, skip_serializing_if = "crate::threads::is_false")]
    pub unlock_region: bool,
    pub shell: String,
    pub args: Vec<String>,
}

impl Default for TerminalMenuItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            mode: TerminalMenuMode::Command,
            bypass_permissions: true,
            model: String::new(),
            agy_account_id: None,
            codex_account_id: None,
            command: String::new(),
            unlock_region: false,
            shell: String::new(),
            args: Vec::new(),
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Devin CLI 可执行文件名或绝对路径（默认 devin，依赖 PATH；用于终端「Devin CLI」模式与模型列表读取）。
    pub devin_path: String,
    /// Codex CLI 可执行文件名或绝对路径（默认 codex，依赖 PATH；仅供终端 Codex CLI 与多账号管理使用）。
    #[serde(default = "default_codex_cli_path")]
    pub codex_cli_path: String,
    /// Lyra 本地 WorkBuddy provider 的安装目录或内置 CLI；空 = 自动发现。
    pub workbuddy_path: String,
    /// Windows 下为 agent shell 子进程注入无窗口 shim（保存后重启应用生效）
    pub windows_shell_shim_enabled: bool,
    /// PowerShell 输出按 UTF-8 捕获（Lyra 的 bash 工具注入一次性前缀，把控制台
    /// 输出切到 UTF-8），避免 GBK(cp936) 与 UTF-8 解码错配产生乱码。默认开启。
    #[serde(default = "default_powershell_utf8")]
    pub powershell_utf8_enabled: bool,
    /// 是否允许 Lyra 自动切换当前项目和工具工作目录；默认开启。
    pub auto_change_project_enabled: bool,
    /// Lyra 循环内推理预算：连续「只调工具、没解释、思考量大」的轮次自动降一档，
    /// 出错/截断/收尾立即回原档。默认关闭。
    #[serde(default)]
    pub effort_governor_enabled: bool,
    /// 实验性交错推理；只在支持协议的普通 Lyra 会话中识别结构化请求，不改变工具授权。
    #[serde(default)]
    pub interleaved_tools_enabled: bool,
    /// 未显式设置或配置值已废弃时使用原生调度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lyra_scheduler: Option<LyraScheduler>,
    /// 穿越世界线时间线时是否还原 checkpoint 中的工作目录文件。
    pub checkpoint_enabled: bool,
    /// 新会话默认模式（统一模式 build / plan，空 = 跟随 agent 默认；旧值 bypass 视同 build）
    pub default_mode: String,
    /// 场景模型：轻量化（标题/摘要/Stage/Meteor）、编码、剑来。
    pub scene_models: SceneModels,
    /// 打开文件用的编辑器命令（cursor / code / zed / windsurf 等，依赖 PATH）
    pub editor: String,
    pub terminal_shell: String,
    pub terminal_args: Vec<String>,
    /// 进入终端会话时默认自动执行的命令（留空仅打开 shell）。
    #[serde(default)]
    pub terminal_init_command: String,
    /// 终端字号（px）。
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: u16,
    /// 侧边栏右键自定义终端菜单项。
    #[serde(default)]
    pub terminal_menu_items: Vec<TerminalMenuItem>,
    /// 界面皮肤（标识见 src/themes.ts，空值从前端偏好迁移）
    pub theme: String,
    /// 简易模式（面向普通用户）：隐藏模型与项目选择器（统一临时目录与服务端模型）、按时间展示会话。
    #[serde(default)]
    pub simple_mode: bool,
    /// 会话历史展示方式（project / time）。
    pub history_display_mode: String,
    /// 团队/漫游中转服务地址（空 = 关闭团队/漫游功能）
    pub relay_server: String,
    /// 团队/漫游身份 token（永久，用以区分每个人；空 = 不连接中转站）
    pub relay_token: String,
    /// 归属的群组（逗号/空格分隔，可多个）。只有相同群组的人才能在在线名单里看到彼此；
    /// 空 = 默认群组（与其他同样未配置群组的人互相可见，向后兼容）。
    pub relay_groups: String,
    /// 是否启用团队 Skills（通过中转站按群组同步；仅在会话通过 /team:<name> 显式启用）。默认开启。
    #[serde(default = "default_true")]
    pub team_skills_enabled: bool,
    /// 允许其他 Nova 通过 Starlink 连接本机（用本机后端）。默认关闭。
    #[serde(default)]
    pub starlink_host_enabled: bool,
    /// 最近一次用过的 Starlink 中转地址（空 = 回退 relay_server）。
    #[serde(default)]
    pub starlink_server: String,
    /// 外观 → 文件侧栏的全局偏好；None = 旧版配置未写过。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_layout: Option<WorkspaceLayoutPrefs>,
    /// 旧版兼容字段，不用于启动或选择模型。
    #[serde(default)]
    pub auto_mode: bool,
    /// 新建会话模型选择器中收藏的模型，键格式为 `<agentKind>:<modelId>`。
    pub model_favorites: Vec<String>,
    /// 会话快捷键：按键一键切换项目或模型。
    #[serde(deserialize_with = "deserialize_session_shortcuts")]
    pub session_shortcuts: Vec<SessionShortcut>,
    /// Meteor 屏幕标注入口；开发实例运行时正式版自动让出触发权。
    pub meteor_enabled: bool,
    /// 全局组合键；空表示不设置快捷键。
    pub meteor_shortcut: String,
    /// Meteor 提交时附加触发时的最近剪贴板（文字/图片/文件路径）；默认关闭。
    pub meteor_clipboard: bool,
    /// Meteor 星移（StartShift）的全局组合键；空值关闭。
    pub meteor_paste_shortcut: String,
    /// 剑谱录制开关的全局组合键；空值关闭。
    pub jianpu_shortcut: String,
    /// Lyra Rust 原生 agent（进程内运行，不经 Node bridge）。
    pub lyra_enabled: bool,
    /// Google Antigravity CLI（`agy acp`）后端开关；默认关闭。
    pub antigravity_enabled: bool,
    /// Antigravity CLI 可执行文件名或绝对路径（默认 `agy`，依赖 PATH）。
    #[serde(default = "default_antigravity_path")]
    pub antigravity_path: String,
    /// worktree 工作目录的根（空 = 应用数据目录下的 worktrees/）。
    /// 会话开启「在 worktree 中执行」时，在此目录下为其创建独立工作目录。
    pub worktree_dir: String,
    /// 更新通道：release / develop。
    pub update_channel: String,
    /// 是否自动清理长期未更新的会话。
    pub session_auto_cleanup_enabled: bool,
    /// 自动清理会话的保留时长（小时）。
    pub session_auto_cleanup_hours: u32,
    /// 在标题栏显示操作知识图谱入口，默认关闭。
    pub knowledge_graph_enabled: bool,
    /// 上下文检索：none / fast。旧配置中的 super 会在加载时迁移为 fast。
    pub context_retrieval_mode: ContextRetrievalMode,
    /// Lyra 上下文压缩：acp（默认）/ legacy。对新启动的会话生效。
    pub context_compaction: ContextCompaction,
    /// 保留返回字段以兼容旧客户端；不接受旧配置或 IPC 请求中的开启值。
    #[serde(skip_deserializing)]
    pub project_memory_enabled: bool,
    /// 只有模型 id 命中这些规则（glob，`*` 通配）的会话才附带并行子 agent 工具（spawn_agents 等）；
    /// 同一行的多个词（空格分隔）必须同时命中，不同行任一命中即可。默认空 = 全不启用。
    #[serde(default)]
    pub subagent_model_keywords: Vec<String>,

    /// 无头浏览器开关：开启后 chrome 工具改用带本机登录态与 Nova 扩展的无头 Chrome。
    #[serde(default)]
    pub headless_browser_enabled: bool,

    /// 用户自定义追加的环境变量（覆盖同名用户/系统变量），
    /// 注入所有 agent 子进程。
    #[serde(default)]
    pub custom_env_vars: std::collections::HashMap<String, String>,

    /// 普通会话可执行本机命令，不能沿用旧版仅授权 Chrome / 剑来的开关。
    #[serde(default, rename = "automationMcpSessionsEnabled")]
    pub automation_mcp_enabled: bool,
    #[serde(default)]
    pub show_automation_mcp_sessions: bool,
    /// 本地 Streamable HTTP MCP 监听端口（默认 24680，0 表示随机端口）。
    #[serde(default = "default_automation_mcp_port")]
    pub automation_mcp_port: u16,
    /// 本地 HTTP MCP Bearer 鉴权令牌（首次启用时自动生成并持久化）。
    #[serde(default)]
    pub automation_mcp_token: String,
}

pub(crate) const DEFAULT_AUTOMATION_MCP_PORT: u16 = 24680;

fn default_automation_mcp_port() -> u16 {
    DEFAULT_AUTOMATION_MCP_PORT
}

fn default_codex_cli_path() -> String {
    "codex".into()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            devin_path: "devin".into(),
            codex_cli_path: default_codex_cli_path(),
            workbuddy_path: String::new(),
            windows_shell_shim_enabled: false,
            powershell_utf8_enabled: true,
            auto_change_project_enabled: true,
            effort_governor_enabled: false,
            interleaved_tools_enabled: false,
            lyra_scheduler: None,
            checkpoint_enabled: false,
            default_mode: String::new(),
            scene_models: SceneModels::default(),
            editor: "code".into(),
            terminal_shell: String::new(),
            terminal_args: Vec::new(),
            terminal_init_command: String::new(),
            terminal_font_size: default_terminal_font_size(),
            terminal_menu_items: Vec::new(),
            theme: String::new(),
            simple_mode: false,
            history_display_mode: "project".into(),
            relay_server: DEFAULT_RELAY_SERVER.into(),
            relay_token: String::new(),
            relay_groups: String::new(),
            team_skills_enabled: true,
            starlink_host_enabled: false,
            starlink_server: String::new(),
            workspace_layout: None,
            auto_mode: false,
            model_favorites: Vec::new(),
            session_shortcuts: Vec::new(),
            meteor_enabled: true,
            meteor_shortcut: String::new(),
            meteor_clipboard: false,
            meteor_paste_shortcut: "Alt+V".into(),
            jianpu_shortcut: "Alt+R".into(),
            lyra_enabled: true,
            antigravity_enabled: false,
            antigravity_path: default_antigravity_path(),
            worktree_dir: String::new(),
            update_channel: "release".into(),
            session_auto_cleanup_enabled: false,
            session_auto_cleanup_hours: 24 * 30,
            knowledge_graph_enabled: false,
            context_retrieval_mode: ContextRetrievalMode::None,
            context_compaction: ContextCompaction::Acp,
            project_memory_enabled: false,
            subagent_model_keywords: Vec::new(),
            headless_browser_enabled: false,
            custom_env_vars: std::collections::HashMap::new(),
            automation_mcp_enabled: false,
            show_automation_mcp_sessions: false,
            automation_mcp_port: default_automation_mcp_port(),
            automation_mcp_token: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ModelTarget, Scene, SessionShortcut, Settings};
    use std::fs;

    #[test]
    fn powershell_utf8_is_enabled_by_default_and_round_trips() {
        assert!(Settings::default().powershell_utf8_enabled);
        // 旧配置缺该字段时按默认开启解析。
        let legacy: Settings = serde_json::from_str(r#"{}"#).unwrap();
        assert!(legacy.powershell_utf8_enabled);
        let off: Settings = serde_json::from_str(r#"{"powershellUtf8Enabled":false}"#).unwrap();
        assert!(!off.powershell_utf8_enabled);
    }

    #[test]
    fn subagent_keywords_default_to_empty_and_round_trip() {
        assert!(Settings::default().subagent_model_keywords.is_empty());
        let legacy: Settings = serde_json::from_str(r#"{}"#).unwrap();
        assert!(legacy.subagent_model_keywords.is_empty());
        let chosen: Settings = serde_json::from_str(r#"{"subagentModelKeywords":["gpt-5* *codex"]}"#).unwrap();
        assert_eq!(chosen.subagent_model_keywords, ["gpt-5* *codex"]);
    }

    #[test]
    fn windows_shell_shim_is_disabled_by_default() {
        assert!(!Settings::default().windows_shell_shim_enabled);
    }

    #[test]
    fn lyra_scheduler_ignores_retired_settings_and_keeps_ctf() {
        use super::LyraScheduler;
        for raw in [
            r#"{}"#,
            r#"{"flowSchedulerEnabled":true}"#,
            r#"{"lyraScheduler":"flow","flowSchedulerEnabled":true}"#,
            r#"{"lyraScheduler":"default","flowSchedulerEnabled":true}"#,
            r#"{"lyraScheduler":"unknown"}"#,
            r#"{"lyraScheduler":null}"#,
        ] {
            let s: Settings = serde_json::from_str(raw).unwrap();
            assert_eq!(s.lyra_scheduler.unwrap_or_default(), LyraScheduler::Default);
            let saved = serde_json::to_value(&s).unwrap();
            assert!(saved.get("flowSchedulerEnabled").is_none());
            assert_ne!(saved["lyraScheduler"], "flow");
        }
        let s: Settings = serde_json::from_str(
            r#"{"lyraScheduler":"ctf","flowSchedulerEnabled":true}"#,
        ).unwrap();
        assert_eq!(s.lyra_scheduler, Some(LyraScheduler::Ctf));
        assert_eq!(serde_json::to_value(s).unwrap()["lyraScheduler"], "ctf");
    }

    #[test]
    fn removed_taskbar_status_toggle_still_loads() {
        // 旧配置里的 Butterfly 开关已移除；带着它的配置仍须能解析。
        assert!(serde_json::from_str::<Settings>(r#"{"taskbarStatusEnabled":false}"#).is_ok());
    }

    #[test]
    fn retired_coding_is_optional_and_never_becomes_a_default() {
        let mut settings: Settings = serde_json::from_value(serde_json::json!({
            "autoMode":true, "sceneModels":{
                "lightweight":[{"agentKind":"lyra","model":"local/light"}],
                "computer":[{"agentKind":"lyra","model":"local/desktop"}]
            }
        })).unwrap();
        assert!(settings.scene_models.ready());
        assert!(serde_json::to_value(&settings).unwrap()["sceneModels"].get("coding").is_none());
        settings.scene_models.coding.push(ModelTarget { agent_kind:"lyra".into(),model:"old/code".into() });
        let next: Settings = serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(next.scene_models.lightweight[0].model, "local/light");
        assert_eq!(next.scene_models.computer[0].model, "local/desktop");
        assert_eq!(next.scene_models.coding[0].model, "old/code");
        assert!(next.scene_models.ready());
    }

    #[test]
    fn auto_mode_defaults_false_and_round_trips() {
        assert!(!Settings::default().auto_mode);
        let legacy: Settings = serde_json::from_str(r#"{"theme":"ink-dark"}"#).unwrap();
        assert!(!legacy.auto_mode);
        let on: Settings = serde_json::from_str(r#"{"autoMode":true}"#).unwrap();
        assert!(on.auto_mode);
        assert!(serde_json::to_string(&on).unwrap().contains(r#""autoMode":true"#));
    }

    #[test]
    fn workspace_layout_defaults_to_none_for_legacy_configs() {
        assert!(Settings::default().workspace_layout.is_none());
        let legacy: Settings = serde_json::from_str(r#"{"theme":"ink-dark"}"#).unwrap();
        assert!(legacy.workspace_layout.is_none());
        // None 不写盘：旧配置升级后不会多出一个空对象。
        let json = serde_json::to_string(&Settings::default()).unwrap();
        assert!(!json.contains("workspaceLayout"));
    }

    #[test]
    fn workspace_layout_prefs_round_trip_and_normalize() {
        let prefs = super::WorkspaceLayoutPrefs {
            width_ratio: Some(0.42),
            minimap: false,
            soft_wrap: true,
            mode: "browser".into(),
        };
        let settings = Settings { workspace_layout: Some(prefs.clone()), ..Settings::default() };
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains(r#""workspaceLayout":{"widthRatio":0.42,"minimap":false,"softWrap":true,"mode":"browser"}"#));
        let parsed: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.workspace_layout, Some(prefs));

        // 脏数据归一化：越界/非有限宽度清空，未知 mode 回落到 files。
        let dirty = super::WorkspaceLayoutPrefs { width_ratio: Some(2.0), minimap: true, soft_wrap: true, mode: "terminal".into() };
        let clean = dirty.normalized();
        assert_eq!(clean.width_ratio, None);
        assert_eq!(clean.mode, "files");
        let nan = super::WorkspaceLayoutPrefs { width_ratio: Some(f64::NAN), minimap: true, soft_wrap: true, mode: "git".into() }.normalized();
        assert_eq!(nan.width_ratio, None);
        assert_eq!(nan.mode, "git");
    }

    #[test]
    fn workspace_layout_prefs_fill_missing_fields() {
        // 只存了宽度时，其余字段按默认值补齐。
        let parsed: Settings = serde_json::from_str(r#"{"workspaceLayout":{"widthRatio":0.5}}"#).unwrap();
        let prefs = parsed.workspace_layout.unwrap();
        assert_eq!(prefs.width_ratio, Some(0.5));
        assert!(prefs.minimap);
        assert!(prefs.soft_wrap);
        assert_eq!(prefs.mode, "files");
    }

    #[test]
    fn update_channels_survive_reload() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        assert_eq!(Settings::load(&dir).update_channel, "release");
        for channel in ["release", "develop", "unknown"] {
            let settings = Settings {
                update_channel: channel.into(),
                ..Settings::default()
            };
            settings.save(&dir);
            assert_eq!(
                Settings::load(&dir).update_channel,
                if channel == "unknown" { "release" } else { channel }
            );
        }
    }

    #[test]
    fn custom_env_vars_default_empty_and_round_trips() {
        assert!(Settings::default().custom_env_vars.is_empty());
        // 旧配置缺该字段时按空表解析。
        let legacy: Settings = serde_json::from_str(r#"{}"#).unwrap();
        assert!(legacy.custom_env_vars.is_empty());
        let with_vars: Settings =
            serde_json::from_str(r#"{"customEnvVars":{"MY_KEY":"abc"}}"#).unwrap();
        assert_eq!(with_vars.custom_env_vars["MY_KEY"], "abc");
    }

    #[test]
    fn apply_custom_env_vars_sets_and_removes() {
        let unique = |suffix: &str| format!("NOVA_TEST_CUSTOM_ENV_{suffix}");
        let (keep, removed) = (unique("KEEP"), unique("REMOVED"));
        let mut previous = std::collections::HashMap::new();
        previous.insert(keep.clone(), "old".into());
        previous.insert(removed.clone(), "x".into());
        std::env::set_var(&keep, "old");
        std::env::set_var(&removed, "x");

        let mut settings = Settings::default();
        settings.custom_env_vars.insert(keep.clone(), "new".into());
        settings.apply_custom_env_vars(&previous);

        assert_eq!(std::env::var(&keep).as_deref(), Ok("new"));
        assert!(std::env::var_os(&removed).is_none());
        std::env::remove_var(&keep);
    }

    #[test]
    fn terminal_menu_item_defaults_and_antigravity_mode_round_trip() {
        let legacy: super::TerminalMenuItem = serde_json::from_str(
            r#"{"id":"m1","name":"Claude","command":"claude","shell":"","args":[]}"#,
        )
        .unwrap();
        assert_eq!(legacy.mode, super::TerminalMenuMode::Command);
        assert!(legacy.bypass_permissions);
        assert_eq!(legacy.model, "");
        assert!(legacy.agy_account_id.is_none());

        let agy: super::TerminalMenuItem = serde_json::from_str(
            r#"{"id":"m2","name":"Antigravity","mode":"antigravity","bypassPermissions":false,"model":"gemini-4-neon-high","agyAccountId":"ee99a531-5154-4d14-a7b1-f99ce54ae455"}"#,
        )
        .unwrap();
        assert_eq!(agy.mode, super::TerminalMenuMode::Antigravity);
        assert!(!agy.bypass_permissions);
        assert_eq!(agy.model, "gemini-4-neon-high");
        assert_eq!(agy.agy_account_id.as_deref(), Some("ee99a531-5154-4d14-a7b1-f99ce54ae455"));
        let serialized = serde_json::to_value(&agy).unwrap();
        assert_eq!(serialized["mode"], "antigravity");
        assert_eq!(serialized["bypassPermissions"], false);
        assert_eq!(serialized["model"], "gemini-4-neon-high");
        assert_eq!(serialized["agyAccountId"], "ee99a531-5154-4d14-a7b1-f99ce54ae455");

        let agy_default: super::TerminalMenuItem = serde_json::from_str(
            r#"{"id":"m3","name":"Antigravity","mode":"antigravity"}"#,
        )
        .unwrap();
        assert!(agy_default.bypass_permissions);
        assert_eq!(agy_default.model, "");
        let serialized_default = serde_json::to_value(&agy_default).unwrap();
        assert!(serialized_default.get("model").is_none());
        assert!(serialized_default.get("agyAccountId").is_none());

        let devin: super::TerminalMenuItem = serde_json::from_str(
            r#"{"id":"m4","name":"Devin","mode":"devin","bypassPermissions":false,"model":"swe-2-1-max"}"#,
        )
        .unwrap();
        assert_eq!(devin.mode, super::TerminalMenuMode::Devin);
        assert!(!devin.bypass_permissions);
        assert_eq!(devin.model, "swe-2-1-max");
        let devin_serialized = serde_json::to_value(&devin).unwrap();
        assert_eq!(devin_serialized["mode"], "devin");
        assert_eq!(devin_serialized["bypassPermissions"], false);
        assert_eq!(devin_serialized["model"], "swe-2-1-max");
    }

    #[test]
    fn antigravity_acp_is_hidden_and_forced_off_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        fs::write(
            path.join("settings.json"),
            r#"{"antigravityEnabled":true,"antigravityPath":"C:\\custom\\agy.exe"}"#,
        )
        .unwrap();
        let loaded = Settings::load(&path);
        assert!(!loaded.antigravity_enabled);
        assert_eq!(loaded.antigravity_path, r"C:\custom\agy.exe");
    }

    #[test]
    fn demote_moves_failed_model_to_end() {
        let target = |m: &str| ModelTarget { agent_kind: "lyra".into(), model: m.into() };
        let mut scenes = super::SceneModels { coding: vec![target("a"), target("b"), target("c")], ..Default::default() };
        assert!(scenes.demote(Scene::Coding, "a"));
        assert_eq!(scenes.coding, vec![target("b"), target("c"), target("a")]);
        assert!(!scenes.demote(Scene::Coding, "a") && !scenes.demote(Scene::Coding, "x"));
    }

    #[test]
    fn legacy_lightweight_model_migrates_to_scene() {
        let dir = std::env::temp_dir().join(format!("nova-settings-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), r#"{"titleModelAgent":"alkaid","titleModel":"p/m","stageModels":[{"agentKind":"codex","model":"x"}]}"#).unwrap();
        let settings = Settings::load(&dir);
        assert_eq!(settings.scene_models.lightweight, vec![ModelTarget { agent_kind: "lyra".into(), model: "p/m".into() }]);
        assert!(settings.scene_models.coding.is_empty() && !settings.scene_models.ready());
        let saved = serde_json::to_value(&settings).unwrap();
        assert!(saved.get("stageModels").is_none() && saved.get("lightweightModel").is_none());
        // 已有场景配置时不再被旧字段覆盖。
        fs::write(dir.join("settings.json"), r#"{"lightweightModelAgent":"codex","sceneModels":{"lightweight":[{"agentKind":"lyra","model":""}]}}"#).unwrap();
        assert_eq!(Settings::load(&dir).scene_models.lightweight[0].agent_kind, "lyra");
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(Scene::parse("剑来"), Some(Scene::Computer));
        assert_eq!(Scene::parse("电脑操控"), Some(Scene::Computer));
        assert_eq!(Scene::parse("coding"), Some(Scene::Coding));
    }

    #[test]
    fn checkpoint_file_restore_is_disabled_by_default() {
        assert!(!Settings::default().checkpoint_enabled);
    }

    #[test]
    fn retired_prompt_settings_are_ignored_and_dropped_on_save() {
        let settings: Settings = serde_json::from_str(
            r#"{"ponytailEnabled":true,"ponytailLevel":"ultra","checkpointEnabled":true}"#,
        )
        .unwrap();
        assert!(settings.checkpoint_enabled);
        assert!(!settings.effort_governor_enabled);
        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.get("ponytailEnabled").is_none());
        assert!(saved.get("ponytailLevel").is_none());
    }

    #[test]
    fn interleaved_tools_requires_opt_in_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let file = root.join("settings.json");
        assert!(!Settings::default().interleaved_tools_enabled);
        for config in [r#"{}"#, r#"{"effortGovernorEnabled":true}"#, r#"{"interleavedToolsEnabled":false}"#] {
            fs::write(&file, config).unwrap();
            assert!(!Settings::load(&root).interleaved_tools_enabled);
        }
        fs::write(&file, r#"{"interleavedToolsEnabled":true}"#).unwrap();
        let settings = Settings::load(&root);
        assert!(settings.interleaved_tools_enabled);
        settings.save(&root);
        let encoded: serde_json::Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(encoded["interleavedToolsEnabled"], true);
        assert!(Settings::load(&root).interleaved_tools_enabled);
    }

    #[test]
    fn polaris_defaults_off_and_only_explicit_fast_enables() {
        assert_eq!(
            Settings::default().context_retrieval_mode,
            super::ContextRetrievalMode::None
        );
        assert!(!Settings::default().context_tools_enabled());
        let dir = std::env::temp_dir().join(format!("nova-settings-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        // 旧配置里的 super / fastContextEnabled / 缺省都不能自动打开 polaris。
        for config in [
            r#"{"contextRetrievalMode":"super"}"#,
            r#"{"contextRetrievalMode":"bogus"}"#,
            r#"{"fastContextEnabled":true}"#,
            r#"{}"#,
        ] {
            fs::write(dir.join("settings.json"), config).unwrap();
            let settings = Settings::load(&dir);
            assert_eq!(
                settings.context_retrieval_mode,
                super::ContextRetrievalMode::None
            );
            assert!(!settings.context_tools_enabled());
        }
        // 显式选择 fast 才注入检索工具。
        fs::write(dir.join("settings.json"), r#"{"contextRetrievalMode":"fast"}"#).unwrap();
        let settings = Settings::load(&dir);
        assert_eq!(
            settings.context_retrieval_mode,
            super::ContextRetrievalMode::Fast
        );
        assert!(settings.context_tools_enabled());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn context_retrieval_modes_round_trip() {
        for mode in [
            super::ContextRetrievalMode::None,
            super::ContextRetrievalMode::Fast,
        ] {
            let text = serde_json::to_string(&mode).unwrap();
            let decoded: super::ContextRetrievalMode = serde_json::from_str(&text).unwrap();
            assert_eq!(decoded, mode);
        }
    }

    #[test]
    fn context_compaction_defaults_to_acp_and_round_trips() {
        assert_eq!(super::Settings::default().context_compaction, super::ContextCompaction::Acp);
        let old: super::Settings = serde_json::from_str(r#"{"contextRetrievalMode":"fast"}"#).unwrap();
        assert_eq!(old.context_compaction, super::ContextCompaction::Acp);
        let legacy: super::Settings = serde_json::from_str(r#"{"contextCompaction":"legacy"}"#).unwrap();
        assert_eq!(legacy.context_compaction, super::ContextCompaction::Legacy);
        assert_eq!(serde_json::to_string(&legacy.context_compaction).unwrap(), "\"legacy\"");
    }

    #[test]
    fn project_memory_is_always_disabled() {
        assert!(!Settings::default().project_memory_enabled);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        for raw in [r#"{}"#, r#"{"projectMemoryEnabled":false}"#, r#"{"projectMemoryEnabled":true}"#] {
            let settings: Settings = serde_json::from_str(raw).unwrap();
            assert!(!settings.project_memory_enabled);
            fs::write(path.join("settings.json"), raw).unwrap();
            let loaded = Settings::load(&path);
            assert!(!loaded.project_memory_enabled);
            assert_eq!(serde_json::to_value(loaded).unwrap()["projectMemoryEnabled"], false);
        }
    }

    #[test]
    fn removed_cursor_settings_are_ignored() {
        let settings: Settings = serde_json::from_str(r#"{
            "cursorPath":"cursor-agent",
            "cursorArgs":"acp",
            "cursorProxy":"http://localhost:1234",
            "cursorSdkApiKey":"legacy-key",
            "cursorDisableSubagents":true,
            "cursorModelContexts":[{"prefix":"claude-4","contextWindow":200000}],
            "cursorContextMode":"super",
            "cursorEnabled":true,
            "cursorIntegration":"sdk",
            "lyraProxy":"http://localhost:5678",
            "devinProxy":"http://localhost:8081"
        }"#).unwrap();
        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.as_object().unwrap().keys().all(|key| !key.starts_with("cursor") && !key.ends_with("Proxy")));
    }

    #[test]
    fn meteor_defaults_and_configuration_round_trip() {
        for settings in [Settings::default(), serde_json::from_str::<Settings>(r#"{}"#).unwrap()] {
            assert!(settings.meteor_enabled);
            assert_eq!(settings.meteor_shortcut, "");
            assert!(!settings.meteor_clipboard);
            assert_eq!(settings.meteor_paste_shortcut, "Alt+V");
        }
        let settings: Settings = serde_json::from_str(
            r#"{"meteorEnabled":false,"meteorShortcut":"Ctrl+Alt+M","meteorAgentKind":"codex","meteorModel":"gpt-5.6","meteorClipboard":true}"#,
        ).unwrap();
        assert!(settings.meteor_clipboard);
        let saved = serde_json::to_value(&settings).unwrap();
        assert_eq!(saved["meteorEnabled"], false);
        assert_eq!(saved["meteorShortcut"], "Ctrl+Alt+M");
    }

    #[test]
    fn session_shortcuts_round_trip() {
        let settings: Settings = serde_json::from_str(
            r#"{"sessionShortcuts":[{"id":"a","keys":"Ctrl+1","action":"selectModel","target":"codex:gpt-5.6"}]}"#,
        )
        .unwrap();
        assert_eq!(settings.session_shortcuts.len(), 1);
        assert_eq!(settings.session_shortcuts[0].keys, "Ctrl+1");
        assert_eq!(settings.session_shortcuts[0].action, "selectModel");
        assert_eq!(settings.session_shortcuts[0].target, "codex:gpt-5.6");
    }

    #[test]
    fn session_shortcuts_discard_removed_actions_without_reassigning_them() {
        let actions = [
            "selectProject",
            "selectModel",
            "newSession",
            "openUnread",
            "insertText",
            "closeTab",
            "reopenClosedTab",
            "nextTab",
            "prevTab",
            "openAllSessions",
            "openProjects",
        ];
        let shortcuts: Vec<_> = actions.iter().copied().chain(["toggleTerminal", "selectWorkflow", "unknown"])
            .map(|action| serde_json::json!({
                "id": action, "keys": "Ctrl+1", "action": action, "target": "original-target"
            }))
            .collect();
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "sessionShortcuts": shortcuts
        })).unwrap();
        assert_eq!(settings.session_shortcuts.iter().map(|s| s.action.as_str()).collect::<Vec<_>>(), actions);
        assert!(settings.session_shortcuts.iter().all(|s| s.id == s.action && s.target == "original-target"));
    }

    #[test]
    fn terminal_settings_default_and_round_trip() {
        let defaults = Settings::default();
        assert_eq!(defaults.terminal_init_command, "");
        assert_eq!(defaults.terminal_font_size, 13);
        assert!(defaults.terminal_menu_items.is_empty());
        let legacy: Settings = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(legacy.terminal_init_command, "");
        assert_eq!(legacy.terminal_font_size, 13);
        assert!(legacy.terminal_menu_items.is_empty());
        let custom: Settings = serde_json::from_str(
            r#"{"terminalInitCommand":"claude\n","terminalFontSize":15,"terminalMenuItems":[{"id":"m1","name":"Claude","command":"claude","shell":"pwsh.exe","args":["-NoLogo"]}]}"#,
        )
        .unwrap();
        assert_eq!(custom.terminal_init_command, "claude\n");
        assert_eq!(custom.terminal_font_size, 15);
        assert_eq!(custom.terminal_menu_items.len(), 1);
        assert_eq!(custom.terminal_menu_items[0].name, "Claude");
        assert_eq!(custom.terminal_menu_items[0].command, "claude");
        assert_eq!(custom.terminal_menu_items[0].shell, "pwsh.exe");
        assert_eq!(custom.terminal_menu_items[0].args, vec!["-NoLogo"]);
    }

    #[test]
    fn only_lyra_runtime_settings_are_persisted() {
        let settings = Settings::default();
        assert!(settings.lyra_enabled);
        let saved = serde_json::to_value(settings).unwrap();
        for key in ["vegaEnabled", "claudeEnabled", "codexEnabled", "codexplusEnabled", "codexIntegration", "claudePath", "claudeProxy", "codexPath", "codexProxy"] {
            assert!(saved.get(key).is_none());
        }
    }

    #[test]
    fn vega_config_migrates_to_lyra() {
        let mut settings = Settings::default();
        settings.scene_models.coding.push(ModelTarget {
            agent_kind: "alkaid".into(),
            model: "p/m".into(),
        });
        settings.model_favorites = vec!["alkaid:p/m".into()];
        settings.session_shortcuts.push(SessionShortcut {
            id: "1".into(),
            keys: "Ctrl+1".into(),
            action: "selectModel".into(),
            target: "alkaid:p/m".into(),
        });
        settings.session_shortcuts.push(SessionShortcut { id: "2".into(), keys: "Ctrl+2".into(), action: "insertText".into(), target: "alkaid:p/m".into() });
        settings.migrate_legacy_vega();
        assert_eq!(settings.session_shortcuts[1].target, "alkaid:p/m");
        assert_eq!(settings.scene_models.coding[0].agent_kind, "lyra");
        assert_eq!(settings.model_favorites[0], "lyra:p/m");
        assert_eq!(settings.session_shortcuts[0].target, "lyra:p/m");
    }

    #[test]
    fn legacy_vega_switch_migrates_on_load_without_persisting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        for legacy in [serde_json::json!(true), serde_json::json!(false), serde_json::Value::Null, serde_json::json!("true")] {
            let raw = serde_json::json!({"vegaEnabled": legacy, "lyraEnabled": false});
            fs::write(path.join("settings.json"), raw.to_string()).unwrap();
            let settings = Settings::load(&path);
            assert_eq!(settings.lyra_enabled, legacy.as_bool() == Some(true));
            settings.save(&path);
            let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(path.join("settings.json")).unwrap()).unwrap();
            assert!(saved.get("vegaEnabled").is_none());
            assert_eq!(Settings::load(&path).lyra_enabled, settings.lyra_enabled);
        }
    }

    #[test]
    fn remote_control_is_disabled_by_default() {
        assert!(!Settings::default().starlink_host_enabled);
        let settings: Settings = serde_json::from_str(r#"{"relayToken":"configured","remoteControlEnabled":true}"#).unwrap();
        assert!(!settings.starlink_host_enabled);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        fs::write(path.join("settings.json"), r#"{"starlinkHostEnabled":true,"remoteControlEnabled":true}"#).unwrap();
        let mut migrated = Settings::load(&path);
        assert!(!migrated.starlink_host_enabled);
        migrated.starlink_host_enabled = true;
        migrated.save(&path);
        assert!(Settings::load(&path).starlink_host_enabled);
    }

    #[test]
    fn automation_sessions_require_new_consent_and_default_to_hidden() {
        let mut settings: Settings = serde_json::from_value(serde_json::json!({"automationMcpEnabled":true})).unwrap();
        assert!(!settings.automation_mcp_enabled && !settings.show_automation_mcp_sessions);
        settings.automation_mcp_enabled = true;
        settings.show_automation_mcp_sessions = true;
        let restored: Settings = serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert!(restored.automation_mcp_enabled && restored.show_automation_mcp_sessions);
    }

    #[test]
    fn simple_mode_defaults_off_and_round_trips() {
        assert!(!Settings::default().simple_mode);
        let legacy: Settings = serde_json::from_str(r#"{}"#).unwrap();
        assert!(!legacy.simple_mode);
        let on: Settings = serde_json::from_str(r#"{"simpleMode":true}"#).unwrap();
        assert!(on.simple_mode);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        Settings {
            simple_mode: true,
            ..Settings::default()
        }
        .save(&path);
        assert!(Settings::load(&path).simple_mode);
    }

    #[test]
    fn model_favorites_survive_reload() {
        let dir = std::env::temp_dir().join(format!("nova-settings-{}", uuid::Uuid::new_v4()));
        let mut settings = Settings::default();
        settings.model_favorites = vec!["codex:gpt-5.6".into()];
        settings.save(&dir);

        assert_eq!(
            Settings::load(&dir).model_favorites,
            settings.model_favorites
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn auto_change_project_is_enabled_by_default_and_round_trips() {
        let defaults = Settings::default();
        assert!(defaults.auto_change_project_enabled);
        let settings: Settings =
            serde_json::from_str(r#"{"autoChangeProjectEnabled":false}"#).unwrap();
        assert!(!settings.auto_change_project_enabled);
    }

    #[test]
    fn missing_history_display_mode_defaults_to_project() {
        let settings: Settings = serde_json::from_str(r#"{"theme":"ink-dark"}"#).unwrap();
        assert_eq!(settings.history_display_mode, "project");
    }

    #[test]
    fn legacy_chat_renderer_is_ignored() {
        let settings: Settings = serde_json::from_str(r#"{"chatViewRender":"dom"}"#).unwrap();
        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.get("chatViewRender").is_none());
    }

    #[test]
    fn sdk_integration_defaults_match_backend_policy() {
        let settings = Settings::default();
        assert!(serde_json::to_value(settings).unwrap().get("codexIntegration").is_none());
    }

    #[test]
    fn load_forces_integrations_to_backend_policy() {
        let dir = std::env::temp_dir().join(format!("nova-settings-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("settings.json"),
            r#"{
                "codexIntegration":"sdk",
                "codebuddyIntegration":"sdk",
                "codebuddyplusEnabled":true
            }"#,
        )
        .unwrap();

        let settings = Settings::load(&dir);

        let saved = serde_json::to_value(settings).unwrap();
        assert!(saved.get("codexIntegration").is_none());
        assert!(saved.get("codebuddyIntegration").is_none());
        assert!(saved.get("codebuddyplusEnabled").is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removed_backend_settings_preserve_lyra_provider_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let legacy = serde_json::json!({
            "claudeEnabled": true, "codexEnabled": true, "codexplusEnabled": true,
            "codexIntegration": "app-server", "codexArgs": "app-server --stdio",
            "claudePath": "/custom/claude", "claudeProxy": "http://localhost:8084",
            "codexPath": "/custom/codex", "codexProxy": "http://localhost:8085",
            "devinEnabled": true, "codebuddyEnabled": true, "workbuddyEnabled": true,
            "codebuddyPath": "old-backend", "acpArgs": "acp", "codebuddyArgs": "--acp",
            "devinPath": "/custom/devin", "devinProxy": "http://localhost:8081",
            "codebuddyProxy": "http://localhost:8082", "workbuddyPath": "/custom/workbuddy",
            "workbuddyProxy": "http://localhost:8083",
            "sceneModels": {"coding": [
                {"agentKind": "claude", "model": "old-claude"},
                {"agentKind": "codex", "model": "old-codex"},
                {"agentKind": "devin", "model": "old-model"},
                {"agentKind": "lyra", "model": "devin/adaptive"}
            ]}
        });
        fs::write(path.join("settings.json"), legacy.to_string()).unwrap();
        let settings = Settings::load(&path);
        settings.save(&path);
        let saved = serde_json::to_value(Settings::load(&path)).unwrap();
        for key in ["devinPath", "workbuddyPath"] {
            assert_eq!(saved[key], legacy[key]);
        }
        // Lyra 跟随系统代理：旧代理键一并丢弃。
        for key in ["devinProxy", "codebuddyProxy", "workbuddyProxy", "lyraProxy", "claudePath", "claudeProxy", "codexPath", "codexProxy", "claudeEnabled", "codexEnabled", "codexplusEnabled", "codexIntegration", "codexArgs", "devinEnabled", "codebuddyEnabled", "workbuddyEnabled", "codebuddyPath", "acpArgs", "codebuddyArgs"] {
            assert!(saved.get(key).is_none());
        }
        // 此层只读取设置；旧独立后端模型由迁移模块处理，Lyra provider 模型保持原样。
        assert_eq!(saved["sceneModels"]["coding"], legacy["sceneModels"]["coding"]);
    }
}

/// `<agentKind>:<modelId>` / roam 编码键中，值为 alkaid 的段改写为 lyra；其余不变。
fn migrate_alkaid_key(key: &mut String) {
    if key.split(':').any(|seg| seg == "alkaid") {
        *key = key
            .split(':')
            .map(|seg| if seg == "alkaid" { "lyra" } else { seg })
            .collect::<Vec<_>>()
            .join(":");
    }
}

fn migrate_alkaid_keys(keys: &mut [String]) {
    for key in keys.iter_mut() {
        migrate_alkaid_key(key);
    }
}

fn migrate_alkaid_target(target: &mut String) {
    migrate_alkaid_key(target);
}

impl Settings {
    /// Vega 已移除：旧 alkaid 键统一迁移到 Lyra。
    fn migrate_legacy_vega(&mut self) {
        let scenes = &mut self.scene_models;
        for target in scenes.lightweight.iter_mut().chain(&mut scenes.coding).chain(&mut scenes.computer) {
            if target.agent_kind.trim() == "alkaid" {
                target.agent_kind = "lyra".into();
            }
        }
        migrate_alkaid_keys(&mut self.model_favorites);
        for shortcut in &mut self.session_shortcuts {
            if shortcut.action == "selectModel" { migrate_alkaid_target(&mut shortcut.target); }
        }
    }

    pub fn load(dir: &PathBuf) -> Self {
        let raw = fs::read_to_string(dir.join("settings.json")).ok();
        let raw_value = raw
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
        let legacy_days = raw_value
            .as_ref()
            .and_then(|value| value["sessionAutoCleanupDays"].as_u64())
            .and_then(|days| u32::try_from(days).ok());
        let mut settings: Self = raw
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        // Legacy builds persisted "true" even when the user never enabled hosting.
        // Saving once in this version drops the obsolete remoteControlEnabled field.
        if raw_value.as_ref().is_some_and(|v| v.get("remoteControlEnabled").is_some()) {
            settings.starlink_host_enabled = false;
        }
        // polaris 是高级设置项、默认关：旧配置里遗留的检索模式一律迁移回 none，用户需重新显式开启。
        if raw_value
            .as_ref()
            .and_then(|value| value["contextRetrievalMode"].as_str())
            != Some("fast")
        {
            settings.context_retrieval_mode = ContextRetrievalMode::None;
        }
        // 旧版单独的轻量级模型迁移为轻量化场景的第一项；Stage/Meteor 模型配置已移除。
        if settings.scene_models.lightweight.is_empty() {
            let legacy = |keys: [&str; 2]| raw_value.as_ref().and_then(|value| {
                keys.iter().find_map(|key| value.get(*key).and_then(serde_json::Value::as_str)).map(str::to_string)
            });
            if let Some(agent_kind) = legacy(["lightweightModelAgent", "titleModelAgent"]).filter(|kind| !kind.trim().is_empty()) {
                let model = legacy(["lightweightModel", "titleModel"]).unwrap_or_default();
                settings.scene_models.lightweight.push(ModelTarget { agent_kind, model });
            }
        }
        if settings.update_channel != "develop" {
            settings.update_channel = "release".into();
        }
        if settings.session_auto_cleanup_hours == 0 {
            settings.session_auto_cleanup_hours = legacy_days
                .map(|days| days.saturating_mul(24))
                .unwrap_or(24 * 30);
        }
        // 旧开关只从原始配置迁移，不再进入运行时 Settings 或写回磁盘。
        if raw_value.as_ref().and_then(|value| value["vegaEnabled"].as_bool()) == Some(true) {
            settings.lyra_enabled = true;
        }
        settings.migrate_legacy_vega();
        // 连按两次 Alt 不是合法的全局组合键，旧配置里残留的流星快捷键直接清空。
        if settings.meteor_shortcut.trim().eq_ignore_ascii_case("Alt+Alt") { settings.meteor_shortcut.clear(); }
        // 旧 Antigravity ACP 对话已退休；兼容旧设置始终关闭。保留终端 CLI 路径、账号切换、模型探测与配额。
        settings.antigravity_enabled = false;
        settings
    }

    /// 代码上下文检索（polaris）是否注入工具：仅 Fast 模式开启，默认 none = 关。
    pub fn context_tools_enabled(&self) -> bool {
        self.context_retrieval_mode != ContextRetrievalMode::None
    }

    pub fn apply_context_retrieval_environment(&self) {
        std::env::set_var(
            "NOVA_CONTEXT_RETRIEVAL_MODE",
            self.context_retrieval_mode.as_str(),
        );
    }

    /// 把用户自定义环境变量写入当前进程，之后新启动的 agent 子进程继承。
    /// 先移除上一轮由 Nova 注入、本轮已被删除的变量，避免残留。
    pub fn apply_custom_env_vars(&self, previous: &std::collections::HashMap<String, String>) {
        for name in previous.keys() {
            if !self.custom_env_vars.contains_key(name) {
                std::env::remove_var(name);
            }
        }
        for (name, value) in &self.custom_env_vars {
            std::env::set_var(name, value);
        }
    }

    pub fn try_save(&self, dir: &std::path::Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| format!("无法创建设置目录：{e}"))?;
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化设置失败：{e}"))?;
        fs::write(dir.join("settings.json"), json)
            .map_err(|e| format!("写入设置文件失败：{e}"))
    }

    pub fn save(&self, dir: &PathBuf) {
        let _ = self.try_save(dir);
    }
}
