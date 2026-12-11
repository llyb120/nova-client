# Nova Starlink Web / 手机端使用与自动更新部署指南

Nova Starlink 现已支持**纯浏览器 / 手机 PWA 客户端**与**全界面响应式适配**，在手机浏览器上即可直接操控远程 Nova 桌面端（完整会话、权限审批、文件树与代码预览、Git 变动、交互式终端与快捷按键、远程目录选择、设置同步）。

---

## 1. 单台服务器自动跟随 Nova 更新（推荐配置）

每次 `master`（正式版）或 `develop`（开发版）发版时，GitHub Actions 会并行构建 `dist-web/`（内含 `version.json`）并上传 `starlink-web-{ver}.tar.gz` 与 `.sha256` 到对应 GitHub Release。

单台服务器提供 **两种零停机自动更新方式**，任选其一即可（都采用 `releases/<tag>` + `current` 软链原子切换，保留最近 5 个版本，更新期间无半截文件、无需重启 Nginx 或 Node 进程）：

### 方式 A：GitHub Actions 通过 SSH 自动推送（最省心，服务端零脚本）

1. 在单台服务器上准备目录，并将 Nginx 或中转站 `/starlink/` 静态根目录指向 `/var/www/starlink/current`：
   ```nginx
   location /starlink/ {
     alias /var/www/starlink/current/;
     try_files $uri $uri/ /starlink/index.html;
     add_header Cache-Control "no-cache";
   }
   location /starlink/assets/ {
     alias /var/www/starlink/current/assets/;
     add_header Cache-Control "public, max-age=31536000, immutable";
   }
   ```
2. 在 GitHub 仓库 **Settings → Secrets and variables → Actions** 中添加以下 Secrets：
   - `STARLINK_DEPLOY_HOST`：服务器 IP 或域名（必填）
   - `STARLINK_DEPLOY_KEY`：部署用 SSH 私钥（必填）
   - `STARLINK_DEPLOY_USER`：SSH 用户名（可选，默认 `root`）
   - `STARLINK_DEPLOY_PORT`：SSH 端口（可选，默认 `22`）
   - `STARLINK_DEPLOY_PATH`：正式版部署目录（可选，默认 `/var/www/starlink`）
   - `STARLINK_DEPLOY_KNOWN_HOSTS`：服务器公钥指纹（可选，建议配置以严格校验主机指纹）
   - `STARLINK_DEPLOY_RELOAD_CMD`：切换完成后可选执行的自定义命令（通常留空，Nginx 实时跟随软链）
   - `STARLINK_DEVELOP_DEPLOY_PATH`：若希望 `develop` 分支也自动部署到测试目录（例如 `/var/www/starlink-dev`），单独配置该 Secret 即可，未配置时不会覆盖正式目录。

配置完毕后，每次推送到 `master` 发版，CI 会在发布 GitHub Release 后自动上传校验并原子切换 `/var/www/starlink/current`，约 30 秒内生效；可随时访问 `/starlink/version.json` 验证线上版本。

### 方式 B：免配 SSH 私钥——服务端主动拉取 + Webhook 秒级热更新

如果不想把服务器 SSH 私钥存入 GitHub Secrets：

- **搭配内置 Web/WS 桥接服务（零改中转站即可手机直连）**：
  ```bash
  node scripts/starlink-web-server.mjs \
    --port 8321 \
    --upstream https://你的中转站地址 \
    --data-dir /var/www/starlink \
    --auto-update-repo llyb120/nova-client \
    --channel release \
    --check-interval 300 \
    --reload-token "$STARLINK_RELOAD_TOKEN"
  ```
  - 进程启动时及每 5 分钟自动检查 GitHub Release 新版并原子切换 `/var/www/starlink/current`（零重启生效，`/healthz` 可查看当前版本与最近同步状态）。
  - 若希望发版后**秒级更新**，在 GitHub Secrets 配 `STARLINK_DEPLOY_WEBHOOK=https://你的域名/internal/starlink-web/reload` 与 `STARLINK_DEPLOY_WEBHOOK_TOKEN=$STARLINK_RELOAD_TOKEN`，CI 发完版立刻回调触发拉取。
- **搭配 Nginx 静态托管（用 cron / systemd timer 定时拉取）**：
  ```bash
  # 例如每 5 分钟检查一次（版本相同直接跳过，零流量下载）
  */5 * * * * node /opt/nova/scripts/starlink-web-sync.mjs --repo llyb120/nova-client --channel release --dir /var/www/starlink
  ```

---

## 2. 本地手工构建与局域网体验

```bash
npm run build:web
npm run starlink:web -- --port 8321 --upstream https://你的中转站地址
```

- 静态产物输出到 `dist-web/`（使用相对路径 `base: "./"`，可挂载到任意子路径）。
- `starlink-web-server.mjs` 会托管前端并把浏览器的 `/v2/starlink/client?token=...&server=...` 转换为 `Authorization: Bearer <token>` 转发给上游中转站，即使现有中转站尚未增加 query 鉴权兼容，手机也可立即使用。
- 手机连同一局域网（或 Tailscale / 公网反代）打开地址即可，或在桌面端 **设置 → Starlink → 手机扫码接入** 填入入口地址生成二维码扫码直连。

---

## 3. 中转站原生托管要求（可选，省去独立桥接进程）

若希望直接由现有中转站承载 `/starlink/` 而不再运行 `starlink-web-server.mjs`：
1. 将中转站 `/starlink/` 静态目录指向 `/var/www/starlink/current`（SPA 回退到 `index.html`）；
2. 在 `/v2/starlink/client` WebSocket 升级入口：优先读 `Authorization: Bearer <token>`，缺失时回退读 URL query `token` 参数（公网务必启用 HTTPS/WSS 并对访问日志中的 `token` 脱敏）。
