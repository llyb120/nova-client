# 浏览器与桌面精准交互基线（6 `browser_*` + 5 `jianlai_*`）

本文档记录当前 Nova 自动化体系的统一架构、精准交互护栏、性能优化与回归验证入口。浏览器侧统一采用 **6 个 `browser_*` 工具**（无头直连 CDP WS + 真实 Chrome 持久扩展 WS），桌面侧统一采用 **5 个 `jianlai_*` 工具**（DXGI / WGC / UIA / WinRT OCR / 原生输入）；无生产环境 Playwright 或辅助视觉模型依赖。

## 统一工具面

### 浏览器侧（6 个 `browser_*`）
- `browser_tabs`：`list` / `open` / `goto` / `switch` / `close` / `back` / `forward` / `reload`；会话级记住活跃标签，导航后自动返回带 `[1][2]` Set-of-Mark 标注的视图与截图。
- `browser_view`：采集视口/全页交互元素、可见文本、焦点、虚拟指针坐标 `cursor` 与 `[1][2]` 标注截图；支持 `query`、`scope="viewport"|"all"`、`zoom`（按 `id` 或像素矩形局部特写）与 `screenshot=false` 纯 DOM 极速读。
- `browser_act`：单次 1–12 步批量动作，支持 `click` / `type` / `hover` / `drag` / `scroll` / `press` / `dismiss` / `dialog` / `wait` / `upload`；返回结构化 `delta` 与最新视图。
- `browser_eval`：在隔离/页面上下文执行有界 JS（6s 超时、64KB JSON 上限），可选 `view=true` 附带最新视图。
- `browser_debug`：只读查询 `console` / `network` / `downloads` / `status`（不占物理桌面锁，扩展侧免进 `cmdQueue`）。
- `browser_experience`：站点操作经验 `search` / `save` / `feedback`（支持 `success` / `transient` / `precondition` / `invalid`，兼容映射 `"failed" -> "invalid"`）。

### 桌面侧（5 个 `jianlai_*`）
- `jianlai_windows`：`list`（支持 `query` / `observe=true`）/ `activate`（按 `windowId` 前台切窗并轮询确认）。
- `jianlai_view`：整屏/显示器/窗口/WGC 紧裁剪（`crop=true`）/ 局部 `zoom` 截图 + 快速 UIA 控件树 + WinRT OCR 补盲 + `[1][2]` 编号；`screenshot=false` 只读 UIA 控件树。
- `jianlai_act`：1–16 步原生键鼠动作（支持控件 `id`、拖拽 `id -> toId`、`type(x,y)` 焦点回读、OEM 标点与 `"Ctrl++"` 快捷键、`coordinateSpace="screen"`），返回结构化 `delta`。
- `jianlai_recall` / `jianlai_experience`：历史图回看与桌面经验库读写。

## 浏览器精准交互与稳定性（`page_runtime.js` v8 + `worker.js` v0.2.11 + `cdp_direct.rs` + `ext_ws.rs`）

1. **Top-Layer 虚拟指针与目标解析**：
   - `resolve` 校验可见性、`:disabled` / 继承 `aria-disabled` / `readOnly`、表格行内元素身份一致性，并在元素存在运行中 CSS 动画时等待两帧几何稳定（上限 160ms）。
   - `WeakMap` 缓存 `getBoundingClientRect`、`findOutsidePoint` 高分早停、`hasIframes` 忽略 `<24×24` 隐形 iframe；支持多层 OOPIF `parentId` 链按可见面积取前 6 个 iframe；Closed Shadow DOM 降级用 CDP `Accessibility.getFullAXTree` + `DOM.getBoxModel` 补盲。
   - `observe` 按「弹层 → 主内容控件 → 导航/侧栏」分级排序，SoM 标注额外绘制次级非重叠保底编号且永不互相覆盖。
2. **输入、清除、回读与特殊控件**：
   - `type` 默认 `clear=true`（`ensureCleared` 兼容 React/Vue/AntD 受控组件与 `contenteditable`）；`select` 走选项匹配，`date`/`time`/`datetime-local`/`month`/`week` 走 `setDateLikeValue`。
   - **输入后焦点与值回读校验（`verifyTyped`）**：在 `worker.js` 与 `cdp_direct.rs` 同步传入输入前值 `beforeVal`。当受控输入框原有非空旧值且 `clear` 与 `insertText` 均静默失效（值严格停留在 `beforeVal` 且不等于目标文本）时明确判定失败；对合法的格式化/脱敏输入（如手机号分段、货币格式，焦点未丢且值已变化）与重复输入相同文本仍准确放行。
   - `upload` 支持 `selector`、`id` 或省略自动定位唯一 `input[type=file]`，覆盖主文档 + Shadow DOM + 子 iframe。
   - `key_spec` / `parseKeySpec` 支持单字符与标点快捷键（`/`、`?`、`Ctrl+/`、`Ctrl++`）及 `undo`/`redo` 编辑命令。
   - 坐标动作校验 `prev_snap` 的 URL 与滚动位置一致性（`quickState`），防止视口漂移误点。
3. **原生 JS 弹窗与结构化 `delta`**：
   - 监听 `Page.javascriptDialogOpening` / `Closed`，出现 `alert`/`confirm`/`prompt`/`beforeunload` 时视图直接上报 `dialog` 不挂死，`browser_act` 通过 `op="dialog"`（`accept` + `promptText`）处理。
   - `browser_act` 返回 `delta: { changed, urlChanged, overlayChanged, focus, dialog, recentErrors }`，失败或无变化时自动附带近期 console/network 错误摘要。
4. **通道稳定性与速度优化**：
   - **扩展 WS (`ext_ws.rs` + `worker.js`)**：每连接分配唯一 `conn_id` 防同 `clientId` 重连误删；断连立即 drain `pending` 消除 25s 卡死；60s 读超时与按 `steps` 累加动态计算 WS 超时；`lastPongAt` 45s 半开检测；连上任一 Nova 端口后立即清理其余 9 个空闲端口轮询定时器；`attach()` 初始化完成后才标记 `attached`（冲突给出 DevTools 中文提示）；`forget()` 立即唤醒 `waitForLoad`；`hello` 经 SHA-256 `runtimeHash` 协商跳过 62KB `page_runtime.js` 重复下发，`ensureWorld` 先探测 `globalThis.__novaBrowser?.v === 8` 按需注入；`drag` 使用页内单次 `cursor.glideDrag` 消除 56 次串行 CDP；并行执行 `observe` 与 `captureScreenshot(optimizeForSpeed: true)`。
   - **无头 CDP (`cdp_direct.rs`)**：`seed_profile` 移入 `spawn_blocking` 并跳过 `Default/IndexedDB`（单文件 ≤16MB）；60s Cookie 同步后台异步执行；Windows 绑定 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 防孤儿进程；接入 `Browser.setDownloadBehavior` 与下载追踪，使 `browser_debug(kind="downloads")` 在无头模式同样可用。
   - **图像标注与状态清理 (`annotate.rs` + `engine.rs`)**：JPEG 快速编码 + Rust 端 SoM 标注移入 `spawn_blocking`，利用 `raw_jpeg_hash + SOF dimensions + som_signature` 实现零解码快路径；全局门下沉为按 `(mode, tab)` 细粒度锁；`snapshots` 限制 LRU ≤ 16 + 180s TTL 并随 `release_thread` 清理。

## 桌面精准交互（`jianlai`）

- **画面与控件**：DXGI Desktop Duplication（`Arc<RgbaImage>` + HDR/旋转屏负缓存）+ WGC 窗口紧裁剪（`crop=true`）+ UIA ControlView（单点跳过、重复兄弟 `break`、卡死 worker 重建 + `uiaWarning`）+ WinRT OCR 补盲 + 单次缩放外扩防 Triangle 渗色。
- **输入安全**：UAC/UIPI/锁屏/RDP 预检 + 零抓屏 Win32 `WindowFromPoint` 遮挡校验 + Per-Monitor V2 DPI 感知 + 指针落点读回（±2px）+ 短窗口收敛采样（140ms × 最多 4 帧）+ 结构化 `delta`。
- **Canvas 表格（腾讯文档 / 飞书 / WPS / Google 表格）**：继续优先使用键盘导航与 `Ctrl+C` 剪贴板 TSV 通道读取，不靠截图硬点单元格。

## 跨层编排、KV Cache、取消链路与遥测

1. **全链路协作式取消与动态硬超时**：`lyra/tools.rs::execute_visual` 直接接入 `browser::execute_tool_cancellable` 与 `jianlai::execute_cancellable`，并按动作内 `wait` 时长动态计算硬超时（60–120s），取消信号即时穿透到 WS/CDP 等待、剑来批步间与锁等待。
2. **四重锁收口**：`lyra/turn.rs` 与 `jianlai.rs` 共享 `physical_desktop_lock()`，与内层 `DESKTOP`、`INPUT_LEASE`（`acquire_physical_desktop_lock` / `lease_input_cancellable`）构成严格无环锁序；只读查询、`jianlai(background=true)` 与无头多标签浏览器完全免抢物理桌面锁。
3. **KV Cache 分桶与去重**：前向 `unchanged` 引用（`Embed::UnchangedRef`）不改写任何历史消息；分桶批淘汰（`KEEP_FRAMES=2`、`FRAME_EVICT_STEP=4`、`MAX_ACTIVE_FRAMES=6`）保证 6 步内前缀稳定；LRU base64 缓存（32 条 / 32 MiB）与 `slim_visual_details` 瘦身避免重复 IO 与内存膨胀。
4. **防卡死护栏（`StuckLoopDetector`）**：区分有真实进展的连续同参操作（如连续滚屏 `delta.changed=true`，放行至安全兜底上限 12 次）与停滞/报错重复（≥2 次告警，≥3 次熔断）以及连续无变化动作（≥3 次告警，≥5 次熔断）。
5. **MCP 与遥测**：`automation_mcp` 支持 `tool_profile="full"`（默认）与 `"minimal"`；Lyra 每次工具调用写入 `metrics.jsonl`（`tool` / `durationMs` / `lockWaitMs` / `isError` / `unchanged` / `compactedBytes`）。

## 回归验证入口

快速 Node 单测（扩展 worker + 工具 Schema + `verifyTyped` 逻辑）：

```powershell
node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs
```

Rust 自动化全模块单测（含 3 个真实无头 Chrome E2E；运行 `automation_mcp` 单测前需临时清空宿主 `NOVA_AUTOMATION_MCP_*` 环境变量）：

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib browser::
cargo test --manifest-path src-tauri/Cargo.toml --lib jianlai
cargo test --manifest-path src-tauri/Cargo.toml --lib lyra::
cargo test --manifest-path src-tauri/Cargo.toml --lib automation_mcp
cargo test --manifest-path src-tauri/Cargo.toml --lib tool_experience
cargo test --manifest-path src-tauri/Cargo.toml --lib session_diagnostics
cargo check --manifest-path src-tauri/Cargo.toml --tests
```

Windows 一键自动化回归脚本（覆盖上述全部 Node + Rust 测试，自动隔离 `NOVA_AUTOMATION_MCP_*`；可选 `-FullBuild` 附加前端与二进制构建）：

```powershell
powershell -NoProfile -File .\scripts\verify-automation.ps1
powershell -NoProfile -File .\scripts\verify-automation.ps1 -InstallDependencies -FullBuild
```

该脚本不自动运行 `--ignored` 的真实桌面键鼠测试，不替代真实 Chrome 扩展、多屏不同 DPI（100%/125%/150%/200%）与人工桌面验收。
