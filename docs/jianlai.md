# 桌面自动化（内置 Cua Driver MCP）与操作经验（`jianlai_experience`）

Nova 原生桌面自动化完全由内置的 **Cua Driver**（基于 fork [`https://github.com/llyb120/cua`](https://github.com/llyb120/cua)）经会话内懒启动的 `cua-driver mcp --direct`（stdio）提供，不再维护独立桌面自动化引擎；旧版 `jianlai_*` 桌面动作代码已移除，仅保留跨会话操作经验工具 **`jianlai_experience`**（读写本机[操作经验](tool-experiences.md)）与供浏览器交接/光效/剑谱复用的底层 OS 协调原语（`src-tauri/src/jianlai/compat.rs`）。

## 模型侧统一工具面（5 个 Cua 桌面工具 + `jianlai_experience` + 6 个 `browser_*`）

桌面侧公开接口收口为 **5 个原生 Cua 工具** + **1 个操作经验工具**：

1. **`list_windows`**：列出桌面窗口（支持按 `pid` 过滤），返回 `pid`、`window_id`、应用名与标题；只读、不抢物理桌面锁。
2. **`get_window_state`**：读取指定 `pid` / `window_id` 窗口的截图与 UI 树，返回 `snapshot_id`、`capture_id` 与 `element_token`；只读、不抢物理桌面锁。
3. **`run_steps`**：在同一会话内按顺序批执行 Cua 桌面步骤（支持 `element_token` 语义定位、背景输入 `delivery_mode="background"` 与 `foreground_fallback`），自动返回增量观察。
4. **`run_script`**：执行需要条件分支、循环或组合逻辑的 Cua QuickJS 脚本（默认触发高危确认门禁）。
5. **`cua_driver`**：统一按需调度其余 Cua 工具（如 `list` / `describe` / `launch_app` / `list_apps` / `zoom` / `get_desktop_state` / `bring_to_front` / `verify_state` / `get_guide` 等），避免在首轮系统提示中展开 30+ 个工具 schema。
6. **`jianlai_experience`**：本机操作经验与配方接口（`action="search" | "save" | "feedback" | "replay" | "patch"`）。

## 内置分发、会话隔离与视觉上下文治理

- **单可执行文件内嵌分发**：构建期由 `scripts/prepare_cua.py`（由 `src-tauri/build.rs` 调用）将 pinned fork commit 的 `cua-driver`（Windows 同时包含 `cua-driver-uia.exe`）gzip 压缩内嵌进 Nova 主程序；首次调用时按 SHA-256 校验释放到 `<nova_root>/drivers/cua-{version}-{commit8}-{arch}/`。
- **一会话一驱动、无监听端口**：每个 Lyra 会话在首次调用桌面工具时按需拉起 `cua-driver mcp --direct`（不绑定任何 TCP/HTTP 端口，不共享跨会话捕获状态）；`StdioConnection` 使用 32 MiB 响应上限，并跳过进程树强杀以免误杀驱动启动的 GUI 应用。
- **图片直出与防旧图重放**：
  - `lyra/mcp/cua.rs` 将驱动返回的 `image` 内容块解码落盘、只读头部解析像素尺寸，直接挂载到 `details.images` 送入视觉模型（无需额外 `read`）。
  - `zoom` 局部特写省略 `frameStream`，避免驱逐整窗主截图。
  - `lyra/provider.rs` 在 Cua 写操作成功但未返回新截图时，自动从 `EphemeralVisualWindow` 省略动作前旧图，防止模型对已关闭弹窗重复点击。
  - Windows 下 `agent_glow` 的 8ms 人类物理键鼠/Esc 检测在 `delivery_mode="foreground"` 期间实时护航，遇人工接管立即返回 `status="user_intervened"`。

## 构建与验证

- 离线或自定义产物构建：设置 `NOVA_CUA_ARCHIVE=/path/to/cua-driver-rs-*.zip`（或 `NOVA_CUA_SRC=/path/to/cua`）。
- Node Schema 校验：`node --test scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs`
- Rust 单测：`cargo test --manifest-path src-tauri/Cargo.toml --lib lyra::mcp::cua::tests` 与 `cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai_tools`
