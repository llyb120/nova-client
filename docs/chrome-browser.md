# Nova 如何连接 Chrome

使用已授权的 Chrome 普通网页或 Nova 自管的无头浏览器时，可以不安装 Nova Chrome 扩展。普通 Chrome 若未开启调试，Nova 无法直接接管它的现有标签。需要保留这种工作方式、已授权无痕窗口或扩展工具栏时，继续使用扩展。

## 连接已经打开的 Chrome

1. 在本机 Chrome 144 或更高版本打开 `chrome://inspect/#remote-debugging`，由本人开启远程调试。若企业策略禁止、浏览器版本不支持或不希望授权，可选用扩展或独立无头浏览器。
2. 在本机 Nova 主窗口进入「设置 → 剑来 → 直接连接 Chrome」，选择 Google Chrome 或 Chromium，点击「连接 CDP」。只允许自己刚发起的请求。启用调试意味着可访问已登录页面，使用期间请确认本机 Nova 中的其他会话也受信任。
3. 在会话中请 Nova 列出真实浏览器标签并选择目标。开发调试可调用 `browser_debug({"kind":"status"})` 和 `browser_tabs({"action":"list","mode":"real"})`。前者的 `cdpConnected` 表示此次直连，`connected` 仍表示扩展在线，`realConnected` 表示至少有一种真实浏览器连接。
4. 用完在设置中断开，再到 Chrome 关闭远程调试。Nova 不关闭外部浏览器。拒绝、超时、Chrome 退出或主动断开后，需手动重连并重新列出标签。旧的直连标识不会绑定到新连接，也不会重放动作。

Google 说明了[开启远程调试的步骤与用户授权](https://developer.chrome.com/blog/chrome-devtools-mcp-debug-your-browser-session)和[连接已有会话的配置](https://developer.chrome.com/docs/devtools/agents/get-started/configuration)。另有一项独立限制，从 [Chrome 136 起，正式版对默认数据目录忽略命令行调试端口和管道参数](https://developer.chrome.com/blog/remote-debugging-port)。使用命令行启动的调试实例应指定独立的非默认用户数据目录。Chrome for Testing 与日常正式版的行为有区别。

### 范围与权限

- 点击连接时，[连接管理器](../src-tauri/src/browser/cdp_attached.rs)只读取所选浏览器标准配置目录中的 `DevToolsActivePort` 连接信息。它不扫描端口，不查找或复制用户配置文件内容。自定义目录可选择「手动输入本机 CDP 地址」，只接受 `ws://127.0.0.1:端口/devtools/browser` 或带单个浏览器标识的地址。仅连接自己已开启的本地调试实例。此类端点可能没有二次确认，请勿转发端口或分享地址。
- 连接操作仅在本机主窗口提供，Starlink 和模型的 `browser_*` 工具均不能发起连接。连接在本机 Nova 进程内共享。CDP 本身是高权限接口，下面的页面过滤由 Nova 实现，并非浏览器授予的逐页权限。
- 只接收 Chrome 确认的默认浏览器上下文中的普通网页和 `about:blank`。多个配置同时运行时，由 Chrome 确定默认上下文。无痕、其他上下文、浏览器内部页、扩展页和本地文件页不会列入直连标签。如果 Chrome 未返回 `defaultBrowserContextId`，Nova 在授权后用一个临时的隐藏空白页确定默认上下文并立即关闭它。无法确认时停止连接。可对照 [Chrome 144 创建隐藏目标的实现](https://github.com/chromium/chromium/blob/144.0.7559.109/content/browser/devtools/protocol/target_handler.cc#L1223-L1255)和[默认上下文的选择](https://github.com/chromium/chromium/blob/144.0.7559.109/content/browser/devtools/protocol/browser_handler.cc#L340-L359)。
- Nova 不通过直连复制 Cookie 或 localStorage。直连在线时也跳过向无头配置新导入 Chrome 文件和扩展登录态。**现有无头目录可能已有历史状态**。未直连时，原有无头启动逻辑仍会尝试从本机 Chrome 默认配置预填部分文件，扩展在线时还可能同步登录态。独立目录本身不保证全新、无登录态。测试请使用临时 HOME 和空白目录。

## 功能矩阵

| 场景 | 已授权直连 `CD-…` | Nova 自管无头 `H…` | 扩展 `C数字-…` |
| --- | --- | --- | --- |
| 发现已有网页 | 一个本机端点、默认上下文，复用该浏览器自己的登录态 | 单独启动，按会话隔离标签，不能接管日常窗口 | 连接安装了扩展的多个客户端，无需开启远程调试 |
| 导航、后台打开、切换、关闭、弹窗 | 支持。后台标签可能受 Chrome 节流 | 支持，侧栏可预览和手动操作 | 支持，可利用 Chrome 窗口、焦点和标签组 API |
| DOM、iframe、截图、点击、输入和脚本 | 复用原生 CDP 引擎，在允许的页面按需建立隔离世界 | 原生 CDP，支持侧栏投屏 | 扩展使用 chrome.debugger 和页面运行时 |
| 上传、下载 | 只上传工作区文件。仅观察连接后已接管页面的下载事件，保留浏览器下载策略，不返回保存路径 | 专用下载目录，可按白名单再上传 | 可查询下载历史与路径，可按已完成文件白名单再上传 |
| 页面弹窗、系统窗口 | 网页对话框可直接处理。前台操作复用剑来交接检测 | 网页对话框可处理，不接管用户桌面 | 前台操作可检测原生打开、保存、打印等窗口并提示剑来接管 |
| 从侧栏「切到有头」 | 打开网址并切换该会话控制，使用目标自己的登录态 | 作为来源 | 仅使用扩展时保留登录态回写能力。两者都不可用时仅用系统浏览器打开网址 |
| 断线与标签身份 | 手动重连，每次连接使用新标识 | Nova 管理进程及重启代次 | 服务工作线程重连，普通标签可恢复标识 |
| 无痕、工具栏、分组 | 不提供 | 不提供扩展界面 | 需用户另行授予无痕权限。工具栏可查看连接状态、复制标签标识，支持 Nova 标签组 |

[引擎路由](../src-tauri/src/browser/engine.rs)保持原有无头开关和会话偏好。关闭无头时使用真实浏览器。开启后，默认列表合并两类浏览器，新开网页继续遵循原有无头偏好。指定 `mode:"real"` 新开普通网页时，已连接的 CDP 优先。显式标签始终走各自通道。两种连接同时存在时，同一网页可能按两种标识分别列出，直连项标有 `transport:"cdp"`。按标题出现多条时请传入完整标识。直连的活动标识反映 Nova 选中的目标，不能据此推断操作系统当前的前台窗口。

[直连引擎](../src-tauri/src/browser/cdp_direct.rs)和[扩展桥](../src-tauri/src/browser/ext_ws.rs)共用[工具定义](../scripts/browser-tools.json)、[页面运行时](../src-tauri/src/browser/page_runtime.js)和[截图标注](../src-tauri/src/browser/annotate.rs)。扩展的[服务工作线程](../extensions/nova-chrome/worker.js)、[权限声明](../extensions/nova-chrome/manifest.json)和[工具栏](../extensions/nova-chrome/popup.html)仍随应用提供。Nova 仍会启动本地扩展桥，兼容已有安装。Chrome 侧使用的 [chrome.debugger](https://developer.chrome.com/docs/extensions/reference/api/debugger) 可以承载 CDP 命令，其他扩展能力还依赖 tabs、tabGroups、downloads 等 API。

## 验证

Linux 需安装 Tauri 构建依赖、Chrome 或 Chromium、Xvfb 和项目依赖。保留浏览器沙箱。以下命令从仓库根目录的新终端执行，显式测试单独启动 Tauri 和浏览器，使用回环测试页及临时用户目录。可调整 PATH 优先选择要测试的浏览器。

```bash
npm run check
npm run build
node --test extensions/nova-chrome/worker.test.mjs scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs
NOVA_CHROME_BIN=/usr/bin/chromium node scripts/chrome-cdp-smoke.mjs

export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$(mktemp -d)"
export XDG_CONFIG_HOME="$HOME/.config" XDG_CACHE_HOME="$HOME/.cache" NOVA_DATA_DIR="$HOME/.nova"
cargo test --manifest-path src-tauri/Cargo.toml --lib -- browser:: --test-threads=1
NOVA_CHROME_PORT=0 xvfb-run -a cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --exact browser::engine::cdp_attached_test::real_chromium_without_extension_through_browser_tools --nocapture
```

- [设置组件测试](../scripts/chrome-cdp-smoke.mjs)在真实 Chromium 渲染组件，模拟 Tauri IPC，检查连接、断开、拒绝与地址清空。
- [集成测试](../src-tauri/src/browser/cdp_attached_test.rs)先启动未调试的普通浏览器，再启动禁用扩展、已明确开启调试的有头测试实例。通过实际 `browser_*` 执行入口覆盖已有标签、同源及跨站 iframe、截图、输入、控制台日志、上传限制、对话框、弹窗、导航、下载事件、断线和侧栏切换。它不点击 Chrome 的授权对话框。拒绝握手另用模拟的 HTTP 403 测试。
- 发布前仍需在目标机由本人测试正式版 Chrome 的授权、拒绝、撤销和多配置情形，并在 Windows WebView2 中实测设置页、原生文件对话框和剑来交接。Linux 测试不能证明这些场景都已通过。
