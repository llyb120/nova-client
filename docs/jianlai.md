# 剑来（Jianlai — 内嵌 Cua Driver 原生桌面引擎）

剑来现已完全基于 MIT 开源的 [`trycua/cua`](https://github.com/trycua/cua) `cua-driver`（vendored 于 `crates/cua-driver/`）在 Nova 进程内直接驱动，零外部守护进程、零额外二进制分发，跨 Windows / macOS / Linux 提供与 Cua Driver 一致的**后台优先、独立虚拟光标、语义树 diff、批量执行与 QuickJS 脚本化**体验；浏览器网页操作仍由 Nova 原生 **6 个 `browser_*` 工具**负责，桌面经验图谱与跨应用配方回放由 `jianlai_experience` 负责。

## 核心体验特性

1. **默认后台无感投递（`delivery_mode="background"`）**：
   - 所有桌面动作默认直投目标窗口（Windows UIA / 后台窗口消息 / macOS AX & CGEventPostToPid / Linux AT-SPI & X11/Wayland 后台投递），**绝不抢夺用户前台窗口焦点、绝不移动用户真实鼠标**。
   - 仅当目标界面明确返回 `background_unavailable`（如受保护画布或特殊修饰键）时，再按返回的 `hint` / `next_call` 显式升格单步 `delivery_mode="foreground"`（或在 `run_steps` 中开启 `foreground_fallback: true`），执行后自动恢复原前台窗口。
2. **独立虚拟 Agent 光标覆盖层（`cursor-overlay` + `cua-cursor-motion`）**：
   - Windows 125Hz / macOS & Linux 60Hz 独立透明穿透虚拟光标，采用 Dubins 拟人弧线运动、点击波纹反馈与动作徽章（Observing / Clicking / Typing 等），支持通过 `set_agent_cursor_*` 切换开关、动效风格、主题与会话标签。
   - 正常桌面自动化不再篡改用户真实系统光标，也不拉起全屏天蓝边框；`Esc` 急停钩子与剑谱（`Alt+R`）暖金录制光效完整保留。
3. **34 个原生 Cua Driver 桌面工具 + `jianlai_experience`**：
   - **应用与窗口管理**：`list_apps`、`list_windows`、`launch_app`、`kill_app`、`bring_to_front`、`set_window_frame`
   - **结构化观察与核验**：`get_window_state`（紧凑 `tree_markdown` + 只读 `observations` + 截图 + `<snapshot_id>:N` 令牌 + `since:"latest"` 增量 diff）、`get_desktop_state`、`zoom`、`verify_state`、`get_screen_size`、`get_cursor_position`、`check_permissions`
   - **批执行与嵌入式脚本**：`run_steps`（单次最多 64 步，支持 `{role, name}` 实时重寻与 `observe:{}` 自动 diff）、`run_script`（内置 QuickJS 沙箱，支持循环、条件分支、重试与跨窗数据流）
   - **原子交互与菜单/剪贴板**：`click`、`double_click`、`right_click`、`type_text`、`set_value`、`press_key`、`hotkey`、`scroll`、`drag`、`move_cursor`、`invoke_menu`、`clipboard_read`、`clipboard_write`
   - **虚拟光标与指南**：`set_agent_cursor_enabled`、`set_agent_cursor_motion`、`set_agent_cursor_theme`、`set_agent_cursor_badge`、`get_agent_cursor_state`、`get_guide`
   - **知识图谱与跨应用配方**：`jianlai_experience`（`action="search" | "save" | "feedback" | "replay"`），支持 `chrome` + `jianlai` 跨端确定性配方回放、高危确认暂停与单步漂移自愈。

## 示例

```js
list_windows({ app_name: "notepad" })
get_window_state({ pid: 1234, window_id: 567890, query: "保存" })
run_steps({
  pid: 1234,
  window_id: 567890,
  steps: [
    { tool: "set_value", args: { element_token: "s00000001:4", value: "Hello Cua" } },
    { tool: "hotkey", args: { keys: ["ctrl", "s"] } }
  ],
  observe: { since: "latest" }
})
run_script({ script: "const wins = await cua.listWindows(); return wins.length;" })
```

## 架构与协同

- **进程内集成**：`src-tauri/src/jianlai.rs` 直接托管 `cua_driver_core::ToolRegistry`（初始化 `init_self_weak()` 驱动 `run_steps`/`run_script`）、`SessionModeCeiling` 与 `PermissionMode::Standard`；每个 Nova 会话 `owner` 映射为独立 Cua `session` 标签，实现快照隔离、独立 `since:"latest"` diff 链与独立虚拟光标。
- **二层并发锁模型**：
  - 只读桌面工具（`list_apps`、`list_windows`、`get_window_state`、`verify_state`、`zoom` 等）与 `jianlai_experience(search/save/feedback)` 完全免锁并发。
  - 默认后台写动作按 `window_id` 走 `SurfaceKey::JianlaiWindow(wid)` 细粒度锁，支持跨窗口并行及与 `browser_*` 并发，不占用 `physical_desktop_lock`。
  - 仅显式前台调用（`bring_to_front`、`get_desktop_state`、`delivery_mode="foreground"`、`target.kind="desktop"`）获取 `physical_desktop_lock` 并激活 `Esc` 急停监控。
- **Chrome × 桌面双向交接**：
  - `src-tauri/src/jianlai/compat.rs` 基于 `platform_windows::uia::walk_tree_budgeted` 与 Win32 为 `browser/engine.rs` 提供 `scan_browser_native_overlays` 与 `browser_render_widget_screen_rect`，在浏览器弹出原生 `#32770` 文件/打印/安全对话框时自动输出指向 `get_window_state({ pid, window_id })` 的 `delta.handoff`。
  - 桌面动作使原生对话框关闭并返回浏览器主窗口时，自动回传 `handoff: { target: "browser", nextTool: "browser_view" }`。
- **截图管线与 KV Cache 保护**：Cua Driver 返回的 PNG/JPEG Base64 自动落盘到 `shot_folder(owner, "desktop-shots")` 并附加 `frameStream` 元数据，完整复用 Nova 的 `EphemeralVisualWindow`、`trim_browser_dom`（同时覆盖 `tree_markdown` / `tree_diff` / `observations`）与 `slim_visual_details`。

## 许可证与合规

- `crates/cua-driver/LICENSE.md` 保留上游 MIT 许可证，`crates/cua-driver/UPSTREAM.txt` 记录来源仓库、提交与本地集成适配说明。
- 仅集成 MIT 许可的 `cua-driver` 核心与平台 crates，不包含 AGPL 许可的视觉感知模型或第三方组件。

## 验证命令

- 一键自动化回归：`powershell -NoProfile -File .\scripts\verify-automation.ps1`
- Node Schema 与扩展测试：`node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs`
- Rust 单元测试：`cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai`
- TypeScript 类型检查：`npm.cmd run check`
