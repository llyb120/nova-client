# Nova Starlink Web / 手机端使用与部署指南

Nova Starlink 现已支持**纯浏览器 / 手机 PWA 客户端**与**全界面响应式适配**，在手机浏览器上即可直接操控远程 Nova 桌面端（完整会话、权限审批、文件树与代码预览、Git 变动、交互式终端与快捷按键、远程目录选择、设置同步）。

## 1. 构建 Web / PWA 静态产物

```bash
npm run build:web
```

构建产物输出到 `dist-web/`，使用相对路径（`base: "./"`），可直接部署到中转站或任意反向代理下的子路径（例如 `/starlink/`）。

## 2. 方式一：通过中转站原生托管（推荐公网长期使用）

1. 将 `dist-web/` 静态目录挂载到中转站的 `/starlink/` 路径下（保留尾斜杠 `/starlink/`，静态文件回退到 `index.html`）。
2. 在中转站的 `/v2/starlink/client` WebSocket 升级入口兼容浏览器鉴权：
   - 浏览器原生 `WebSocket` 无法设置自定义 `Authorization` 请求头，Web 客户端会携带 query 参数 `?token=<team_token>&version=<ver>`；
   - 中转站验证顺序改为：优先读取 `Authorization: Bearer <token>`，缺失时回退读取 URL query `token` 参数（强烈建议公网必须使用 HTTPS/WSS，且反向代理访问日志脱敏 `token` 参数）。
3. 在桌面 Nova 打开 **设置 → Starlink → 手机扫码接入**，手机扫码即可自动填入 Token 并连接，支持「添加到主屏幕」以 PWA 全屏运行。

## 3. 方式二：零改中转站，立即用内置桥接服务体验

如果现有中转站尚未增加 `?token=` 兼容，可以直接使用仓库内置的零依赖 Web/WS 桥接服务：

```bash
npm run build:web
npm run starlink:web -- --port 8321 --upstream https://your-relay-server
```

它同时做两件事：
- 托管 `dist-web/` 响应式 PWA 前端；
- 接管浏览器发来的 `/v2/starlink/client?token=...&server=...` 连接，自动补上 `Authorization: Bearer <token>` 请求头再转发到上游中转站（HTTP/HTTPS 均可）。

手机连同一局域网（或 Tailscale / 反向代理），打开控制台打印的 `http://<局域网IP>:8321/` 即可直接使用，也可以在桌面端 **设置 → Starlink → 手机扫码接入** 中将 Web 入口地址临时改为该地址并扫码。

## 4. 移动端适配说明

- **<= 768px 自动启用移动模式**：侧边栏收起为 0px 占位、点击顶栏菜单按钮滑出全高抽屉（支持向左滑动关闭、选择会话自动收起）；
- **软键盘与安全区**：结合 `viewport-fit=cover`、`env(safe-area-inset-*)` 与 `visualViewport` 实时同步 `--app-height`，输入框字体 `>= 16px` 避免 iOS 自动缩放，触屏下回车默认换行以防误发；
- **附件与文件传输**：点击输入框回形针按钮直接调用手机相册/文件选择器，诊断与账号导出自动触发浏览器下载；
- **终端与工作区**：工作区侧栏全屏覆盖并在选文件后自动切到预览；终端会话支持在「世界线对话」与「交互终端」间全宽切换，并提供 `Esc / Ctrl+C / Tab / 方向键 / Enter` 触控快捷按键条。
