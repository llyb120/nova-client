#!/usr/bin/env node
/**
 * Nova Starlink 纯中转参考服务端 & 本地测试桥接工具（零第三方依赖）。
 *
 * 支持两种模式：
 *   1. 纯中转参考模式（默认 / `--relay`，零静态页面部署）：
 *      - `WS /v2/starlink/host`：桌面端 Nova Host 接入，上报 `X-Relay-Version` 与主机名；
 *      - `GET /starlink/*`：未登录时返回配对页；鉴权后按 `(targetId, hostVersion, path)` 缓存，
 *        未命中时通过同一条 Host WS 发送 `web.asset` 帧拉取桌面端内嵌前端，并注入 Cookie 鉴权标记；
 *      - `WS /v2/starlink/client`：浏览器使用 HttpOnly Cookie，原生客户端使用 Bearer。
 *   2. 桥接代理模式（指定 `--upstream <relay>`）：
 *      - 独立页面跳转至指定上游配对。原生 WS 调试连接通过 Authorization 请求头鉴权。
 *
 * 用法：
 *   node scripts/starlink-web-server.mjs --port 8321
 *   node scripts/starlink-web-server.mjs --port 8321 --upstream https://relay.example.com [--dir dist]
 */
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const UPSTREAM_TIMEOUT_MS = 15_000;
const WEB_ASSET_TIMEOUT_MS = 20_000;
const COMPRESS_MIN_BYTES = 1024;
const MAX_FRAME_BYTES = 32 * 1024 * 1024;
const MAX_LOGIN_BODY_BYTES = 8 * 1024;
const DEFAULT_MAX_CACHE_BYTES = 64 * 1024 * 1024;
const COOKIE_NAME = "starlink_token";

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".webmanifest": "application/manifest+json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".wasm": "application/wasm",
};

function deriveAcceptKey(wsKey) {
  return crypto.createHash("sha1").update(wsKey + WS_GUID).digest("base64");
}

function sha256Hex16(text) {
  return crypto.createHash("sha256").update(text, "utf8").digest("hex").slice(0, 16);
}

/** 构造 RFC 6455 服务端发送帧（不加掩码；支持任意长度）。 */
export function encodeWsFrame(opcode, payloadBuf, masked = false) {
  const payload = Buffer.isBuffer(payloadBuf) ? payloadBuf : Buffer.from(payloadBuf);
  const len = payload.length;
  const maskBit = masked ? 0x80 : 0x00;
  let header;
  if (len < 126) {
    header = Buffer.from([0x80 | opcode, maskBit | len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = maskBit | 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = maskBit | 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  if (!masked) {
    return Buffer.concat([header, payload]);
  }
  const mask = crypto.randomBytes(4);
  const maskedBody = Buffer.allocUnsafe(len);
  for (let i = 0; i < len; i += 1) {
    maskedBody[i] = payload[i] ^ mask[i & 3];
  }
  return Buffer.concat([header, mask, maskedBody]);
}

function buildWsCloseFrame(code, reason) {
  const reasonBytes = Buffer.from(reason || "", "utf8").subarray(0, 120);
  const payload = Buffer.alloc(2 + reasonBytes.length);
  payload.writeUInt16BE(code, 0);
  reasonBytes.copy(payload, 2);
  return encodeWsFrame(0x8, payload, false);
}

export function encodeStarlinkPayload(obj, masked = false) {
  const raw = Buffer.from(JSON.stringify(obj), "utf8");
  if (raw.length > MAX_FRAME_BYTES) {
    throw new Error("Starlink 帧超过 32 MiB");
  }
  if (raw.length < COMPRESS_MIN_BYTES) {
    return encodeWsFrame(0x1, raw, masked);
  }
  const compressed = zlib.gzipSync(raw);
  return encodeWsFrame(0x2, compressed, masked);
}

export function decodeStarlinkPayload(opcode, payload) {
  if (opcode === 0x1) {
    if (payload.length > MAX_FRAME_BYTES) throw new Error("Starlink 帧超过 32 MiB");
    return JSON.parse(payload.toString("utf8"));
  }
  if (opcode === 0x2) {
    const isGzip = payload.length >= 2 && payload[0] === 0x1f && payload[1] === 0x8b;
    const raw = isGzip ? zlib.gunzipSync(payload, { maxOutputLength: MAX_FRAME_BYTES }) : payload;
    if (raw.length > MAX_FRAME_BYTES) throw new Error("Starlink 帧超过 32 MiB");
    return JSON.parse(raw.toString("utf8"));
  }
  throw new Error(`不支持的 Starlink 帧 opcode=${opcode}`);
}

/** 轻量 RFC 6455 帧读取器（支持多片 continuation 帧、Ping/Pong、Close 与 32 MiB 上限）。 */
export function attachWsStream(socket, initialHead, handlers = {}) {
  const { onFrame, onClose, onError, maskedSend = false } = handlers;
  let buffer = initialHead && initialHead.length > 0 ? Buffer.from(initialHead) : Buffer.alloc(0);
  let fragOpcode = 0;
  let fragChunks = [];
  let fragBytes = 0;
  let closed = false;

  const fireClose = () => {
    if (closed) return;
    closed = true;
    onClose?.();
  };

  const processBuffer = () => {
    while (buffer.length >= 2) {
      const fin = (buffer[0] & 0x80) !== 0;
      const opcode = buffer[0] & 0x0f;
      const masked = (buffer[1] & 0x80) !== 0;
      let payloadLen = buffer[1] & 0x7f;
      let offset = 2;
      if (payloadLen === 126) {
        if (buffer.length < 4) return;
        payloadLen = buffer.readUInt16BE(2);
        offset = 4;
      } else if (payloadLen === 127) {
        if (buffer.length < 10) return;
        payloadLen = Number(buffer.readBigUInt64BE(2));
        offset = 10;
      }
      if (payloadLen > MAX_FRAME_BYTES) {
        socket.end(buildWsCloseFrame(1009, "Starlink frame too large"));
        fireClose();
        return;
      }
      const maskOffset = offset;
      if (masked) offset += 4;
      if (buffer.length < offset + payloadLen) return;

      const payload = Buffer.from(buffer.subarray(offset, offset + payloadLen));
      if (masked) {
        const mask = buffer.subarray(maskOffset, maskOffset + 4);
        for (let i = 0; i < payload.length; i += 1) {
          payload[i] ^= mask[i & 3];
        }
      }
      buffer = buffer.subarray(offset + payloadLen);

      if (opcode === 0x8) {
        try { socket.end(encodeWsFrame(0x8, Buffer.alloc(0), maskedSend)); } catch { /* ignore */ }
        fireClose();
        return;
      }
      if (opcode === 0x9) {
        try { socket.write(encodeWsFrame(0xa, payload, maskedSend)); } catch { /* ignore */ }
        continue;
      }
      if (opcode === 0xa) {
        continue;
      }

      if (opcode === 0x0) {
        if (!fragOpcode) continue;
        fragBytes += payload.length;
        if (fragBytes > MAX_FRAME_BYTES) {
          socket.end(buildWsCloseFrame(1009, "Starlink frame too large"));
          fireClose();
          return;
        }
        fragChunks.push(payload);
        if (!fin) continue;
        const full = Buffer.concat(fragChunks);
        const op = fragOpcode;
        fragOpcode = 0;
        fragChunks = [];
        fragBytes = 0;
        try {
          onFrame?.(decodeStarlinkPayload(op, full));
        } catch (err) {
          onError?.(err);
        }
        continue;
      }

      if (opcode === 0x1 || opcode === 0x2) {
        if (!fin) {
          fragOpcode = opcode;
          fragChunks = [payload];
          fragBytes = payload.length;
          continue;
        }
        try {
          onFrame?.(decodeStarlinkPayload(opcode, payload));
        } catch (err) {
          onError?.(err);
        }
      }
    }
  };

  socket.on("data", (chunk) => {
    buffer = buffer.length > 0 ? Buffer.concat([buffer, chunk]) : Buffer.from(chunk);
    processBuffer();
  });
  socket.on("close", fireClose);
  socket.on("end", fireClose);
  socket.on("error", (err) => {
    onError?.(err);
    fireClose();
  });

  if (buffer.length > 0) processBuffer();

  return {
    send(obj) {
      if (closed || socket.destroyed) return false;
      try {
        socket.write(encodeStarlinkPayload(obj, maskedSend));
        return true;
      } catch {
        return false;
      }
    },
    close(code = 1000, reason = "") {
      if (closed) return;
      closed = true;
      try {
        socket.end(buildWsCloseFrame(code, reason));
      } catch {
        try { socket.destroy(); } catch { /* ignore */ }
      }
    },
  };
}

function rejectWsUpgradeWithClose(clientSocket, wsKey, httpStatus, customReason) {
  const codeMap = {
    401: [4401, "目标机 token 无效或未授权"],
    403: [4401, "目标机 token 无效或未授权"],
    503: [4503, "目标机不在线或未开启 Starlink"],
    404: [4404, "中转站未提供 Starlink 端点，请升级中转站"],
    405: [4404, "中转站未提供 Starlink 端点，请升级中转站"],
    426: [4404, "中转站未提供 Starlink 端点，请升级中转站"],
    501: [4404, "中转站未提供 Starlink 端点，请升级中转站"],
  };
  const [wsCode, defaultReason] = codeMap[httpStatus] || [4500, `中转站返回 HTTP ${httpStatus}`];
  const reason = customReason || defaultReason;
  if (!wsKey) {
    clientSocket.end(`HTTP/1.1 ${httpStatus} Error\r\nContent-Length: 0\r\n\r\n`);
    return;
  }
  const accept = deriveAcceptKey(wsKey);
  clientSocket.write(
    `HTTP/1.1 101 Switching Protocols\r\n`
    + `Upgrade: websocket\r\n`
    + `Connection: Upgrade\r\n`
    + `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
  clientSocket.write(buildWsCloseFrame(wsCode, reason));
  clientSocket.end();
}

function acceptWsUpgrade(socket, wsKey) {
  const accept = deriveAcceptKey(wsKey);
  socket.write(
    `HTTP/1.1 101 Switching Protocols\r\n`
    + `Upgrade: websocket\r\n`
    + `Connection: Upgrade\r\n`
    + `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
}

function parseCookies(cookieHeader) {
  const out = Object.create(null);
  const raw = String(cookieHeader || "");
  if (!raw) return out;
  for (const part of raw.split(";")) {
    const idx = part.indexOf("=");
    if (idx <= 0) continue;
    const key = part.slice(0, idx).trim();
    const val = part.slice(idx + 1).trim();
    if (!key) continue;
    try {
      out[key] = decodeURIComponent(val);
    } catch {
      out[key] = val;
    }
  }
  return out;
}

function extractBearerToken(authHeader) {
  const raw = String(authHeader || "").trim();
  if (!raw.toLowerCase().startsWith("bearer ")) return "";
  return raw.slice(7).trim();
}

function allowedOrigin(req) {
  const origin = req.headers.origin;
  if (!origin) return true; // 原生 Nova 连接
  return origin === (isSecureRequest(req) ? "https://" : "http://") + req.headers.host;
}

function isSecureRequest(req) {
  const xfProto = String(req.headers["x-forwarded-proto"] || "").split(",")[0].trim().toLowerCase();
  return xfProto === "https" || Boolean(req.socket?.encrypted);
}

function formatAuthCookie(token, secure, clear = false) {
  const parts = [
    `${COOKIE_NAME}=${clear ? "" : encodeURIComponent(token)}`,
    "Path=/",
    "HttpOnly",
    "SameSite=Lax",
  ];
  if (clear) {
    parts.push("Max-Age=0");
  }
  if (secure) parts.push("Secure");
  return parts.join("; ");
}

function escapeHtml(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

function rewriteHtmlRootAssetPaths(html) {
  return String(html).replace(/(\b(?:src|href)\s*=\s*["'])\/([^/"'<>\s][^"'<>]*)(["'])/gi, "$1./$2$3");
}

function injectMetaTags(html, tags) {
  const snippet = tags.filter(Boolean).join("\n    ");
  if (!snippet) return html;
  if (html.includes("</head>")) {
    return html.replace("</head>", `    ${snippet}\n  </head>`);
  }
  return `${snippet}\n${html}`;
}

function renderLoginShell({ error = "", offline = false } = {}) {
  const subtitle = offline
    ? "目标桌面端 Nova 当前不在线或未开启 Starlink 服务。确认桌面端在线后点击重试，或更换配对码。"
    : "输入目标电脑 Nova「设置 → Starlink → 手机扫码接入」中的配对码，即可免部署直接中转进入桌面端界面。";
  const banner = error
    ? `<p class="err">${escapeHtml(error)}</p>`
    : "";
  const retryBtn = offline
    ? `<a class="btn secondary" href="./">重新检测主机在线状态</a>`
    : "";
  return `<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover" />
  <meta name="theme-color" content="#12151b" />
  <link rel="icon" href="data:," />
  <title>Nova Starlink</title>
  <style>
    :root{color-scheme:dark;--bg:#12151b;--card:#1a1f29;--fg:#e8edf5;--muted:#9aa5b5;--accent:#5b8cff;--border:#2b3342;--err:#ff6b72}
    *{box-sizing:border-box}
    body{margin:0;min-height:100dvh;display:flex;align-items:center;justify-content:center;padding:20px;background:var(--bg);color:var(--fg);font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif}
    main{width:100%;max-width:400px;background:var(--card);border:1px solid var(--border);border-radius:16px;padding:24px;display:flex;flex-direction:column;gap:14px}
    h1{margin:0;font-size:20px}
    p{margin:0;font-size:14px;line-height:1.5;color:var(--muted)}
    .err{color:var(--err);background:rgba(255,107,114,.12);padding:10px 12px;border-radius:10px}
    form{display:flex;flex-direction:column;gap:12px}
    input{width:100%;padding:12px 14px;font-size:16px;border-radius:10px;border:1px solid var(--border);background:var(--bg);color:var(--fg);outline:none}
    input:focus{border-color:var(--accent)}
    .btn{display:block;width:100%;text-align:center;text-decoration:none;border:0;border-radius:10px;padding:12px 16px;font-size:15px;font-weight:600;cursor:pointer;background:var(--accent);color:#fff}
    .btn.secondary{background:transparent;border:1px solid var(--border);color:var(--fg)}
  </style>
</head>
<body>
  <main>
    <h1>Nova Starlink</h1>
    <p>${escapeHtml(subtitle)}</p>
    ${banner}
    ${retryBtn}
    <form method="POST" action="./login">
      <input type="password" name="token" placeholder="粘贴目标机 Starlink 配对码" autocomplete="current-password" required />
      <button class="btn" type="submit">${offline ? "使用其他配对码" : "连接目标机"}</button>
    </form>
  </main>
  <script>
    const token = new URLSearchParams(location.hash.slice(1)).get("token");
    if (token) {
      history.replaceState(null, "", location.pathname);
      document.forms[0].elements.namedItem("token").value = token;
      document.forms[0].submit();
    }
  </script>
</body>
</html>`;
}

function readRequestBody(req, maxBytes = MAX_LOGIN_BODY_BYTES) {
  return new Promise((resolve, reject) => {
    let total = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      total += chunk.length;
      if (total > maxBytes) {
        reject(new Error("请求体过大"));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

function normalizeRequestedAssetPath(pathname, prefix) {
  let rel = pathname.startsWith(prefix) ? pathname.slice(prefix.length) : pathname;
  rel = rel.replace(/^\/+/, "");
  if (!rel || rel.endsWith("/")) rel += "index.html";
  return rel;
}

class AssetLruCache {
  constructor(maxBytes = DEFAULT_MAX_CACHE_BYTES) {
    this.maxBytes = maxBytes;
    this.totalBytes = 0;
    this.map = new Map();
  }

  get(key) {
    const entry = this.map.get(key);
    if (!entry) return null;
    this.map.delete(key);
    this.map.set(key, entry);
    return entry;
  }

  set(key, entry) {
    const size = entry.bytes.length;
    if (size > this.maxBytes) return;
    const prev = this.map.get(key);
    if (prev) {
      this.totalBytes -= prev.bytes.length;
      this.map.delete(key);
    }
    this.map.set(key, entry);
    this.totalBytes += size;
    while (this.totalBytes > this.maxBytes && this.map.size > 0) {
      const oldestKey = this.map.keys().next().value;
      const oldest = this.map.get(oldestKey);
      this.map.delete(oldestKey);
      if (oldest) this.totalBytes -= oldest.bytes.length;
    }
  }

  stats() {
    return { entries: this.map.size, bytes: this.totalBytes };
  }
}

/**
 * 纯中转参考服务端：不部署任何前端静态文件，前后端全部通过在线桌面端 Nova Host 透传。
 */
export function createStarlinkRelayServer(options = {}) {
  if (!options.hostToken) throw new Error("请为参考中转站配置 NOVA_STARLINK_TOKEN，仅接受可信主机");
  const mountPath = String(options.mountPath || "/starlink").replace(/\/+$/, "") || "/starlink";
  const cache = new AssetLruCache(Number(options.maxCacheBytes) || DEFAULT_MAX_CACHE_BYTES);
  const hosts = new Map(); // token -> HostSession
  // Local single-device fixture. Multi-device deployments require separate
  // browser origins and must use the routed relay.
  let deviceId = "";
  let currentCode = "";
  const sessions = new Map();
  const revoke = (id) => {
    const token = sessions.get(id);
    sessions.delete(id);
    for (const client of hosts.get(token)?.clients.values() || []) {
      if (client.session === id) client.ws.close(1000, "logout");
    }
  };
  const inflightAssets = new Map(); // `${version}:${assetPath}` -> Promise<Asset>
  const openSockets = new Set();
  let nextClientId = 1;
  let nextAssetReqId = 1;

  const requestHostWebAsset = (host, assetPath) => {
    const cacheKey = JSON.stringify([host.targetId, host.version, assetPath]);
    const cached = cache.get(cacheKey);
    if (cached) return Promise.resolve({ ...cached, fromCache: true });

    const existing = inflightAssets.get(cacheKey);
    if (existing) return existing;

    const reqId = `wa-${nextAssetReqId++}`;
    const promise = new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        host.pendingWebAssets.delete(reqId);
        reject(Object.assign(new Error("拉取目标机前端资源超时"), { status: 504 }));
      }, WEB_ASSET_TIMEOUT_MS);

      host.pendingWebAssets.set(reqId, { resolve, reject, timer });
      const sent = host.ws.send({ op: "web.asset", id: reqId, path: assetPath });
      if (!sent) {
        clearTimeout(timer);
        host.pendingWebAssets.delete(reqId);
        reject(Object.assign(new Error("目标机连接已中断"), { status: 503 }));
      }
    })
      .then((asset) => {
        cache.set(cacheKey, asset);
        return { ...asset, fromCache: false };
      })
      .finally(() => {
        inflightAssets.delete(cacheKey);
      });

    inflightAssets.set(cacheKey, promise);
    return promise;
  };

  const server = http.createServer(async (req, res) => {
    if (!req.url) {
      res.writeHead(400);
      res.end("Bad Request");
      return;
    }
    // 允许同源表单发送 Origin，跨站跳转不发送 Referer。
    res.setHeader("Referrer-Policy", "same-origin");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.setHeader("X-Frame-Options", "DENY");
    if (req.method === "POST" && !allowedOrigin(req)) {
      res.writeHead(403).end();
      return;
    }
    let parsedUrl;
    try { parsedUrl = new URL(req.url, "http://localhost"); }
    catch { res.writeHead(400).end(); return; }
    if (parsedUrl.searchParams.has("token")) {
      res.writeHead(401, { "Cache-Control": "no-store" }).end();
      return;
    }
    const pathname = parsedUrl.pathname;

    if (pathname === "/healthz") {
      const cacheStats = cache.stats();
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({
        ok: true,
        mode: "pure-relay",
        mountPath,
        hosts: hosts.size,
        cacheEntries: cacheStats.entries,
        cacheBytes: cacheStats.bytes,
      }));
      return;
    }

    if (pathname === "/") {
      res.writeHead(302, { Location: `${mountPath}/${parsedUrl.search}` });
      res.end();
      return;
    }

    if (pathname === mountPath) {
      const leaf = mountPath.split("/").filter(Boolean).pop() || "starlink";
      res.writeHead(302, { Location: `${leaf}/${parsedUrl.search}` });
      res.end();
      return;
    }

    if (!pathname.startsWith(`${mountPath}/`)) {
      res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("Not Found");
      return;
    }

    const secure = isSecureRequest(req);

    // 登出：撤销当前会话。
    if (pathname === `${mountPath}/logout` && req.method === "POST") {
      revoke(parseCookies(req.headers.cookie)[COOKIE_NAME]);
      res.writeHead(200, {
        "Content-Type": "application/json; charset=utf-8",
        "Set-Cookie": formatAuthCookie("", secure, true),
        "Cache-Control": "no-store",
      });
      res.end(JSON.stringify({ ok: true }));
      return;
    }

    // 表单/JSON 登录：校验 token 后写入 HttpOnly Cookie 并跳转回 /starlink/。
    if (pathname === `${mountPath}/login` && req.method === "POST") {
      try {
        const body = await readRequestBody(req);
        const contentType = String(req.headers["content-type"] || "").toLowerCase();
        let token = "";
        if (contentType.includes("application/json")) {
          const parsed = JSON.parse(body || "{}");
          token = typeof parsed.token === "string" ? parsed.token.trim() : "";
        } else {
          token = (new URLSearchParams(body).get("token") || "").trim();
        }
        if (!token) {
          res.writeHead(400, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
          res.end(renderLoginShell({ error: "请输入有效的 Starlink 配对码" }));
          return;
        }
        if (!hosts.has(token)) {
          res.writeHead(401, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
          res.end(renderLoginShell({ error: "配对码无效或目标机不在线" }));
          return;
        }
        revoke(parseCookies(req.headers.cookie)[COOKIE_NAME]);
        if (sessions.size >= 4096) { res.writeHead(503).end(); return; }
        const id = crypto.randomBytes(32).toString("hex");
        sessions.set(id, token);
        const cookie = formatAuthCookie(id, secure, false);
        if (String(req.headers.accept || "").includes("application/json")) {
          res.writeHead(200, {
            "Content-Type": "application/json; charset=utf-8",
            "Set-Cookie": cookie,
            "Cache-Control": "no-store",
          });
          res.end(JSON.stringify({ ok: true, online: hosts.has(token) }));
          return;
        }
        res.writeHead(303, {
          Location: "./",
          "Set-Cookie": cookie,
          "Cache-Control": "no-store",
        });
        res.end();
      } catch (err) {
        res.writeHead(400, { "Content-Type": "text/plain; charset=utf-8" });
        res.end(err instanceof Error ? err.message : "Bad Request");
      }
      return;
    }

    if (req.method !== "GET" && req.method !== "HEAD") {
      res.writeHead(405);
      res.end("Method Not Allowed");
      return;
    }

    const cookies = parseCookies(req.headers.cookie);
    const token = sessions.get(cookies[COOKIE_NAME]);
    const assetPath = normalizeRequestedAssetPath(pathname, `${mountPath}/`);
    const isEntryHtml = assetPath === "index.html";

    if (!token) {
      if (isEntryHtml) {
        res.writeHead(200, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
        res.end(req.method === "HEAD" ? undefined : renderLoginShell());
      } else {
        res.writeHead(401, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
        res.end("Unauthorized");
      }
      return;
    }

    const host = hosts.get(token);
    if (!host) {
      if (isEntryHtml) {
        res.writeHead(503, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" });
        res.end(req.method === "HEAD" ? undefined : renderLoginShell({ offline: true }));
      } else {
        res.writeHead(503, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
        res.end("Starlink host offline");
      }
      return;
    }

    try {
      const asset = await requestHostWebAsset(host, assetPath);
      const isHtml = asset.mime.toLowerCase().startsWith("text/html");
      if (isHtml) {
        const html = injectMetaTags(rewriteHtmlRootAssetPaths(asset.bytes.toString("utf8")), [
          `<meta name="nova-starlink-auth" content="cookie" />`,
        ]);
        const buf = Buffer.from(html, "utf8");
        res.writeHead(200, {
          "Content-Type": asset.mime,
          "Content-Length": String(buf.length),
          "Cache-Control": "no-store",
          "X-Starlink-Host-Version": host.version,
          "X-Starlink-Cache": asset.fromCache ? "HIT" : "MISS",
        });
        res.end(req.method === "HEAD" ? undefined : buf);
        return;
      }

      res.writeHead(200, {
        "Content-Type": asset.mime,
        "Content-Length": String(asset.bytes.length),
        "Cache-Control": asset.immutable ? "public, max-age=31536000, immutable" : "no-cache",
        "X-Starlink-Host-Version": host.version,
        "X-Starlink-Cache": asset.fromCache ? "HIT" : "MISS",
      });
      res.end(req.method === "HEAD" ? undefined : asset.bytes);
    } catch (err) {
      const status = Number(err?.status) || 502;
      res.writeHead(status, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
      res.end(err instanceof Error ? err.message : "Failed to relay frontend asset");
    }
  });

  server.on("upgrade", (req, socket, head) => {
    openSockets.add(socket);
    socket.on("close", () => openSockets.delete(socket));

    if (!allowedOrigin(req)) {
      socket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    let parsedReq;
    try { parsedReq = new URL(req.url || "/", "http://localhost"); }
    catch { socket.destroy(); return; }
    const wsKey = String(req.headers["sec-websocket-key"] || "");

    // 1) 桌面端 Host 接入：/v2/starlink/host
    if (parsedReq.pathname === "/v2/starlink/host") {
      const owner = extractBearerToken(req.headers.authorization);
      const token = String(req.headers["x-starlink-pairing"] || "");
      if (!/^sl1_[0-9a-f]{32}$/.test(token) || token === owner || owner !== options.hostToken || req.headers.origin) {
        rejectWsUpgradeWithClose(socket, wsKey, 401, "缺少 Host Token");
        return;
      }
      const device = String(req.headers["x-relay-device"] || "");
      if (!device || (deviceId && deviceId !== device)) {
        rejectWsUpgradeWithClose(socket, wsKey, 403, "本地参考服务仅支持一台设备");
        return;
      }
      deviceId = device;
      if (currentCode !== token) {
        sessions.clear();
        currentCode = token;
      }
      const rawName = String(req.headers["x-relay-name-encoded"] || "");
      let hostName = "Nova Host";
      if (rawName) {
        try { hostName = decodeURIComponent(rawName); } catch { hostName = rawName; }
      }
      const version = String(req.headers["x-relay-version"] || "dev").trim() || "dev";

      // 同 token 新 Host 上线时平滑替换旧连接。
      const prev = hosts.values().next().value;
      if (prev) hosts.delete(prev.token);
      if (prev) {
        for (const [, pending] of prev.pendingWebAssets) {
          clearTimeout(pending.timer);
          pending.reject(Object.assign(new Error("目标机重连中"), { status: 503 }));
        }
        prev.pendingWebAssets.clear();
        for (const [, client] of prev.clients) {
          client.ws.close(4503, "目标机已重连，请重新连接");
        }
        prev.clients.clear();
        prev.ws.close(1000, "replaced");
      }

      acceptWsUpgrade(socket, wsKey);
      const host = {
        token,
        targetId: sha256Hex16(token),
        name: hostName,
        version,
        clients: new Map(),
        pendingWebAssets: new Map(),
        ws: null,
      };
      host.ws = attachWsStream(socket, head, {
        onFrame(frame) {
          if (frame.op === "web.asset.res") {
            const reqId = String(frame.id ?? "");
            const pending = host.pendingWebAssets.get(reqId);
            if (!pending) return;
            clearTimeout(pending.timer);
            host.pendingWebAssets.delete(reqId);
            if (frame.ok === true && typeof frame.dataBase64 === "string") {
              pending.resolve({
                mime: typeof frame.mime === "string" && frame.mime ? frame.mime : "application/octet-stream",
                immutable: frame.immutable === true,
                bytes: Buffer.from(frame.dataBase64, "base64"),
              });
            } else {
              pending.reject(Object.assign(
                new Error(typeof frame.error === "string" ? frame.error : "前端资源不存在"),
                { status: Number(frame.status) || 404 },
              ));
            }
            return;
          }
          const clientId = typeof frame.clientId === "string" ? frame.clientId : "";
          if (!clientId) return;
          const client = host.clients.get(clientId);
          if (!client) return;
          const forwarded = { ...frame };
          delete forwarded.clientId;
          client.ws.send(forwarded);
        },
        onClose() {
          if (hosts.get(token) === host) {
            hosts.delete(token);
          }
          for (const [, pending] of host.pendingWebAssets) {
            clearTimeout(pending.timer);
            pending.reject(Object.assign(new Error("目标机已断开连接"), { status: 503 }));
          }
          host.pendingWebAssets.clear();
          for (const [, client] of host.clients) {
            client.ws.close(4503, "目标机已断开连接");
          }
          host.clients.clear();
        },
      });
      hosts.set(token, host);
      host.ws.send({ op: "host.ready", name: host.name, pairing: true });
      return;
    }

    // 2) 浏览器 / 桌面 Client 接入：/v2/starlink/client（Bearer 或 HttpOnly Cookie）
    if (parsedReq.pathname.endsWith("/v2/starlink/client")) {
      const cookies = parseCookies(req.headers.cookie);
      const session = cookies[COOKIE_NAME];
      const token = extractBearerToken(req.headers.authorization) || sessions.get(session);
      if (!token) {
        rejectWsUpgradeWithClose(socket, wsKey, 401, "目标机 token 无效或未授权");
        return;
      }
      const host = hosts.get(token);
      if (!host) {
        rejectWsUpgradeWithClose(socket, wsKey, 503, "目标机不在线或未开启 Starlink");
        return;
      }

      acceptWsUpgrade(socket, wsKey);
      const clientId = `c-${nextClientId++}`;
      const client = {
        id: clientId,
        session,
        ws: null,
      };
      client.ws = attachWsStream(socket, head, {
        onFrame(frame) {
          if (["invoke", "subscribe", "unsubscribe", "asset", "emit"].includes(frame.op)) {
            host.ws.send({ ...frame, clientId });
          }
        },
        onClose() {
          if (host.clients.delete(clientId)) {
            host.ws.send({ op: "client.close", clientId });
          }
        },
      });
      host.clients.set(clientId, client);
      host.ws.send({ op: "client.open", clientId, caps: (parsedReq.searchParams.get("caps") || "").split(",").filter(c => c === "batch") });
      client.ws.send({
        op: "ready",
        hostName: host.name,
        hostVersion: host.version,
        targetId: host.targetId,
      });
      return;
    }

    socket.end("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
  });

  server.on("close", () => {
    for (const s of openSockets) s.destroy();
    openSockets.clear();
  });

  return server;
}

// ---------------------------------------------------------------- 本地静态 + 上游桥接代理模式（兼容旧中转站局域网测试）

function normalizeUpstreamUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed) return null;
  const withScheme = /^[a-z]+:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
  try {
    const parsed = new URL(withScheme);
    if (!["http:", "https:", "ws:", "wss:"].includes(parsed.protocol)) return null;
    if (parsed.username || parsed.password || parsed.search || parsed.hash) return null;
    return parsed;
  } catch {
    return null;
  }
}

export function createStarlinkWebServer(options = {}) {
  const distDir = path.resolve(
    options.distDir || fileURLToPath(new URL("../dist", import.meta.url)),
  );
  const configured = String(options.upstream || process.env.NOVA_RELAY_SERVER || "").trim();
  const upstream = normalizeUpstreamUrl(configured);
  if (configured && !upstream) throw new Error("上游地址无效，请勿在地址中包含凭据或查询参数");
  const defaultUpstream = upstream?.href.replace(/^ws/, "http").replace(/\/+$/, "") || "";

  const server = http.createServer((req, res) => {
    if (!req.url) {
      res.writeHead(400);
      res.end("Bad Request");
      return;
    }
    res.setHeader("Referrer-Policy", "no-referrer");
    res.setHeader("X-Content-Type-Options", "nosniff");
    res.setHeader("X-Frame-Options", "DENY");
    if (req.method === "POST" && !allowedOrigin(req)) {
      res.writeHead(403).end();
      return;
    }
    let parsedUrl;
    try { parsedUrl = new URL(req.url, "http://localhost"); }
    catch { res.writeHead(400).end(); return; }
    if (parsedUrl.pathname === "/healthz") {
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ ok: true, mode: "proxy", proxy: true, defaultUpstream }));
      return;
    }

    let relPath;
    try { relPath = decodeURIComponent(parsedUrl.pathname).replace(/^\/+/, ""); }
    catch { res.writeHead(400).end(); return; }
    if (!relPath || relPath.endsWith("/")) relPath += "index.html";
    let filePath = path.resolve(distDir, relPath);
    if (filePath !== distDir && !filePath.startsWith(distDir + path.sep)) {
      res.writeHead(403);
      res.end("Forbidden");
      return;
    }
    if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
      filePath = path.join(distDir, "index.html");
    }
    if (!fs.existsSync(filePath)) {
      res.writeHead(503, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("未找到 dist/ 构建产物，请先执行 npm run build。");
      return;
    }

    const ext = path.extname(filePath).toLowerCase();
    const contentType = MIME_TYPES[ext] || "application/octet-stream";
    if (ext === ".html") {
      const html = injectMetaTags(fs.readFileSync(filePath, "utf8"), [
        `<meta name="nova-starlink-proxy" content="1" />`,
        defaultUpstream ? `<meta name="nova-starlink-server" content="${escapeHtml(defaultUpstream)}" />` : "",
      ]);
      res.writeHead(200, { "Content-Type": contentType, "Cache-Control": "no-store" });
      res.end(html);
      return;
    }

    const headers = { "Content-Type": contentType };
    headers["Cache-Control"] = filePath.includes(`${path.sep}assets${path.sep}`)
      ? "public, max-age=31536000, immutable"
      : "no-cache";
    res.writeHead(200, headers);
    fs.createReadStream(filePath).pipe(res);
  });

  server.on("upgrade", (req, clientSocket, head) => {
    if (!allowedOrigin(req)) {
      clientSocket.end("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    let parsedReq;
    try { parsedReq = new URL(req.url || "/", "http://localhost"); }
    catch { clientSocket.destroy(); return; }
    if (!parsedReq.pathname.endsWith("/v2/starlink/client")) {
      clientSocket.end("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    const wsKey = String(req.headers["sec-websocket-key"] || "");
    const token = extractBearerToken(req.headers.authorization);
    const serverParam = (parsedReq.searchParams.get("server") || "").trim();
    const version = (parsedReq.searchParams.get("version") || "").trim();
    const upstreamUrl = normalizeUpstreamUrl(defaultUpstream);
    if ((serverParam && normalizeUpstreamUrl(serverParam)?.href !== upstreamUrl?.href)
        || /[\r\n\0]/.test(token + version)) {
      rejectWsUpgradeWithClose(clientSocket, wsKey, 400, "不允许切换上游或使用非法请求头");
      return;
    }

    if (!token) {
      rejectWsUpgradeWithClose(clientSocket, wsKey, 401, "缺少目标机 Starlink 配对码");
      return;
    }
    if (!upstreamUrl) {
      rejectWsUpgradeWithClose(clientSocket, wsKey, 400, "无效的中转站地址");
      return;
    }

    const isTls = upstreamUrl.protocol === "https:" || upstreamUrl.protocol === "wss:";
    const port = Number(upstreamUrl.port) || (isTls ? 443 : 80);
    const host = upstreamUrl.hostname;
    const basePath = upstreamUrl.pathname.replace(/\/+$/, "");
    const targetPath = `${basePath}/v2/starlink/client`;

    const upstreamSocket = isTls
      ? tls.connect({ host, port, servername: host, rejectUnauthorized: options.rejectUnauthorized !== false })
      : net.connect({ host, port });

    let handshakeComplete = false;
    let headerBuf = Buffer.alloc(0);

    const timer = setTimeout(() => {
      if (handshakeComplete) return;
      upstreamSocket.destroy();
      rejectWsUpgradeWithClose(clientSocket, wsKey, 504, "连接上游中转站超时");
    }, UPSTREAM_TIMEOUT_MS);

    const cleanup = () => clearTimeout(timer);

    upstreamSocket.on("connect", () => {
      const lines = [
        `GET ${targetPath} HTTP/1.1`,
        `Host: ${upstreamUrl.host}`,
        `Upgrade: websocket`,
        `Connection: Upgrade`,
        `Sec-WebSocket-Key: ${wsKey}`,
        `Sec-WebSocket-Version: 13`,
        `Authorization: Bearer ${token}`,
      ];
      if (version) lines.push(`X-Relay-Version: ${version}`);
      lines.push("", "");
      upstreamSocket.write(lines.join("\r\n"));
    });

    const onUpstreamData = (chunk) => {
      headerBuf = Buffer.concat([headerBuf, chunk]);
      const marker = headerBuf.indexOf("\r\n\r\n");
      if (marker < 0) {
        if (headerBuf.length > 16384) {
          cleanup();
          upstreamSocket.destroy();
          rejectWsUpgradeWithClose(clientSocket, wsKey, 502, "上游中转站握手响应异常");
        }
        return;
      }
      cleanup();
      upstreamSocket.off("data", onUpstreamData);

      const headerPart = headerBuf.subarray(0, marker + 4);
      const trailing = headerBuf.subarray(marker + 4);
      const statusLine = headerPart.toString("latin1").split("\r\n")[0] || "";
      const match = /^HTTP\/\d\.\d\s+(\d{3})/.exec(statusLine);
      const statusCode = match ? Number(match[1]) : 502;

      if (statusCode !== 101) {
        upstreamSocket.destroy();
        rejectWsUpgradeWithClose(clientSocket, wsKey, statusCode);
        return;
      }

      handshakeComplete = true;
      clientSocket.write(headerPart);
      if (trailing.length > 0) clientSocket.write(trailing);
      if (head && head.length > 0) upstreamSocket.write(head);

      upstreamSocket.pipe(clientSocket);
      clientSocket.pipe(upstreamSocket);
    };

    upstreamSocket.on("data", onUpstreamData);

    upstreamSocket.on("error", (error) => {
      cleanup();
      if (!handshakeComplete) {
        rejectWsUpgradeWithClose(clientSocket, wsKey, 502, `连接中转站失败：${error.message}`);
      } else {
        clientSocket.destroy();
      }
    });

    clientSocket.on("error", () => {
      cleanup();
      upstreamSocket.destroy();
    });

    clientSocket.on("close", () => {
      cleanup();
      upstreamSocket.destroy();
    });

    upstreamSocket.on("close", () => {
      cleanup();
      clientSocket.end();
    });
  });

  return server;
}

function parseCliArgs(argv) {
  const args = {
    host: "127.0.0.1",
    port: Number(process.env.PORT || 8321),
    upstream: process.env.NOVA_RELAY_SERVER || "",
    distDir: "",
    mountPath: "/starlink",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--port" && argv[i + 1]) args.port = Number(argv[++i]);
    else if (arg === "--host" && argv[i + 1]) args.host = argv[++i];
    else if (arg === "--upstream" && argv[i + 1]) args.upstream = argv[++i];
    else if (arg === "--dir" && argv[i + 1]) args.distDir = argv[++i];
    else if (arg === "--mount" && argv[i + 1]) args.mountPath = argv[++i];
  }
  return args;
}

function listLanUrls(port, suffix = "/") {
  const urls = [`http://127.0.0.1:${port}${suffix}`];
  for (const entries of Object.values(os.networkInterfaces())) {
    if (!entries) continue;
    for (const item of entries) {
      if (item.family === "IPv4" && !item.internal) {
        urls.push(`http://${item.address}:${port}${suffix}`);
      }
    }
  }
  return urls;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const opts = parseCliArgs(process.argv.slice(2));
  const useProxy = Boolean(opts.upstream);
  const server = useProxy
    ? createStarlinkWebServer({ distDir: opts.distDir || undefined, upstream: opts.upstream })
    : createStarlinkRelayServer({ mountPath: opts.mountPath, hostToken: process.env.NOVA_STARLINK_TOKEN });
  server.listen(opts.port, opts.host, () => {
    if (useProxy) {
      console.log(`[Nova Starlink Web] 桥接代理模式已启动（固定上游）：`);
      for (const url of listLanUrls(opts.port, "/")) console.log(`  - ${url}`);
    } else {
      console.log(`[Nova Starlink Relay] 纯中转参考服务已启动（零前端部署，桌面端接入 /v2/starlink/host）：`);
      for (const url of listLanUrls(opts.port, `${opts.mountPath}/`)) console.log(`  - ${url}`);
    }
  });
}
