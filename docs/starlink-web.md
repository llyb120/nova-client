# Starlink 手机 / 浏览器纯中转方案（零部署前端页面）

Nova 客户端已内置完整移动端响应式界面（`<= 768px` 自动启用抽屉导航、触控终端快捷键栏、全屏工作区/设置弹窗与 PWA 适配），并在桌面端 Starlink Host 中新增了 `web.asset` 内嵌静态资源转发协议。

**核心优势：**

- **中转站 `server` 无需部署任何 Nova 前端构建产物**，也不需要配置 CI 推送或静态文件同步脚本；
- 桌面端 Nova 升级重启后，手机浏览器自动拿到与该桌面端**严格同版本**的前端页面，彻底消灭前后端协议错配；
- 首屏核心资源仅 ~470 KB gzip（全量 ~4.3 MB gzip，大型模块按需懒加载），中转站按 `(hostVersion, path)` 缓存后，同一版本的资源仅需从桌面端拉取一次。

---

## 整体链路

```text
手机浏览器 ── HTTPS GET /starlink/* ──▶ 中转站 server ──(缓存未命中时 web.asset)──▶ 桌面端 Nova Host (内嵌 dist/)
手机浏览器 ── WSS /v2/starlink/client ─▶ 中转站 server ──(现有 Starlink 通道)─────▶ 桌面端 Nova Host (Tauri IPC)
```

---

## 中转站 `server` 对接规范

独立中转站项目只需在现有 Starlink 路由上补齐以下 **3 处能力**（可直接参考本仓库零依赖参考实现 `scripts/starlink-web-server.mjs` 中的 `createStarlinkRelayServer`）：

### 1. HTTP 入口 `/starlink/*` 与 `HttpOnly` Cookie 鉴权

| 路由 | 行为 |
| --- | --- |
| `GET /starlink` | `302` 重定向至 `/starlink/`（保留原 query） |
| `GET /starlink/?token=<tok>` | 签发 `Set-Cookie: starlink_token=<tok>; Path=/; HttpOnly; SameSite=Lax; Secure`（HTTPS 时带 `Secure`），立即 `302` 跳转至 `/starlink/` 剥离 URL 中的 token |
| `POST /starlink/login` | 接收表单/JSON `token`，写同上 `HttpOnly` Cookie 并 `303` 跳转 `/starlink/` |
| `POST /starlink/logout` | 清除 `starlink_token` Cookie（`Max-Age=0`）并返回 `200 {"ok":true}` |
| `GET /starlink/`（未带 Cookie） | 返回极简内置 Token 输入表单页（`Cache-Control: no-store`） |
| `GET /starlink/*`（已带 Cookie） | 查找该 token 对应的在线 Host（不在线返回 `503` 提示页）；命中 `(hostVersion, path)` 内存 LRU 缓存直接返回，否则经 Host WS 发 `web.asset` 拉取并缓存 |

**HTML 注入与缓存头约定：**

- 返回 `text/html`（即 `index.html`）时，在 `</head>` 前注入：
  ```html
  <meta name="nova-starlink-auth" content="cookie" />
  ```
  并设置 `Cache-Control: no-store`。
- 当 `web.asset.res` 中 `immutable === true`（`assets/*` 含内容哈希的文件）时，设置：
  ```http
  Cache-Control: public, max-age=31536000, immutable
  ```
- 其余顶层静态文件（`manifest.webmanifest`、`app-icon.png`、`starlink-sw.js`）设置 `Cache-Control: no-cache`。
- **缓存键**：`${hostVersion}:${path}`（`hostVersion` 来自桌面端连 `/v2/starlink/host` 时携带的 `X-Relay-Version` 请求头）；建议做单飞（singleflight）去重与 LRU 内存上限（如 64 MiB）。

### 2. Host WS 新增 `web.asset` 与 NV 二进制直通 / 分片协议

复用桌面端已连上的 `/v2/starlink/host` WebSocket。中转站在 `host.ready` 中声明 `"binaryEnvelope": true` 后，桌面端自动启用 **NV 二进制直通封包**（零 Base64、可压缩文本在桌面端一次性 gzip、超 256 KiB 按 128 KiB 分片低优发送），否则自动回退传统 JSON+Base64：

**NV 二进制封包格式：**

```text
[2B 魔数 "NV" (0x4E 0x56)][4B headerLen (uint32 BE)][UTF-8 JSON header][原始/预压缩二进制体]
```

**中转站 → 桌面端 Host（请求）：**

```json
{
  "op": "web.asset",
  "id": "wa-1",
  "path": "assets/App-xxxx.js"
}
```

**桌面端 Host → 中转站（单帧 NV 二进制响应，<= 256 KiB）：**

- Header：`{"op":"web.asset.res","id":"wa-1","ok":true,"path":"assets/App-xxxx.js","mime":"text/javascript; charset=utf-8","immutable":true,"version":"0.1.807","encoding":"gzip"}`
- Body：直接为预压缩 gzip 字节（不可压缩的 `.png`/`.woff2` 为 `encoding:""` 原始字节）。中转站直接原样存 LRU 缓存并在 HTTP 响应中透传 `Content-Encoding: gzip`（零解压、零重压）。

**桌面端 Host → 中转站（大文件分片 NV 二进制响应，> 256 KiB 按 128 KiB 切分）：**

- 首片 Header：`{"op":"web.asset.chunk","id":"wa-1","seq":0,"total":3,"final":false,"path":"...","mime":"...","immutable":true,"version":"...","encoding":"gzip"}`
- 后续片 Header：`{"op":"web.asset.chunk","id":"wa-1","seq":1,"total":3,"final":false}`，末片 `"final":true`；低优通道发送，允许交互帧随时插队。

**高阶性能优化（均已在 `nova-server` 与 `nova-client` 内置）：**

- **冷启动子资源预热**：`nova-server` 首次 MISS 拿到 `index.html` 时解析 `./assets/*` 引用并后台并发预拉至 LRU；
- **强 ETag + 304 & 磁盘持久化缓存**：静态资源返回 `ETag` 支持 `304 Not Modified`，`nova-server` 可通过 `-starlink-cache-dir`（默认 `starlink-cache`，自动保留最新 2 个版本）实现重启免重拉；
- **Service Worker 静态资源缓存**：`public/starlink-sw.js` 对带内容哈希的 `assets/*` 使用浏览器 `Cache Storage` Cache-First 加速（永不缓存 HTML）；
- **能力协商与终端微批**：客户端通过 `X-Starlink-Caps: bin,batch` 或 `?caps=bin,batch` 声明能力，中转站经 `client.open.caps` 透传给 Host，开启 `asset.res`/`invoke.res(raw)` 零 Base64 直通与 16ms `channel.batch` 终端微批合并（老客户端自动无感降级）。

### 3. `/v2/starlink/client` 支持 Cookie 鉴权

浏览器原生 `WebSocket` 无法自定义 `Authorization` 请求头，但会自动携带同源 `HttpOnly` Cookie。请让 `/v2/starlink/client` 按如下优先级读取 token：

1. `Authorization: Bearer <token>`（桌面端 Nova 原有方式，完全兼容）；
2. `Cookie: starlink_token=<token>`（手机/浏览器纯中转模式，推荐，token 不暴露给 JS 和地址栏）；
3. `?token=<token>`（兼容扫码/手动连接引导页直连）。

此外，建议中转站发给客户端的 `ready` 帧附带 `targetId`（`sha256(token)` 前 16 位十六进制，与桌面端 `localStorage` 隔离键保持一致）：

```json
{
  "op": "ready",
  "hostName": "Office-PC",
  "hostVersion": "0.1.807",
  "targetId": "9f86d081884c7d65"
}
```

---

## 本地联调与验证

```bash
# 1. 构建统一的桌面/Web 前端产物（输出至 dist/，相对路径 base: "./"）
npm run build

# 2. 启动内置纯中转参考服务（零静态文件部署，同时监听 /v2/starlink/host、/v2/starlink/client 与 /starlink/*）
npm run starlink:web -- --port 8321

# 3. 也可启动桥接代理模式测试现有未改动的远端中转站
npm run starlink:web -- --port 8321 --upstream https://your-relay.example.com

# 4. 运行纯中转协议单测 + Playwright 移动端真浏览器 E2E（390x844 & 1280x800）
npm run test:starlink-web
```
