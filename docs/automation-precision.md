# 浏览器与桌面精准交互基线（6 `browser_*` + 5 `jianlai_*`）

本文档记录当前 Nova 自动化体系的统一架构、精准交互护栏、性能优化与回归验证入口。浏览器侧统一采用 **6 个 `browser_*` 工具**（无头直连 CDP WS + 真实 Chrome 持久扩展 WS），桌面侧统一采用 **5 个 `jianlai_*` 工具**（DXGI / WGC / UIA / WinRT OCR / 原生输入）；无生产环境 Playwright 或辅助视觉模型依赖。

## 统一工具面

### 浏览器侧（6 个 `browser_*`）
- `browser_tabs`：`list` / `open` / `goto` / `switch` / `close` / `back` / `forward` / `reload`；会话级记住活跃标签（无头模式绑进程 `epoch` 防止崩溃重启静默切错页），导航后自动返回带 `[1][2]` Set-of-Mark 标注的视图与截图。
- `browser_view`：采集视口/全页交互元素、可见文本、焦点、虚拟指针坐标 `cursor` 与 `[1][2]` 标注截图；支持 `query`、`scope="viewport"|"all"`、`zoom`（按 `id` 或像素矩形局部特写）、**Text-First 按需视觉 `screenshot="auto" | false`** 与紧凑增量 **`diff=true`（`elementsDiff`）**。
- `browser_act`：单次 1–12 步批量动作，支持 `click` / `type` / `hover` / `drag`（含 HTML5 `DataTransfer` 合成兜底与 `fromId`/`toId`）/ `scroll`（支持水平 `axis="x"` 与定点最近可滚祖先）/ `press` / `dismiss` / `dialog` / `wait` / **`wait_until`**（selector/text/goneText/urlContains/networkIdle，最长 60s 可取消）/ **`expect`**（内联断言返回 `verified`）/ **`collect_list`**（虚拟列表边滚边收割，>32KB 自动落盘）/ `upload`；支持 `screenshot="auto"`；返回结构化 `delta`（含 `fileChooser`、有头 Chrome↔剑来自动 `handoff` 及 `user_intervened`）。
- `browser_eval`：在隔离/页面上下文执行有界 JS（6s 超时），支持 **`frameId` / `elementId` 穿跨域 iframe**，结果 `>64KB` 自动落盘临时 JSON 文件返回路径，可选 `view=true` 附带最新视图。
- `browser_debug`：只读查询 `console` / `network`（附着默认轻开 XHR/Fetch 元数据环形缓冲，支持按 `requestId` 读响应体）/ `downloads` / `status`（不占物理桌面锁，扩展侧免进 `cmdQueue`）。
- `browser_experience`：站点操作经验与跨应用配方 `search` / `save`（可选结构化 `program`）/ `feedback`（支持 `success` / `transient` / `precondition` / `invalid`，兼容映射 `"failed" -> "invalid"`）/ **`replay`**（0-LLM-Turn 跨应用确定性回放）。

### 桌面侧（5 个 `jianlai_*`）
- `jianlai_windows`：`list`（支持 `query` / `observe=true`）/ `activate`（按 `windowId` 前台切窗并轮询确认，8ms 人类物理退让）。
- `jianlai_view`：整屏/显示器/窗口/持久 WGC 紧裁剪（`crop=true` 自动裁去 DWM 透明阴影边）/ 局部 `zoom` 截图 + 事件驱动 UIA 控件树（`FocusVersionHandler` 0ms 复用）+ 客户区按需 WinRT OCR 补盲 + `[1][2]` 编号；`screenshot=false` 只读 UIA 控件树。
- `jianlai_act`：1–16 步桌面动作，支持 **`mode="auto"|"semantic"|"physical"`**（前台 `auto` 下 `click`/`type` 走平滑物理输入，`toggle`/`select`/`scroll` 优先 UIA 语义模式并在前置未命中时回退物理键鼠；`semantic`/`background=true` 走完整 UIA 语义直调）、直达点击（无隐式 Mode A 绕路预收起；显式 `dismiss` 执行惰性实时 UIA 命中空白点 + `Escape` 回退）与 **`delta.enabledActions`** 提示、**`wait_until`**（`control_appear`/`control_disappear`/`window_title`/`screen_change`，最长 60s 可取消）、**Text-First `feedback="elements"|"auto"` + `elementsDiff`**、中文 IME 自动切英文护航、混合 DPI 末段校准与 8ms 人类物理退让。
- `jianlai_recall` / `jianlai_experience`：历史图回看、桌面经验库读写与跨应用 `Recipe` `action="replay"` 0-LLM-Turn 确定性回放。

## 浏览器精准交互与稳定性（`page_runtime.js` v9 + `worker.js` v0.2.20 + `cdp_direct.rs` + `ext_ws.rs`）

1. **Top-Layer 虚拟指针、3+ 层 OOPIF 与现代 Web 适配**：
   - `resolve` 校验连接性与可见性、CSS 动画几何稳定等待；对同一已连接元素的合理标签切换（如 `Play`/`Pause`、`Expand`/`Collapse`）、自定义 `aria-disabled` 控件及非模态轻微遮挡放行并附简短提示，仅拦截断连/重建的失配目标；点击直接落到请求目标（不做隐式 Mode A `blank_click` 绕路预收起），关闭弹层统一使用显式 `op="dismiss"`（`DISMISS_POLL_TIMEOUT=240ms`），原始坐标滚屏漂移容差 `32px`，虚拟指针侧向弧度柔和封顶（`<=16px`），并通过 `delta.enabledActions` 如实上报新变为可用的按钮。
   - **3+ 层嵌套 OOPIF 递归附着**：`worker.js` 与 `cdp_direct.rs` 收到子 iframe `attachedToTarget` 后递归发 `Target.setAutoAttach`，并通过 `child_to_tab` 映射回根 `tab_sid`；Closed Shadow DOM 16 路并发 AX 查询 + 不透明容器补盲；识别只读 `authGate`（登录/验证码/2FA，严禁绕过）、SPA `loadingHint`、`virtualGrid` 与 `pdfInfo`。
   - **原生弹窗全周期防挂死**：`st.dialog`/`m.dialog` 绑定单调 `dialogSeq` 仅清除匹配项（根治连环双弹窗清零）；`Page.javascriptDialogOpening` 立即唤醒/中止在途 `Runtime.evaluate`/`captureScreenshot`（消除 10–12s 假死）；Headless `eval` 补弹窗守卫，`close_tab` 等待 `targetDestroyed` 防止 `beforeunload` 孤儿化。
2. **输入、清除、回读与文件上传下载闭环**：
   - `type` 默认 `clear=true`（空输入框跳过 5-RTT 清空序列；ProseMirror/Slate/Monaco 富文本保护；`<select>` 走 `HTMLSelectElement.prototype` 原生 setter 兼容 React；`verifyTyped` 传入 `beforeVal` 拦截受控输入静默失效）；Hover `waitQuiet(120, 450, 80)` + Tooltip 捕获；HTML5 Drag&Drop 合成 `DataTransfer` 兜底。
   - **文件选择框零弹窗拦截与上传安全白名单**：CDP 附着默认开启 `Page.setInterceptFileChooserDialog({enabled: true})`，捕获 `Page.fileChooserOpened` 后视图/delta 回传 `fileChooser`，直接 `op="upload"` 经 `DOM.setFileInputFiles` 完成上传免弹 OS 窗口；`upload_files_with_allowlist` 严格放行 `<cwd>` + 本会话 `headless-downloads` + 本会话已下载精确文件路径（绝不放行整个 `~/Downloads`）。
   - **Chrome ↔ 剑来自动 `handoff` 与有头 8ms 人类退让**：有头真实 Chrome `browser_act` 前后探测 `jianlai::foreground_window_summary()`，若切至 `#32770` 原生文件/保存/打印框、认证框或外部桌面应用，自动在 `delta.handoff` 注入 `windowId` 与 `jianlai_view` 建议调用；有头写操作前后及执行中按 8ms 监听 `user_intervened_recently(1500)` / `escape_requested(5000)`，人类动鼠敲键或按 `Esc` 立即发 `cancel` 帧并放手返回 `status="user_intervened"`（无头 Chrome 不受影响）。
3. **通道稳定性、二进制 WS 帧与零摩擦冷启动**：
   - **扩展 WS (`ext_ws.rs` + `worker.js`)**：取消/超时即时下发 `{"type":"cancel","id"}` 帧中止 `doAct`/`wait`/`wait_until` 并释放 `cmdQueue`；动态 SHA-256 `runtimeHash`（`__novaBrowser.h` / `v: 9`）彻底修复固定 `v===8` 阻断热升级，新版 `hello` 自动向已附着标签重注册 `addScriptToEvaluateOnNewDocument`；`ensureVisibleForShot` 先序于 `Promise.all([observe, shot])` 消除后台标签错位；支持 `[4B BE metaLen][UTF-8 JSON][raw JPEG]` **二进制帧传图**（零 base64 解码与拷贝，向下兼容 JSON）；semver `<` 升级比较与内容哈希去重写盘；`find_chrome` 兼容 Chrome/Edge/Chromium；实时推送 **`browser:ext-status`**（含连接态/浏览器/版本/无痕权限/过期标记）至前端 `store.ts`/`SettingsModal`/`OnboardingWizard`，配套 0-LLM 扩展目录复制快速引导。
   - **无头 CDP (`cdp_direct.rs`)**：默认视口 `1500×760`（1.14M < 1.15M 宽屏零软件缩放）；`CdpClient::call_opts` 与 `wait_for_load_cancellable` 接入 `tokio::select!` 取消；崩溃重启清理 `tabs` 并递增 `epoch`、`wait_debug_port_with_child` 检查 `child.try_wait()`、Linux `PR_SET_PDEATHSIG` + Windows Job Object 防孤儿；增量跳过未变登录态文件；支持可选 `prewarm_headless` 后台预热；无侧栏观看时跳过 JS 光标 RPC，`headless:frame` 限 ~9FPS + 哈希去重；鼠标/按键 Down+Up `try_join!` 流水线。
   - **图像标注与真 LRU (`annotate.rs` + `engine.rs`)**：非泛型 `DynamicImage::resize_exact` + `JpegEncoder::encode(..., Rgb8)` 消除 NovaDev 编码暴退；base64 前置哈希短路（含缓存文件存在性校验）；`snapshots` 升级为真 LRU（读续期 + 全局 64 / 每会话 8 配额 + 180s TTL），`map_point`/`zoom` 禁止 `mapping=None` 静默恒等回退，`release_thread` 精确前缀匹配；`screenshot:false` / `"auto"` 不再击穿 `delta.changed`。

## 桌面精准交互（`jianlai`）

- **画面与控件**：DXGI 硬件脏矩形（`GetFrameDirtyRects`）+ `DuplicateOutput1` HDR 直出 + 持久 WGC 会话池（裁剪 DWM 透明阴影边 + WARP 回退 + `wgc_window` 闭环校验）+ 事件驱动 UIA 缓存（`FocusVersionHandler`）+ Electron `WM_GETOBJECT` 懒唤醒 + 按需客户区 WinRT OCR（`<=180ms` 超时取消）+ 非泛型 `resize_rgba_fast` / `visual_guard` 编码（根治 `jjj.zip` 40× 退化）。
- **混合输入、弹层与安全**：前台 `mode="auto"` 下 `click`/`type` 执行平滑物理输入（`timeBeginPeriod(1)` 定时 + 侧向弧度封顶 `<=20px` 的 Bezier 轨迹；`PASTE_ACK=1200ms`，`KEYEVENTF_UNICODE` 回退限定于终端/密码控件且代理对安全），`toggle`/`select`/`scroll` 优先 UIA 语义直调并在明确前置未命中时回退物理输入（`Toggle::Ok` 保留防二次翻转，非幂等超时不盲退）；点击直达目标不做隐式 Mode A 预收起绕路，显式 `dismiss` 走惰性实时 UIA 命中空白点 + `Escape` 回退，并返回 `delta.enabledActions`；配合 8ms 人类物理退让（忽略 `<=20px` 微碰）+ `Esc` 急停 + 中文 IME 英文态 RAII 护航 + 混合 DPI 末段校准 + UAC/UIPI/PPL 预检 + 零抓屏 `WindowFromPoint` 遮挡校验 + 快速收敛采样（`65ms` 步间延迟 + `[60,80,100]ms` 间隔、滚屏 `[55,75,90,110]ms` / `max_samples=4` / 上限 `450ms`、加载探测 `500ms` 后按 `700ms` 冷却 + 忽略 `<=4` 格微动）+ macOS `Key::Other(cg_keycode)` 物理键码与 UTF-8 `pbcopy`/`pbpaste`。
- **Canvas 表格（腾讯文档 / 飞书 / WPS / Google 表格）**：继续优先使用键盘导航与 `Ctrl+C` 剪贴板 TSV 通道读取，不靠截图硬点单元格。

## 跨层编排、KV Cache、高危确认、配方回放与遥测

1. **双层表面锁（`SurfaceLock`）与真·可中断执行链**：
   - `lyra/tools.rs::run_visual_with_guard` 使用 `CancelOnDrop` + 派生 `call_cancel`，超时/Future Drop/父取消立即翻转停止后台线程与 Chrome 扩展；`physical_desktop_lock()` → `DESKTOP` → `INPUT_LEASE` 严格无环。
   - **全后台无感并发（Two-Tier Surface Lock）**：`lyra/turn.rs` 按 `(domain, target_id)` 划分细粒度表面锁，`jianlai_*(background=true)`（零焦点零物理光标）、`browser_*(background=true)`、无头 Chrome 以及只读查询（`jianlai_view(screenshot=false)`、`jianlai_recall`、`browser_eval(view=false)`、窗口/标签列表）不争抢全局 `physical_desktop_lock()`，支持跨窗口/多标签并行执行且绝不抢占人类前台焦点。
2. **Chrome × 剑来零轮次协同管道与跨栈坐标投影**：
   - **声明式守卫串联（`_after` + `_when` + `$N.路径` / `_bind`）**：`lyra/turn.rs` 解锁带显式 `_when` 守卫（`handoff`、`changed`、`urlContains`、`windowContains`、`hasClipboard`、`ok`）的跨工具同轮串联，支持 `"$1.delta.handoff.windowId"`、`"$1.clipboard.text"`（最高保留 16KB TSV/文本）、`"$1.viewportScreenRect"` 等 JSON Pointer / 点路径插值；守卫不满足时安全返回 `"skipped: precondition_unmet"` 并保留前置新鲜观测，0 额外 LLM 往返完成网页弹窗接管。
   - **跨端拖拽零算术 DPI 投影**：`lyra/tools.rs::project_cross_stack_coords` 支持将 `browser_view` 的 `viewportScreenRect: [vx, vy, physW, physH, dpr]` 与 CSS 视口点 `viewportPoint` / `toViewportPoint` 自动投影为物理屏幕像素坐标并切换 `coordinateSpace="screen"`，实现桌面↔网页跨表面高精度拖拽而无需模型手算混合 DPI。
   - **跨工具乒乓死循环检测**：`StuckLoopDetector` 引入 9 槽位视觉回合环形缓冲，精准识别 `Chrome ↔ Jianlai` 周期 2/3 无进展乒乓循环。
3. **单调前缀 KV Cache 3.0（`EphemeralVisualWindow`）、`EffortGovernor` 2.0 与流式只读投机派发**：
   - **99%+ 单调前缀命中（`EphemeralVisualWindow`）**：`lyra/provider.rs` 默认启用尾部瞬态视觉窗口，历史 `toolResult` 纯文本与状态增量 100% 不可变（杜绝历史图原地淘汰击穿前缀缓存），仅在前缀断点之后追加活跃关键帧（每流 `<=2` 张、全局上限 `MAX_TOTAL_ACTIVE_FRAMES=10`）；OpenAI `stream_responses` 将 `reasoning` 移出 `Lease` 作用域指纹，并对 `response.output_item.done` 严格门控 `is_speculative_readonly` 提前半轮投机派发；Anthropic `cache_control` 锚定不可变前缀末尾与 2 轮长块会话。
4. **高危分层确认、跨应用 `Recipe` 自愈闭环与 MCP 韧性**：
   - **高危确认全覆盖**：`detect_high_risk_action` + `ConfirmPolicy::{Off, Ui, McpPause}` 同时覆盖单步调用与 `*_experience(action="replay")` 配方高危步，仅在宿主显式放行后注入内部 `_hostApprovedConfirmed`。
   - **跨应用配方批回放与 `patch` 自愈**：`lyra/tools.rs` 贯通 `handoff.windowId` 跨步传递、`elements` 文本与 `items` 结构化双路定位（含 `"不保存"` / `"Don't Save"` 反义词防护）、同域连续步骤自动批合并、语义定位失配禁盲点 `fallback_point`（返回 `NeedsRepair`），并支持 `action="patch"` + `fromStep` 局部修补续跑；离线复盘按 `routeId` 精准降权并提取剑来桌面应用作用域。
   - **MCP 零僵尸连接与受控文件暂存**：`automation_mcp.rs` 无条件协商 SSE 保活并在 SSE / 普通 HTTP 双路径监听对端 TCP EOF 即时取消在途任务；`scope="both"|"desktop"` 强制有头浏览器；新增经严格凭据目录校验的 `cwd` 与 `allow_paths`（硬链接暂存至会话受控目录，实现 `<50ms` 零弹窗上传）及统一会话制品回收。

## 回归验证与 L1 Benchmark 门禁

快速 Node 单测（扩展 worker + 工具 Schema + 跨层校验）：

```powershell
node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs
```

离线 L1 Benchmark 套件（8 个确定性 HTML 场景，接入 `.github/workflows/ci.yml` PR 门禁）：

```powershell
node bench/automation-fixtures/run-bench.mjs --self-test
```

Rust 自动化全模块单测（含 4 组真实无头 Chrome E2E；运行 `automation_mcp` 单测前需临时清空宿主 `NOVA_AUTOMATION_MCP_*` 环境变量）：

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib browser::
cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai
cargo test --manifest-path src-tauri/Cargo.toml --lib agent_glow
cargo test --manifest-path src-tauri/Cargo.toml --lib lyra::
cargo test --manifest-path src-tauri/Cargo.toml --lib automation_mcp
cargo test --manifest-path src-tauri/Cargo.toml --lib tool_experience
cargo test --manifest-path src-tauri/Cargo.toml --lib session_diagnostics
cargo test --manifest-path src-tauri/Cargo.toml --lib visual_guard
cargo test --manifest-path src-tauri/Cargo.toml --lib jianpu
cargo check --manifest-path src-tauri/Cargo.toml --tests
npm.cmd run check
```

Windows 一键自动化回归脚本（覆盖上述全部 Node + Rust 测试，自动隔离 `NOVA_AUTOMATION_MCP_*`；可选 `-Bench` 与 `-FullBuild`）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\verify-automation.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\verify-automation.ps1 -Bench -FullBuild
```

该脚本不自动运行 `--ignored` 的真实桌面键鼠测试，不替代真实 Chrome 扩展、多屏不同 DPI（100%/125%/150%/200%）与人工桌面验收。
