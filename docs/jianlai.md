# 剑来（jianlai）

支持按任务检索、成功后提炼和复用反馈的本机[操作经验](tool-experiences.md)：统一经由 `jianlai_experience`（`action=search | save | feedback`）读写与打分。

系统级桌面工具，与浏览器侧 **6 个 `browser_*` 工具**并存；浏览器网页操作统一使用 `browser_*`，原生桌面应用与跨窗口系统操作使用 `jianlai_*`。桌面输入经由 Enigo / Win32 `SendInput` 注入原生鼠标键盘事件，画面经由 Windows DXGI Desktop Duplication / WGC（Windows Graphics Capture）/ XCap 捕获，控件语义经由 Windows UI Automation（UIA）与 WinRT OCR（自绘界面补盲）提取，无外部 Playwright 或辅助模型依赖。

## 模型侧统一工具面（5 个 `jianlai_*` + 6 个 `browser_*`）

桌面侧公开接口收口为 **5 个 `jianlai_*` 工具**（与浏览器侧 `browser_tabs` / `browser_view` / `browser_act` / `browser_eval` / `browser_debug` / `browser_experience` 形成 5+6 架构）：

1. **`jianlai_windows`**：列出窗口或切窗。
   - `action="list"`（默认）：列出应用名、标题、PID、`windowId`、尺寸与 `monitorId`；支持 `query` 过滤，`observe=true` 同次附目标所在屏截图与 `[1][2]` 控件编号清单（不激活窗口）。
   - `action="activate"`：按 `windowId`（非 PID）激活目标窗口到前台，轮询前台确认（支持同 PID 模态对话框，15ms 轮询上限 360ms），并返回最新截图与控件清单。
2. **`jianlai_view`**：统一桌面观察（截图 + 快速 UIA 控件树 + Rust 离线 Set-of-Mark `[1][2]` 编号标注）。
   - `target="desktop" | "monitor" | "window" | "zoom"`；`windowId` 定位窗口所在显示器，`crop=true`（需搭配 `windowId`）在 Windows 上优先通过 **持久 WGC 会话池（Windows Graphics Capture，按 `EXTENDED_FRAME_BOUNDS - GetWindowRect` 裁剪 DWM 透明阴影边，仅在 `SetIsBorderRequired(false)` 生效时常驻，兼容 WARP 回退）** 紧裁剪目标窗口（抗遮挡、免小窗分辨率损失），`Shot` 独立记录 `wgc_window` 与 `host_monitor_id` 闭环校验窗口状态。
   - `screenshot=false`：只读 Windows UIA ControlView 控件树（不产图、极速、不占物理桌面锁），支持 `depth`（1–12）、`filter`/`query`、`maxItems`、`x/y` 或 `windowId`；有快照时换算成图片像素，无快照时返回屏幕物理像素（`coordinateSpace="screen-pixels"`）。
   - `controls=true`（默认）：截图时自动附带快速 UIA 控件清单、`overlay`（含安全空白点 `outsidePoint`）与 `scrollHint`；仅在显式 `jianlai_view` 且剔除顶部 44px 标题栏后主客户区 UIA 控件 `<3` 时对客户区裁剪图触发 **WinRT OCR**（`<=180ms` 超时 + `IAsyncOperation::Cancel()` + 无语言包负缓存 + `gap>1.4*avg_word_height` 短语切分）补盲，热路径 `activate`/`act` 不跑全屏同步 OCR。
   - `zoom`：传 `{id}` 按控件编号局部放大，或 `{x,y,width,height,space:"image"|"source"}` 裁剪放大（自动附 `zoomNotice` 与局部坐标系提醒）；`maxEdge` 默认 1600（0 为原分辨率，或 640–3840，受模型视觉上限约束）。
3. **`jianlai_act`**：按顺序执行 1–16 个真实桌面动作（`click` / `double_click` / `toggle` / `select` / `move` / `drag` / `type` / `press` / `scroll` / `dismiss` / `wait` / `wait_until`）。
   - **Windows UIA 语义直调引擎（Semantic Direct Action）**：`click`/`type`/`toggle`/`select`/`scroll` 支持 `mode="auto" | "semantic" | "physical"`（默认 `auto`）。对标准桌面控件优先经 UIA `Invoke` / `Value::SetValue` / `Toggle` / `SelectionItem` / `ExpandCollapse` / `Scroll` 直调（250ms 超时 + 回读校验），未生效时无缝回退物理键鼠，将标准控件延迟从 ~600ms 压至 15–25ms 并支持准后台抗遮挡操作。
   - **事件驱动等待 `wait_until`**：支持 `condition="control_appear" | "control_disappear" | "window_title" | "screen_change"`（`timeoutMs` 500–60000、`pollMs` 100–2000，全链路可取消），替代盲 `wait` 轮询。
   - **Text-First 反馈 `feedback="elements"` + `elementsDiff`**：确定性操作可设 `feedback="elements"` 免截屏直出结构化控件清单与增量 `elementsDiff`（`+新增 / -消失 / ~变更`）。
   - 优先使用 `jianlai_view` 返回的控件编号 `id`（拖拽支持 `id` + `toId`），也可直接传图片像素坐标 `x/y`；`coordinateSpace="screen"` 时直接接受屏幕物理像素（不依赖快照、不返回反馈图）。
   - `snapshotId` 可省略：自动绑定本会话最新同模式、未过期未消费快照；显式传入旧 ID 不会静默替换。
   - `type` 默认 `clear=false`（不清空原有内容，防误删编辑器/聊天框）；`ConsoleWindowClass` 优先试 `Ctrl+V`、`KEYEVENTF_UNICODE` 回退正确发送 `VK_RETURN`/`VK_TAB`；组合键内置 **中文 IME 自动切英文 RAII 护航（`ImeEnglishGuard`）**、支持 OEM 标点（`/`、`?`、`.`、`-`、`=` 等）与 `"Ctrl++"` 快捷键写法；混合 DPI 场景下末段用 `SetCursorPos` + 零增量 `MOUSEEVENTF_MOVE` 同步校准落点。
   - `wait.ms` 允许 0–10000（默认 250），整批预校验：任一项参数非法则整批 `not_executed`。
   - 返回结构化变化摘要 `delta: { changed, foregroundChanged, newWindows, overlayChanged, focus }`（复用单次 UIA 遍历缓存的 `HasKeyboardFocus`，去噪 DirectUI 顶层窗口误导性 `editable: false`）。
4. **`jianlai_recall`**：按 `imagePath` 回看本会话历史截图（标记 `historical=true`），不创建可操作快照，不占物理桌面锁。
5. **`jianlai_experience`**：统一操作经验与跨应用确定性配方接口（`action="search" | "save" | "feedback" | "replay"`）。
   - `save` 可附带结构化参数化配方 `program: RecipeStep[]`（支持跨 `chrome` / `jianlai` 步骤、`{{param}}` 占位符、`expect` 断言与 `confirm` 高危标记）；`feedback` 枚举支持 `success` / `transient` / `precondition` / `invalid`（兼容映射旧值 `"failed" -> "invalid"`）；`replay` 按 `routeId` + `params` 执行 0-LLM-Turn 确定性回放，遇 `confirm=true` 暂停等待确认、遇单步漂移仅将失败步骤交回 LLM 局部自愈并回写 `patch_recipe_step`。`search`/`save`/`feedback` 不占物理桌面锁，`replay` 获取物理桌面锁。

示例：

```js
jianlai_windows({ action: "list", query: "编辑器", observe: true })
jianlai_view({ target: "window", windowId: 123, crop: true })
jianlai_view({ target: "zoom", zoom: { id: 4 } })
jianlai_act({ actions: [{ action: "click", id: 4 }, { action: "type", text: "你好" }] })
jianlai_act({ actions: [{ action: "drag", id: 2, toId: 8 }] })
```

## 安全校验、权限预检与状态语义

- **8ms 人类物理键鼠优雅退让 + `Esc` 急停（Windows）**：`agent_glow` 常驻低级键鼠钩子（`WH_MOUSE_LL` + `WH_KEYBOARD_LL`），严格过滤注入标记（`INJECTED` / `LOWER_IL_INJECTED`）与 `<=3px` 微抖，记录 `LAST_PHYSICAL_USER_MS` 与物理 `Esc`。在 `glide`（每 8ms 步进）、`activate`、`act` 步间以及有头真实 Chrome 写操作前后/执行中（8ms 监视器）实时检测；人类一旦移动鼠标、敲键或按 `Esc`，立即放手返回 `status="user_intervened"`，绝不与人争抢键鼠（无头 Chrome 与后台模式不受影响）。
- **Chrome ↔ 剑来 自动 `handoff`**：有头真实 Chrome `browser_act` 前后执行 `<0.2ms` 只读 `jianlai::foreground_window_summary()` 探测；若前台从浏览器切至非浏览器窗口（如 `#32770` 原生文件/保存/打印框、Windows 安全认证框或微信/企微/飞书/WPS 等外部桌面程序），自动在 `delta.handoff` 注入目标 `windowId`/`app`/`class`/`title` 与一步切入 `jianlai_view(target="window", windowId)` 的 `suggestedCall`。
- **UAC / UIPI / 锁屏 / RDP 预检（Windows）**：执行前台激活或输入前，先读 `GetLastError` 并经 `OnceLock` 自检 + 250ms TTL `check_session_ready` 检测目标窗口提权级别（UIPI 完整性等级、PPL/SYSTEM 提示）与安全桌面/锁屏/断开 RDP 会话；支持 UWP `CoreWindow` 解析与原生弹层白名单。
- **零抓屏遮挡校验**：点击/双击/拖拽前不再做旧版像素邻域比对，改用 Win32 `WindowFromPoint` 与目标窗口/PID 校验配合快照时效、显示器布局/WGC 窗口状态、任务栏状态区及指针落点回读（±2 原生像素容差），避免额外抓屏开销并防止点穿遮挡窗口。
- **单次缩放防渗色**：排除区域（Nova/Butterfly 自身可见区域与系统原生时钟）在单次 `resize` 后外扩 `ceil(1/scale)+1` px，避免 Triangle 滤波边缘渗色造成误判变化。
- **状态语义**：
  - `not_executed`：尚未发送输入（参数错误、快照过期/模式不匹配、焦点/布局/UIPI 预检失败），附恢复观察图（即使 `feedback="none"`）。
  - `executed`：输入已发送（`verification="unverified"`，业务结果以最新图与 `delta` 为准）。
  - `user_intervened`：检测到人类物理操作鼠标/键盘或按 `Esc` 急停，已主动放手。
  - `needs_review`：批次可能部分执行，检查 `completedActions` / `error` 与新图，禁止盲目重放整批。
  - **可取消穿透**：会话取消、超时（`CancelOnDrop` 派生 `call_cancel`）或用户按 `Esc` 立即穿透到批次步间、拟人轨迹、剪贴板等待、收敛采样与锁等待，彻底杜绝超时后幽灵键鼠继续执行。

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

## 截图管线、短窗口收敛、`jjj.zip` 性能根治与 KV Cache 优化

- **非泛型编码/缩放快路径（根治 NovaDev `opt-level=0` 40× 退化）**：`resize_rgba_fast` 改非泛型 `DynamicImage::ImageRgba8(...).resize_exact(..., Triangle).into_rgba8()`，`visual_guard::encode_jpeg` 与 `browser/annotate` 改非泛型 `DynamicImage::into_rgb8()` + `JpegEncoder::encode(..., Rgb8)`（完整命中 `image` crate `opt-level=3` 预编译体）；DXGI/WGC 32-bit 单遍 `bgra_row_to_rgba`；静态帧走 `Arc::ptr_eq` 零缩放短路；`raw_hash + dimensions + som_signature` 相同时走零解码快路径直接复用。
- **DXGI 硬件脏矩形、HDR 与持久 WGC 池（Windows）**：
  - 整屏默认走 DXGI Desktop Duplication（`GetFrameDirtyRects` 硬件脏矩形零拷贝 Settle、`DuplicateOutput1` HDR 直出、静态帧 `Arc<RgbaImage>` 零拷贝复用，异常自动负缓存回退 XCap）。
  - `crop=true` 走按 HWND LRU 缓存的持久 WGC 会话池（`RoInitialize` 后探测 `IsSupported()` + RAII `Close()` + 阴影裁剪 + WARP 回退；仅在 `SetIsBorderRequired(false)` 成功时常驻，防老 Win10 残留黄框）。
- **事件驱动 UIA 缓存与健壮性**：`uia.rs`/`ocr.rs` 使用 `sync_channel(1)` + worker ready 握手消灭冷启忙竞态；`FocusVersionHandler`（`IUIAutomationFocusChangedEventHandler`）+ 1200ms TTL 实现静态画面 0ms 缓存复用；Electron 窗口支持 `WM_GETOBJECT` 懒唤醒；单点查询跳过、重复兄弟 `break`、`DetachedGuard` 自动回收 `leaked_workers` 并在异常时附 `uiaWarning`。
- **防过早截屏错切收敛采样**：交互末步保留 `130ms` 延迟，收敛间隔 `SETTLE_INTERVALS=[120, 140, 160]ms`，禁止 Sample 1 无变化叠加 Sample 2 DXGI `NoUpdate(Arc::ptr_eq)` 首轮早退，彻底根治点击后 UI 尚未重绘就截回旧画面的问题（忽略 ≤2 个 32×32 格的光标闪烁微动）。
- **KV Cache 友好截图流与 413 兜底**：
  - 历史旧消息零改写；连续 `unchanged` 帧经 `Embed::UnchangedRef`（带磁盘存在性校验）去重，并行多图合并为单条 `user` 消息；Anthropic 启用 4 处 `cache_control` 断点；`zoom`/`region` 裁剪图显式注入局部坐标范围提醒 `ZOOM CROP {w}x{h}`。
  - 分桶批量淘汰（`KEEP_FRAMES=2`、`FRAME_EVICT_STEP=4`、`MAX_ACTIVE_FRAMES=6`）+ HTTP 413 二阶段降级兜底（无未分组旧图可裁时按最旧优先将各 `frameStream` 削减至仅留最新 1 帧）；`EffortGovernor` 2.0 视觉低熵步带 3 轮滞回锁定护航 KV Cache。
  - 视觉工具 `details` 经 `slim_visual_details` 瘦身，`EV_UPDATE` 不再重复下发 32KB 视觉 JSON。

## 自动化 MCP、高危确认、遥测与剑谱

- `automation_mcp` 默认 `tool_profile="full"`，持久化到 `automation-mcp-profiles.json`；补齐线程创建前预取消消费与 `cancelled_threads` 空窗、原子 `running` 占坑、SSE `: keepalive` 保活与写错断连即时取消、`Content-Length` 提前 EOF 报 400。
- **高危操作分层确认**：`detect_high_risk_action` 识别显式 `confirm: true`、支付/转账/不可逆删除/对外发布与 `Shift+Delete`；前台经 `EV_PERMISSION` 弹出确认卡片（「允许一次 / 本会话信任 / 拒绝」），后台 MCP 干净暂停返回 `status="needs_confirmation"` + `confirm_token`。
- **遥测与离线复盘**：Lyra 异步写入有界滚动 `metrics.jsonl`（4MiB / 2000 行轮转，修正 `cacheHitRate` 分母）；会话结束离线运行 `analyze_session_outcomes_async` 沉淀高频避坑 `pitfalls` 并对连续 2 次失败的路径自动降权（`auto_demoted`）。
- **剑谱（Windows）**：全局快捷键（默认 `Alt+R`）或 Butterfly 面板录制用户桌面操作，同步抓取 UIA `controlRole`/`controlName`/`automationId` 锚点并覆盖 Chrome/Edge/Brave/Arc URL，暖金光效与剑来天蓝光效经 `INPUT_LEASE` 互斥。

## 应用规则的双键渐进式披露

各应用特化规则保存在 `scripts/jianlai-apps.json`，保留 PE `FileDescription` 并附带 `exe_stem` + `.exe` 双键统一匹配 `appRules`（带短 ASCII token 词边界防护防误中）与 `tool_experience`，仅在观察到匹配应用时按会话每轮追加一次。

## 平台与验证

- **Windows**：Per-Monitor V2 DPI 感知；可见天蓝呼吸光效（`WDA_EXCLUDEFROMCAPTURE` + 鼠标穿透 + `Esc` 急停 + 8ms 人类退让）。
- **macOS**：需授予「屏幕录制」与「辅助功能」权限；快捷键与粘贴全面改用 ANSI 物理键码 `Key::Other(cg_keycode)` 绕开非主线程 Carbon TIS `SIGTRAP` 崩溃，`pbcopy`/`pbpaste` 固定 `LC_CTYPE=UTF-8`，优先 `AXFrontmost` 激活并启用 `AXEnhancedUserInterface`/`AXManualAccessibility` 唤醒。
- **Linux**：仅支持 X11 + EWMH（拒绝 Wayland）；官方构建基线 Ubuntu 24.04（glibc 2.39），需 `libpipewire-0.3-dev libspa-0.2-dev libgbm-dev libclang-dev`。
- **回归测试与 L1 Benchmark**：
  - 一键脚本：`powershell -NoProfile -File .\scripts\verify-automation.ps1`（加 `-Bench` 同步跑离线 L1 基准）
  - 离线 L1 Benchmark：`node bench/automation-fixtures/run-bench.mjs --self-test`（8 场景离线套件）
  - Node Schema 与扩展测试：`node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs`
  - Rust 单测：`cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai` 与 `agent_glow`（真实桌面 `--ignored` 测试仅在空闲测试机手动运行）。
