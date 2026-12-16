# 在 Nova 中使用 Chrome

Nova 的六个 `browser_*` 工具统一走 CDP。程序不再包含 Chrome 扩展、安装器和扩展配对服务。升级前手动安装过扩展的用户可以自行在 Chrome 中移除旧版。Nova 不会改写日常浏览器的配置。

## 连接与退出

1. 在新手引导或 **设置 → 剑来** 选择 **用剑来打开调试设置**。剑来会通过桌面工具尝试在新标签中打开 `chrome://inspect/#remote-debugging`。也可自行打开该地址。
2. 在 Chrome 144 或更高版本中亲自开启远程调试。回到 Nova，选择 Google Chrome 或 Chromium，按需填写连接名称，点击 **连接 CDP**。核对 Chrome 的请求并亲自允许。授权期间，使用该 Nova 后端的会话可以操作此实例的普通网页，包括已登录的页面。
3. 需要独立的临时无痕会话时，连接前勾选 **允许 Nova 新建临时无痕窗口**。需要其他实例时，分别授权并为每个实例命名。可在连接列表中切换默认实例，查看按实例分组的标签、定位页面或复制完整标签 ID。
4. 点击 **断开 CDP**，再到 Chrome 中关闭远程调试。Nova 只断开调试连接，正常浏览器保持运行。Nova 创建的临时无痕上下文会随调试连接销毁。意外断开后，请主动重连并重新列出标签，旧 ID 会失效，原操作不会自动重放。

用户拒绝、没有打开调试、浏览器策略禁用调试或未连接时，Nova 只可使用自管无头浏览器。需要本机安装兼容的 Chrome 或 Chromium。首次打开页面时才启动进程，列标签和查状态不会启动它。无头模式使用 Nova 独立的持久配置目录，可在侧栏手动登录。保留已有 Nova 无头目录，不再从日常 Chrome 导入 Cookie 和站点存储。**切到有头** 只打开当前 HTTP(S) 地址并切换会话控制，目标浏览器使用自己的登录态。

## 同步登录态

在 **设置 → 剑来** 连接浏览器后，点击对应实例的 **同步登录态**。每次连接都需要在本机手动开启，只能选择一个实例。切换默认连接不改变同步来源。

开启后，Nova 自动新建的网页和侧栏新标签会在所选 Chrome 中以普通后台标签打开。它们使用同一浏览器上下文，网站按原有规则访问 Cookie 和同源 localStorage。登录、续期、退出和账号切换会对该上下文的其他页面生效。仅存在于原标签内存或 sessionStorage 中的状态未必可复用。

| 操作 | 登录环境 |
| --- | --- |
| 同步开启后自动新建页面或在侧栏新建标签 | 所选 Chrome 的普通后台标签，能在 Chrome 标签栏看到，Nova 侧栏可以预览和操作 |
| 指定 `mode="headless"` | 仍使用 Nova 独立无头配置。首次使用需在其中登录，后续由该配置保存 |
| 指定 `mode="real"`、指定标签、请求前台或临时无痕 | 保留原先的选择和授权范围 |
| 停止同步、掉线或退出 Nova | 新任务恢复常规路由。没有已连接实例时只可用独立无头模式 |

同步不会迁移现有无头标签或复制日常 Chrome 的登录凭据。停止同步会移除同步标签的侧栏预览，已打开的普通标签仍留在 Chrome 中。需要停止 Nova 对该浏览器的所有控制时，请断开 CDP。同步期间，侧栏“显示标签”会定位到原标签并保留表单和页面进度。

`browser_debug(kind="status")` 的 `loginSyncId` 标明当前同步实例。自动新建同步页会返回 `loginSync=true`、`mode="real"` 和 `background=true`。同步开关只在本机界面提供，模型和 Starlink 远端不能选择同步账号。

## 功能与边界

| 场景 | 已授权的 Chrome | Nova 自管无头模式 |
| --- | --- | --- |
| 已有页面 | 仅暴露已确认的默认上下文中的普通 HTTP(S) 页面和空白页。标签为 `CD-…` | 限当前会话拥有的 `H…` 标签 |
| 导航与交互 | 新建、后台打开、切换、关闭、前进、后退、刷新、跳转、新窗口、JS 对话框 | 同一 CDP 引擎，支持侧栏实时预览与手动操作 |
| 页面和调试 | 同源与跨站 iframe、DOM、截图、标注、键鼠、脚本、控制台及网络 | 使用相同工具和页面运行时 |
| 下载后上传 | 只跟踪已附着页面的下载。完成事件返回的实际文件须存在。若无最终路径，请用户把文件放入工作区 | 使用受管下载目录并处理重名 |
| 原生窗口 | Windows 上保留前台探测和 `delta.handoff` 到剑来的路径。网页文件上传优先走 CDP | 没有真实桌面窗口供剑来操作 |
| 多配置与无痕 | 每个独立端点单独连接。无痕限另行授权后由 Nova 创建的上下文 | 独立持久配置，不接入日常 Profile |
| 工具栏与分组 | 控制、状态和按实例分组的页面列表在 Nova 内。没有 Chrome 原生工具栏图标，也不创建 Chrome 原生标签组 | Nova 侧栏管理会话页面 |

同一 Chrome 进程中的其他 Profile 和用户已开的无痕窗口不会自动纳入控制。能在某个站点登录，并不意味着能取得另一个窗口中尚未提交的表单、页面内存或标签历史。未授权时也不能指定 `mode="real"` 或用旧标签执行操作。

连接真实 Chrome 后，首页的无头开关控制是否同时使用独立无头浏览器。未开启登录态同步时，双引擎下新公开页面优先走无头模式，已绑定的真实标签可继续操作。使用 `browser_debug(kind="status")` 查看 `cdpConnected`、`headlessRunning` 和默认实例。使用 `browser_tabs(action="list")` 取得标签 ID，传完整 `tab` 选择已有页面，传 `mode="real"` 在真实 Chrome 打开新页。使用 `incognito=true` 列出或新建已授权的临时无痕页面。

## 授权范围

- 仅本机 Nova 主界面可以管理连接。Starlink 远程调用和模型工具不能发起 CDP 授权。剑来向导只负责打开设置，不替用户切换开关或批准连接。
- 点击连接时，只读取指定浏览器的 `DevToolsActivePort`。不扫描端口。对已明确开放调试的独立实例可手动填入本机浏览器级 `ws://127.0.0.1:端口/devtools/browser/标识`。此类端点可能不再询问授权，请保护好地址。Nova 不保存地址，不在状态中回显。
- 独立无头进程禁用扩展，使用单独的用户数据目录和动态回环端口。请勿把调试端口暴露到网络，也不要给日常 Chrome 强加调试启动参数。
- 上传可用工作区内的普通文件。已连接 Chrome 的下载仅按完成事件确认的文件路径放行，不开放整个用户下载目录。Chrome 的保存提示和下载策略保留原样。
- 参考 [Chrome 对已运行浏览器的授权流程](https://developer.chrome.com/blog/chrome-devtools-mcp-debug-your-browser-session)、[Chrome 136 起的默认目录限制](https://developer.chrome.com/blog/remote-debugging-port) 和 [CDP 下载事件的可选 filePath](https://github.com/ChromeDevTools/devtools-protocol/blob/master/pdl/domains/Browser.pdl)。

## 复现验证

安装前端和 Tauri 构建依赖，在仓库根目录运行以下命令。

```sh
npm run check
npm run build
node --test scripts/chrome-tools.test.mjs scripts/jianlai-tools.test.mjs scripts/automation-schema.test.mjs
cargo test --manifest-path src-tauri/Cargo.toml --lib browser:: -- --test-threads=1
```

Linux 需要 Xvfb 和可正常使用原生沙箱的 Chrome 或 Chromium。用非 root 用户单独运行以下集成测试，避免多个 Tauri 事件循环和全局配置互相影响。

```sh
NOVA_CHROME_BIN=/usr/bin/chromium node scripts/chrome-cdp-smoke.mjs
xvfb-run -a cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --exact browser::engine::cdp_attached_test::real_chromium_without_extension_through_browser_tools --nocapture
```

- [设置页测试](../scripts/chrome-cdp-smoke.mjs) 在真实 Chromium 中渲染 Solid 控件，模拟 Tauri IPC 和剑来回调，验证不会自动连接、授权选项、同步开关、实例选择、定位、断开和拒绝路径。
- [集成测试](../src-tauri/src/browser/cdp_attached_test.rs) 使用生产工具、Tauri 句柄、本机测试站点和临时浏览器配置。先启动无调试端口的普通窗口，再启动两个禁用扩展、显式启用回环调试的实例。验证标签路由、同源和跨站 iframe、截图输入、上传限制、下载后读回上传内容、弹窗、导航、无痕隔离、重连、侧栏切换控制和掉线保护。本机测试站点用合成的 HttpOnly Cookie 和 localStorage 验证共享登录、续期、注销以及独立无头隔离。测试中的命令行调试端点不会覆盖 Chrome 亲自确认的弹窗流程。
- Windows 可运行 `node scripts/native-browser-smoke.mjs path/to/nova.exe`，使用隔离 Nova、WebView2 和 Chrome。调试版如需 Vite 请先启动前端服务。另需人工验证剑来打开设置、拒绝与允许授权、原生文件框交接、真实多屏和不同 DPI。
