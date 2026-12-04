# 剑来（jianlai）

支持按任务检索、成功后提炼和复用反馈的本机[操作经验](tool-experiences.md)：统一经由 `jianlai_experience`（`action=search | save | feedback`）读写与打分。

系统级桌面工具，与浏览器侧 **6 个 `browser_*` 工具**并存；浏览器网页操作统一使用 `browser_*`，原生桌面应用与跨窗口系统操作使用 `jianlai_*`。桌面输入经由 Enigo / Win32 `SendInput` 注入原生鼠标键盘事件，画面经由 Windows DXGI Desktop Duplication / WGC（Windows Graphics Capture）/ XCap 捕获，控件语义经由 Windows UI Automation（UIA）与 WinRT OCR（自绘界面补盲）提取，无外部 Playwright 或辅助模型依赖。

## 模型侧统一工具面（5 个 `jianlai_*` + 6 个 `browser_*`）

桌面侧公开接口收口为 **5 个 `jianlai_*` 工具**（与浏览器侧 `browser_tabs` / `browser_view` / `browser_act` / `browser_eval` / `browser_debug` / `browser_experience` 形成 5+6 架构）：

1. **`jianlai_windows`**：列出窗口或切窗。
   - `action="list"`（默认）：列出应用名、标题、PID、`windowId`、尺寸与 `monitorId`；支持 `query` 过滤，`observe=true` 同次附目标所在屏截图与 `[1][2]` 控件编号清单（不激活窗口）。
   - `action="activate"`：按 `windowId`（非 PID）激活目标窗口到前台，轮询前台确认（支持同 PID 模态对话框，15ms 轮询上限 360ms），并返回最新截图与控件清单。
2. **`jianlai_view`**：统一桌面观察（截图 + 快速 UIA 控件树 + Rust 离线 Set-of-Mark `[1][2]` 编号标注）。
   - `target="desktop" | "monitor" | "window" | "zoom"`；`windowId` 定位窗口所在显示器，`crop=true` 时在 Windows 上优先通过 **WGC（Windows Graphics Capture）** 紧裁剪目标窗口（抗遮挡、免小窗分辨率损失），不可用时回退显示器裁剪。
   - `screenshot=false`：只读 Windows UIA ControlView 控件树（不产图、极速、不占物理桌面锁），支持 `depth`（1–12）、`filter`/`query`、`maxItems`、`x/y` 或 `windowId`；有快照时换算成图片像素，无快照时返回屏幕物理像素（`coordinateSpace="screen-pixels"`）。
   - `controls=true`（默认）：截图时自动附带快速 UIA 控件清单、`overlay`（含安全空白点 `outsidePoint`）与 `scrollHint`；当 UIA 控件稀疏（如自绘/游戏/Canvas 桌面程序）时自动触发 **WinRT OCR** 识别可见文字按钮补盲并生成 `[编号]`。
   - `zoom`：传 `{id}` 按控件编号局部放大，或 `{x,y,width,height,space:"image"|"source"}` 裁剪放大；`maxEdge` 默认 1600（0 为原分辨率，或 640–3840，受模型视觉上限约束）。
3. **`jianlai_act`**：按顺序执行 1–16 个真实桌面动作（`click` / `double_click` / `move` / `drag` / `type` / `press` / `scroll` / `dismiss` / `wait`）。
   - 优先使用 `jianlai_view` 返回的控件编号 `id`（拖拽支持 `id` + `toId`），也可直接传图片像素坐标 `x/y`；`coordinateSpace="screen"` 时直接接受屏幕物理像素（不依赖快照、不返回反馈图）。
   - `snapshotId` 可省略：自动绑定本会话最新同模式、未过期未消费快照；显式传入旧 ID 不会静默替换。
   - `type` 默认 `clear=false`（不清空原有内容，防误删编辑器/聊天框）；支持传 `x/y` 先点击聚焦再回读焦点后输入；组合键支持 OEM 标点（`/`、`?`、`.`、`-`、`=` 等）与 `"Ctrl++"` 等快捷键写法。
   - `wait.ms` 允许 0–2000（默认 250），整批预校验：任一项参数非法则整批 `not_executed`。
   - 返回结构化变化摘要 `delta: { changed, foregroundChanged, newWindows, overlayChanged }`，便于模型与护栏快速判断动作是否产生真实界面进展。
4. **`jianlai_recall`**：按 `imagePath` 回看本会话历史截图（标记 `historical=true`），不创建可操作快照，不占物理桌面锁。
5. **`jianlai_experience`**：统一操作经验接口（`action="search" | "save" | "feedback"`）；`feedback` 枚举支持 `success` / `transient` / `precondition` / `invalid`（兼容映射旧值 `"failed" -> "invalid"`），不占物理桌面锁。

示例：

```js
jianlai_windows({ action: "list", query: "编辑器", observe: true })
jianlai_view({ target: "window", windowId: 123, crop: true })
jianlai_view({ target: "zoom", zoom: { id: 4 } })
jianlai_act({ actions: [{ action: "click", id: 4 }, { action: "type", text: "你好" }] })
jianlai_act({ actions: [{ action: "drag", id: 2, toId: 8 }] })
```

## 安全校验、权限预检与状态语义

- **UAC / UIPI / 锁屏 / RDP 预检（Windows）**：执行前台激活或输入前，检测目标窗口提权级别（UIPI 完整性等级）与桌面是否处于安全桌面/锁屏/断开 RDP 会话；无权写入的高权限窗口或不可交互桌面立即明确报错，不盲目注入无效事件。
- **零抓屏遮挡校验**：点击/双击/拖拽前不再做旧版像素邻域比对，改用 Win32 `WindowFromPoint` 与目标窗口/PID 校验配合快照时效、显示器布局、任务栏状态区及指针落点回读（±2 原生像素容差），避免额外抓屏开销并防止点穿遮挡窗口。
- **单次缩放防渗色**：排除区域（Nova/Butterfly 自身可见区域与系统原生时钟）在单次 `resize` 后外扩 `ceil(1/scale)+1` px，避免 Triangle 滤波边缘渗色造成误判变化。
- **状态语义**：
  - `not_executed`：尚未发送输入（参数错误、快照过期/模式不匹配、焦点/布局/UIPI 预检失败），附恢复观察图（即使 `feedback="none"`）。
  - `executed`：输入已发送（`verification="unverified"`，业务结果以最新图与 `delta` 为准）。
  - `needs_review`：批次可能部分执行，检查 `completedActions` / `error` 与新图，禁止盲目重放整批。
  - **可取消穿透**：会话取消或用户按 `Esc` 立即穿透到批次步间、拟人轨迹、剪贴板等待、收敛采样与锁等待。

## 统一物理桌面锁与并发模型

- 锁层级严格单向无环：**`physical_desktop_lock()`（进程级异步物理桌面门）→ `DESKTOP`（快照状态）→ `INPUT_LEASE`（前台输入租约）**，杜绝跨层重入死锁。
- **放行并发**：
  - 只读工具（`jianlai_view(screenshot=false)`、`jianlai_recall`、`jianlai_experience`、`browser_debug`、`browser_experience`、`browser_eval(view!=true)`、`browser_tabs(list)`）不获取物理桌面锁。
  - `jianlai` 后台模式（`background=true`）与无头浏览器（`browser_*` headless 模式）均不占用物理桌面锁；无头浏览器按 `(mode, tab)` 细粒度锁支持多标签并行并与剑来互不阻塞。
- **前台互斥**：前景 `jianlai` 与真实 Chrome 写操作统一经支持 `cancelled` 立即退出的物理桌面锁与 `INPUT_LEASE` 互斥，避免键鼠与切窗交错。

## 后台操作（macOS / Linux）

`jianlai_windows`、`jianlai_view`、`jianlai_act` 带 `background: true` 时不动真实光标、焦点与前台窗口，也不占用 `INPUT_LEASE` 或更新 `LAST_INJECTED`：

| 平台 | 机制 | 范围 |
|---|---|---|
| macOS | `CGEventPostToPid` 直接投递给窗口进程，截窗口自身像素 | 必须传 `windowId` |
| Linux | Nova 私有 Xvfb 座席（首次后台调用自动拉起，退出清理） | 仅桌面视图，不传 `windowId`/`monitorId` |
| Windows | 单输入队列，不支持 | 明确报错，绝不回退真实前台 |

## 截图管线、短窗口收敛与 KV Cache 优化

- **编码与标注**：截图统一输出快速 JPEG（quality 82），由 Rust 端绘制高对比 `[1][2]` Set-of-Mark 编号；`raw_hash + dimensions + som_signature` 相同时走零解码快路径直接复用。
- **DXGI 与 WGC 后端（Windows）**：
  - 整屏默认走 DXGI Desktop Duplication（零拷贝 `Arc<RgbaImage>`，HDR/旋转屏自动负缓存回退 XCap）。
  - `crop=true` 时优先走 WGC（`RoInitialize` 后探测 `IsSupported()` + RAII `Close()` 守卫），失败自动回退显示器裁剪。
- **UIA 健壮性**：单点查询失败跳过不中断整棵树、重复兄弟节点防死循环 `break`、卡死 UIA worker 剥离重建并在结果附 `uiaWarning`；非列表容器可走 `TreeScope_Children` 快速遍历（`List`/`Table`/`Tree`/`DataGrid` 保持完整遍历）。
- **短窗口收敛采样**：主动观察仅采 1 帧；交互动作与 `activate` 后启用短窗口收敛采样（每 140ms 复采，最多 4 帧，忽略 ≤2 个 32×32 格的光标闪烁微动），静止时 2 帧即返回 `settled`，动画画面达上限返回最新帧 `timed_out`。
- **KV Cache 友好截图流**：
  - 历史旧消息零改写；连续 `unchanged` 帧通过前向引用（`Embed::UnchangedRef`）去重不重复嵌图。
  - 按分桶批量淘汰（`KEEP_FRAMES=2`、`FRAME_EVICT_STEP=4`、`MAX_ACTIVE_FRAMES=6`），连续 6 步内保持 Prompt 前缀 100% 稳定，大幅提升 Prompt Cache 命中率；Token 估算与发送链路复用同一算法。
  - 视觉工具 `details` 经 `slim_visual_details` 瘦身，避免超大 DOM/控件文本重复落盘到 `rollout.jsonl` 或常驻内存。

## 自动化 MCP 与遥测

- `automation_mcp` 默认 `tool_profile="full"`（同时暴露完整工具集），可选 `tool_profile="minimal"` 精简模式；内部使用 `watch<RunSignal>` 零丢唤醒、SSE 实时进度流、首次 `run` 取消追踪、`SESSION_IDLE_TTL=30min` 与 `CHUNK_READ_TIMEOUT=30s`。
- Lyra 工具调用自动写入会话级 `metrics.jsonl`（记录 `tool`、`durationMs`、`lockWaitMs`、`isError`、`unchanged`、`compactedBytes`），便于离线定位慢步骤与锁竞争。
- 截图仍返回 `timingsMs`（`capture` / `resize` / `encodeAndSave` / `other` / `total`）；基准测试可运行 `cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai::tests::screenshot_pipeline_benchmark -- --ignored --nocapture`。

## 剑谱（用户演示录制，Windows）

- 全局快捷键（默认 `Alt+R`）或 Butterfly 面板录制用户桌面操作，暖金色光效与剑来天蓝光效通过 `INPUT_LEASE` 互斥。
- AI 学习整理后经由 `jianlai_experience(action="save", recordingId=...)` / `browser_experience(action="save", recordingId=...)` 写入知识图谱，标记 `source=demo` / `verification=user_demonstrated`。

## 应用规则的渐进式披露

各应用特化规则保存在 `scripts/jianlai-apps.json`，仅在观察到匹配应用时按会话每轮追加一次 `appRules`（与 `experienceHint` 共用去重），不污染全局核心提示词。

## 平台与验证

- **Windows**：Per-Monitor V2 DPI 感知；可见天蓝呼吸光效（`WDA_EXCLUDEFROMCAPTURE` + 鼠标穿透 + `Esc` 急停）。
- **macOS**：需授予「屏幕录制」与「辅助功能」权限。
- **Linux**：仅支持 X11 + EWMH（拒绝 Wayland）；官方构建基线 Ubuntu 24.04（glibc 2.39），需 `libpipewire-0.3-dev libspa-0.2-dev libgbm-dev libclang-dev`。
- **回归测试**：
  - 一键脚本：`powershell -NoProfile -File .\scripts\verify-automation.ps1`
  - Node Schema 与扩展测试：`node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs`
  - Rust 单测：`cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai`（真实桌面 `--ignored` 测试仅在空闲测试机手动运行）。
