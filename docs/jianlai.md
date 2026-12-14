# 剑来与 Cua Driver

Nova 的 Lyra 桌面场景默认启动 [Cua Driver 0.73.7](https://github.com/trycua/cua/releases/tag/cua-driver-rs-v0.73.7)。驱动直接操作这台电脑上的应用。它不创建虚拟机，也不安装后台服务。运行时无需 Python、Node 或单独配置 MCP。网页仍可交给 Nova 的 Chrome 工具。

## 从一次任务开始

可以直接对 Nova 说「用剑来在后台找到已打开的记事本，输入一行测试文字。如果需要切到前台就停下，不要保存。」

| 工具 | 用法 |
| --- | --- |
| `jianlai_list_windows` | 按应用名或 PID 找窗口。核对标题、进程和窗口编号。 |
| `jianlai_get_window_state` | 用 `pid` 和 `window_id` 观察窗口。用 `query` 缩小范围，复查时用 `since: "latest"`。需要截图时传 `include_screenshot: true`。 |
| `jianlai_run_steps` | 将已知动作合成一批，传 `observe: {}` 获取最后的变化。中途失败时先查失败步骤和已执行的动作。 |
| `jianlai_run_script` | 在驱动的 JavaScript 沙箱内按界面状态分支、等待和循环。遵从 Nova 的高风险操作确认设置。 |
| `jianlai_driver` | 用 `tool: "list"` 查看当前平台支持的工具。用 `tool: "describe", args: {"name":"zoom"}` 查询定义。传原生工具名及 `args` 直接调用。需要完整结构化返回时在外层传 `structured: true`。 |

每个 Nova 会话按需启动独立的驱动进程，复用其隐式会话。快照与截图标识只对原目标、原会话有效。不要把旧剑来的编号、Chrome 的坐标或其他窗口的截图用于输入。Chrome 遇到文件框时会建议读取对应进程和窗口，无法确定进程时先列出窗口。

使用后台模式时，窗口遮挡、应用控件支持程度和操作系统权限都会影响结果。运行时没有主动启用前台回退。只有用户明确允许前台操作时才使用 `delivery_mode: "foreground"` 或 `foreground_fallback`。显式前台输入、切窗和前台回退纳入 Nova 原有确认策略。开启自动确认或已经允许整个会话时不会重复弹窗。Windows 的显式前台操作和脚本受用户接管检测保护。取消、超时或断线会关闭本次驱动进程，已执行的操作无法撤销，重新观察后再继续。结束任务可调用 `end_session`。

## 构建与验证

构建机需要 Python 3。首次构建从官方 Release 下载目标架构的 binary 压缩包，按固定 SHA-256 校验，只嵌入驱动可执行文件和 Windows UIA 辅助程序。离线构建可设置 `NOVA_CUA_ARCHIVE` 指向对应原始压缩包的绝对路径。运行时将文件解压到 Nova 数据目录的 `drivers` 下，启动前检查哈希。[许可与第三方声明](CUA-NOTICES.md)随驱动一起释放。不包含可选视觉模型。

不提升 Nova 权限。Windows 受保护应用可能拒绝访问。macOS 需用户为宿主授予必要的辅助功能和屏幕录制权限。Linux 依赖当前图形会话及系统可访问性服务，Wayland 能力取决于桌面环境。

```sh
node --test scripts/jianlai-tools.test.mjs
cargo test --manifest-path src-tauri/Cargo.toml --lib lyra::mcp::cua
cargo test --manifest-path src-tauri/Cargo.toml --lib cua_is_session_scoped
```

Windows 交互验收会临时打开两个测试窗口，读取控件树与截图，在后台填写测试框，通过测试窗口自身事件核对结果，并比较操作前后的焦点与鼠标位置。运行期间请保持桌面解锁，不要动鼠标。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib cua_windows_background_roundtrip -- --ignored --nocapture
```

## 兼容范围

保留 `jianlai_experience` 和 `jianlai_recall`。旧配方、旧截图回看和原有上下文服务的旧接口仍走原引擎。新快照不能交给旧引擎回放。下面保留旧实现的接口和维护说明，供排查旧配方时查阅。

---

# 旧版剑来接口与实现

支持按任务检索、成功后提炼和复用反馈的本机[操作经验](tool-experiences.md)：统一经由 `jianlai_experience`（`action=search | save | feedback`）读写与打分。

系统级桌面工具，与浏览器侧 **6 个 `browser_*` 工具**并存；浏览器网页操作统一使用 `browser_*`，原生桌面应用与跨窗口系统操作使用 `jianlai_*`。桌面输入经由 Enigo / Win32 `SendInput` 注入原生鼠标键盘事件，画面经由 Windows DXGI Desktop Duplication / WGC（Windows Graphics Capture）/ XCap 捕获，控件语义经由 Windows UI Automation（UIA）与 WinRT OCR（自绘界面补盲）提取，无外部 Playwright 或辅助模型依赖。

## 模型侧统一工具面（5 个 `jianlai_*` + 6 个 `browser_*`）

桌面侧公开接口收口为 **5 个 `jianlai_*` 工具**（与浏览器侧 `browser_tabs` / `browser_view` / `browser_act` / `browser_eval` / `browser_debug` / `browser_experience` 形成 5+6 架构）：

1. **`jianlai_windows`**：列出窗口或切窗。
   - `action="list"`（默认）：列出应用名、标题、PID、`windowId`、尺寸与 `monitorId`；支持 `query` 过滤（无匹配时回退返回完整窗口列表并标注 `queryMatched=false`），`observe=true` 同次附目标所在屏截图与 `[1][2]` 控件编号清单（不激活窗口）。
   - `action="activate"`：按 `windowId`（非 PID）激活目标窗口到前台，轮询前台确认（支持同 PID 模态对话框，15ms 轮询上限 360ms），并返回最新截图与控件清单。
2. **`jianlai_view`**：统一桌面观察（截图 + 快速 UIA 控件树 + Rust 离线 Set-of-Mark `[1][2]` 编号标注）。
   - `target="desktop" | "monitor" | "window" | "zoom"`；`windowId` 定位窗口所在显示器，`crop=true`（需搭配 `windowId`）在 Windows 上优先通过 **持久 WGC 会话池（Windows Graphics Capture，按 `EXTENDED_FRAME_BOUNDS - GetWindowRect` 裁剪 DWM 透明阴影边，仅在 `SetIsBorderRequired(false)` 生效时常驻，兼容 WARP 回退）** 紧裁剪目标窗口（抗遮挡、免小窗分辨率损失），`Shot` 独立记录 `wgc_window` 与 `host_monitor_id` 闭环校验窗口状态。
   - `screenshot=false`：只读 Windows UIA ControlView 控件树（不产图、极速、不占物理桌面锁），支持 `depth`（1–12）、`filter`/`query`、`maxItems`、`x/y` 或 `windowId`；有快照时换算成图片像素，无快照时返回屏幕物理像素（`coordinateSpace="screen-pixels"`）。
   - `controls=true`（默认）：截图时自动附带快速 UIA 控件清单、`overlay` 与 `scrollHint`（常规抓屏不做耗时外部空白点探测，`outsidePoint` 留空/省略，避免盲点误触）；仅在显式 `jianlai_view` 且剔除顶部 44px 标题栏后主客户区 UIA 控件 `<3` 时对客户区裁剪图触发 **WinRT OCR**（`<=180ms` 超时 + `IAsyncOperation::Cancel()` + 无语言包负缓存 + `gap>1.4*avg_word_height` 短语切分）补盲，热路径 `activate`/`act` 不跑全屏同步 OCR。
   - `zoom`：传 `{id}` 按控件编号局部放大，或 `{x,y,width,height,space:"image"|"source"}` 裁剪放大（自动附 `zoomNotice` 与局部坐标系提醒）；`maxEdge` 默认 1600（0 为原分辨率，或 640–3840，受模型视觉上限约束）。
3. **`jianlai_act`**：按顺序执行 1–16 个真实桌面动作（`click` / `double_click` / `toggle` / `select` / `move` / `drag` / `type` / `press` / `scroll` / `dismiss` / `wait` / `wait_until`）。
   - **混合执行与 Windows UIA 语义直调（`mode="auto" | "semantic" | "physical"`，默认 `auto`）**：
     - 前台 `mode="auto"` 下，`click`/`type` 默认走平滑物理输入（Windows `timeBeginPeriod(1)` 精度护航 + 侧向弧度封顶 `<=20px` 的平滑 Bezier 轨迹、点击驻留与剪贴板/Unicode 文本输入），保证与自定义/网页控件一致的真实焦点与事件流；`toggle`/`select`/`scroll` 优先尝试 UIA 语义模式（`Toggle` / `SelectionItem` / `Scroll` / `ScrollItem::ScrollIntoView`），仅在明确的前置未命中时无缝回退物理键鼠（已确认的 `Toggle::Ok` 保留防二次翻转保护，非幂等 `toggle`/`click` 超时不盲目回退物理点击）。
     - 显式 `mode="semantic"` 或 `background=true` 时对标准桌面控件经 UIA `Invoke` / `Value::SetValue`（密码框跳过明文回读、`\r\n` 换行归一校验）/ `Toggle` / `SelectionItem` / `ExpandCollapse` / `Scroll` / `LegacyIAccessible::DoDefaultAction` 直调并回读校验。
   - **直达点击、显式 `dismiss` 与 `delta.enabledActions`**：不做隐式 Mode A `preDismiss` 绕路盲点——点击目标直接落到请求控件或坐标；需要收起弹层时显式调用 `action="dismiss"`，由运行时惰性执行有界实时 UIA 命中校验的空白点点击，失败时回退 `Escape`（保留微信/企微主窗口防最小化到托盘护栏）。若动作后此前禁用的按钮变为可用，会在 `delta.enabledActions` 与顶层摘要中如实提示。
   - **拟人操作、全栈拖拽与实时语义定位 `target`**：
     - 混合 DPI 多屏物理虚拟桌面边界经 `EnumDisplayMonitors` 实时聚合（零跨屏接缝跳变），`glide: true` 与 `glide: false` 拖拽末端统一经 `finalize_pointer_landing` 精确校准。
     - 拟人 `drag` 支持 `id -> toId`、`to: { id }` / `to: { x, y }`、`(x,y) -> (toX,toY)` 及 `coordinateSpace="screen"` 跨应用文件/图片拖拽（Explorer/微信 ↔ Chrome），起止双端均校验 Nova 自身 PID 与 UIPI 权限；内置悬停驻留（~35ms）、防丢帧起步步进、OLE `DragEnter`/`DragOver` 落点驻留（~45ms），若中途取消或人类介入则先发 `VK_ESCAPE`（+15ms）再松键，杜绝误投到随机目录。
     - 支持批内实时控件定位 `target: { name, role?, automationId?, exact? }`（适配前序动作刚弹出的菜单或 `#32770` 对话框按钮）。
   - **事件驱动等待 `wait_until` 与因果收敛 `ReactiveUiBus`**：`wait_until` 支持 `control_appear` / `control_disappear` / `window_title` / `screen_change`（兼容 WGC 与 DXGI）；Windows 常驻进程外 `SetWinEventHook(WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)` 追踪窗口结构与属性序列号，实现 **28–65ms 因果静默收敛**与 UIA 树缓存即时失效。
   - **Text-First 反馈 `feedback="elements" | "auto"` + UIA 可操作快照签发**：`jianlai_view(screenshot=false)` 与 `jianlai_act(feedback="elements" | "auto")` 自动签发带 `[1..N]` 控件映射的 UIA 快照（`snapshotId`），后续 `jianlai_act` 可直接按 `id` 继续点击/输入；`feedback="auto"` 在整批语义校验成功且焦点未切窗时自动走免截屏极速反馈，否则自动回退截屏。
   - `coordinateSpace="screen"` 除指针与跨栈拖拽外，支持显式带屏幕物理坐标 `(x, y)` 的 `type(x, y, text)` 与 `dismiss(x, y)`。
   - `snapshotId` 可省略：自动绑定本会话最新同模式、未过期未消费快照；显式传入旧 ID 不会静默替换。
   - `type` 默认 `clear=false`（不清空原有内容，防误删编辑器/聊天框）；常规粘贴确认超时 `PASTE_ACK=1200ms`，`KEYEVENTF_UNICODE` 回退严格限定于终端与密码/凭据控件（按 UTF-16 代理对安全分片，正确发送 `VK_RETURN`/`VK_TAB`），避免向未聚焦页面或单键快捷键应用盲打；组合键内置 **中文 IME 自动切英文 RAII 护航（`ImeEnglishGuard`）**、支持 OEM 标点（`/`、`?`、`.`、`-`、`=` 等）与 `"Ctrl++"` 快捷键写法；混合 DPI 场景下末段用 `SetCursorPos` + 零增量 `MOUSEEVENTF_MOVE` 同步校准落点。
   - `wait.ms` 允许 0–10000（默认 250），整批预校验：任一项参数非法则整批 `not_executed`。
   - 返回结构化变化摘要 `delta: { changed, foregroundChanged, newWindows, overlayChanged, focus, enabledActions }`（复用单次 UIA 遍历缓存的 `HasKeyboardFocus`，去噪 DirectUI 顶层窗口误导性 `editable: false`；常规已派发点击省略冗余 `actionReceipts`，仅在失败/未派发或语义已校验时保留）。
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

- **8ms 人类物理键鼠优雅退让 + `Esc` 急停（Windows）**：`agent_glow` 常驻低级键鼠钩子（`WH_MOUSE_LL` + `WH_KEYBOARD_LL`），严格过滤注入标记（`INJECTED` / `LOWER_IL_INJECTED`）与轻微误碰（`<=20px` 鼠标微动），记录 `LAST_PHYSICAL_USER_MS` 与物理 `Esc`。在 `glide`（每 8ms 步进）、`activate`、`act` 步间以及有头真实 Chrome 写操作前后/执行中（8ms 监视器）实时检测；人类一旦明显移动鼠标、点击、敲键或按 `Esc`，立即放手返回 `status="user_intervened"`，绝不与人争抢键鼠（无头 Chrome 与后台模式不受影响）。
- **Chrome × 剑来 双向深度协同（Co-Op）**：
  - 正向探测：导出 `scan_browser_native_overlays(browser_pid)`（2–6ms 剪枝 `UIA_Document` 极速扫描 Chromium 权限/WebAuthn/密码/下载气泡、`#32770` 文件/打印框与 `Credential Dialog Xaml Host`）与 `<0.2ms` `browser_render_widget_screen_rect(browser_pid, title_hint)`（读取 `Chrome_RenderWidgetHostHWND` 物理屏幕矩形 `[sx, sy, pw, ph, dpi]` 供跨栈拖拽对齐）。
  - 反向交接：当 `jianlai_act` 确认或关闭原生文件框/安全弹窗并使前台焦点回到浏览器主窗口时，自动在顶层与 `delta.handoff` 输出 `{ target: "browser", reason: "dialog_closed_to_browser", windowId, nextTool: "browser_view" }`。
- **UAC / UIPI / 锁屏 / RDP 预检（Windows）**：执行前台激活或输入前，先读 `GetLastError` 并经 `OnceLock` 自检 + 250ms TTL `check_session_ready` 检测目标窗口提权级别（UIPI 完整性等级、PPL/SYSTEM 提示）与安全桌面/锁屏/断开 RDP 会话；支持 UWP `CoreWindow` 解析与原生弹层白名单。
- **零抓屏遮挡校验**：点击/双击/拖拽前不再做旧版像素邻域比对，改用 Win32 `WindowFromPoint` 与目标窗口/PID 校验配合快照时效、显示器布局/WGC 窗口状态及指针落点回读（±2 原生像素容差），避免额外抓屏开销并防止点穿遮挡窗口。
- **单次缩放防渗色**：排除区域（Nova 自身可见区域与系统原生时钟）在单次 `resize` 后外扩 `ceil(1/scale)+1` px，避免 Triangle 滤波边缘渗色造成误判变化。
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

## 全后台无感操作（Windows / macOS / Linux）

`jianlai_windows`、`jianlai_view`、`jianlai_act` 带 `background: true` 时严格不动真实光标、不抢焦点、不切前台窗口、不读写系统剪贴板，也不占用 `INPUT_LEASE` 或更新 `LAST_INJECTED`（`DESKTOP` 快照槽按 `(owner, background)` 独立短锁隔离，前后台与多会话并发零阻塞）：

| 平台 | 机制 | 范围与边界 |
|---|---|---|
| Windows | **WinBgEngine（全后台无感）**：持久 MTA 事件驱动无边框 WGC（`SetIsBorderRequired(false)` + `FrameArrived` 0ms 静态缓存，抗遮挡）+ 后台 UIA 语义直调（`Invoke` / `Value::SetValue` / `Toggle` / `SelectionItem` / `Scroll` / `ExpandCollapse` / `ScrollItem::ScrollIntoView` / `LegacyIAccessible::DoDefaultAction`） | 必须传 `windowId`；严格零 `SetForegroundWindow`、零 `SendInput`、零剪贴板；遇纯自绘画布控件或物理键鼠动作返回结构化 `{ ok: false, status: "requires_foreground", requiresForeground: true, reason: "control_lacks_semantic_pattern" }` |
| macOS | `CGEventPostToPid` 直接投递给窗口进程，截窗口自身像素 | 必须传 `windowId` |
| Linux | Nova 私有 Xvfb 座席（首次后台调用自动拉起，退出清理） | 仅桌面视图，不传 `windowId`/`monitorId` |

## 截图管线、短窗口收敛、`jjj.zip` 性能根治与 KV Cache 优化

- **非泛型编码/缩放快路径（根治 NovaDev `opt-level=0` 40× 退化）**：`resize_rgba_fast` 改非泛型 `DynamicImage::ImageRgba8(...).resize_exact(..., Triangle).into_rgba8()`，`visual_guard::encode_jpeg` 与 `browser/annotate` 改非泛型 `DynamicImage::into_rgb8()` + `JpegEncoder::encode(..., Rgb8)`（完整命中 `image` crate `opt-level=3` 预编译体）；DXGI/WGC 32-bit 单遍 `bgra_row_to_rgba`；静态帧走 `Arc::ptr_eq` 零缩放短路；`raw_hash + dimensions + som_signature` 相同时走零解码快路径直接复用。
- **DXGI 硬件脏矩形、HDR 与持久 WGC 池（Windows）**：
  - 整屏默认走 DXGI Desktop Duplication（`GetFrameDirtyRects` 硬件脏矩形零拷贝 Settle、`DuplicateOutput1` HDR 直出、静态帧 `Arc<RgbaImage>` 零拷贝复用，异常自动负缓存回退 XCap）。
  - `crop=true` 走按 HWND LRU 缓存的持久 WGC 会话池（`RoInitialize` 后探测 `IsSupported()` + RAII `Close()` + 阴影裁剪 + WARP 回退；仅在 `SetIsBorderRequired(false)` 成功时常驻，防老 Win10 残留黄框）。
- **事件驱动 UIA 缓存与健壮性**：`uia.rs`/`ocr.rs` 使用 `sync_channel(1)` + worker ready 握手消灭冷启忙竞态；`FocusVersionHandler`（`IUIAutomationFocusChangedEventHandler`）+ 1200ms TTL 实现静态画面 0ms 缓存复用；Electron 窗口支持 `WM_GETOBJECT` 懒唤醒；单点查询跳过、重复兄弟 `break`、`DetachedGuard` 自动回收 `leaked_workers` 并在异常时附 `uiaWarning`。
- **快速自适应收敛采样**：步间默认 `65ms` 延迟，收敛间隔 `SETTLE_INTERVALS=[60, 80, 100]ms`（滚屏间隔 `[55, 75, 90, 110]ms`、`max_samples=4`、上限 `450ms`），瞬态加载探测在经过 `500ms` 后按 `700ms` 冷却节流；自动折叠尾部 `wait` 并在静默时尽早结束，忽略 `<=4` 个 32×32 格的光标闪烁/小图标微动，无需在常规点击或输入后手动追加 `wait()`。
- **KV Cache 友好截图流与 413 兜底**：
  - 历史旧消息零改写；连续 `unchanged` 帧经 `Embed::UnchangedRef`（带磁盘存在性校验）去重，并行多图合并为单条 `user` 消息；Anthropic 启用 4 处 `cache_control` 断点；`zoom`/`region` 裁剪图显式注入局部坐标范围提醒 `ZOOM CROP {w}x{h}`。
  - 分桶批量淘汰（`KEEP_FRAMES=2`、`FRAME_EVICT_STEP=4`、`MAX_ACTIVE_FRAMES=6`）+ HTTP 413 二阶段降级兜底（无未分组旧图可裁时按最旧优先将各 `frameStream` 削减至仅留最新 1 帧）；`EffortGovernor` 2.0 视觉低熵步带 3 轮滞回锁定护航 KV Cache。
  - 视觉工具 `details` 经 `slim_visual_details` 瘦身，`EV_UPDATE` 不再重复下发 32KB 视觉 JSON。

## 自动化 MCP、高危确认、遥测与剑谱

- `automation_mcp` 默认 `tool_profile="full"`，持久化到 `automation-mcp-profiles.json`；补齐线程创建前预取消消费与 `cancelled_threads` 空窗、原子 `running` 占坑、SSE `: keepalive` 保活与写错断连即时取消、`Content-Length` 提前 EOF 报 400。
- **高危操作分层确认**：`detect_high_risk_action` 识别显式 `confirm: true`、支付/转账/不可逆删除/对外发布与 `Shift+Delete`；前台经 `EV_PERMISSION` 弹出确认卡片（「允许一次 / 本会话信任 / 拒绝」），后台 MCP 干净暂停返回 `status="needs_confirmation"` + `confirm_token`。
- **遥测与离线复盘**：Lyra 异步写入有界滚动 `metrics.jsonl`（4MiB / 2000 行轮转，修正 `cacheHitRate` 分母，并将 `status="needs_review"` 计入 `softError: true`）；会话结束离线运行 `analyze_session_outcomes_async` 沉淀高频避坑 `pitfalls` 并对连续 2 次失败的路径自动降权（`auto_demoted`）。
- **剑谱（Windows）**：全局快捷键（默认 `Alt+R`）录制用户桌面操作，同步抓取 UIA `controlRole`/`controlName`/`automationId` 锚点并覆盖 Chrome/Edge/Brave/Arc URL，暖金光效与剑来天蓝光效经 `INPUT_LEASE` 互斥。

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
