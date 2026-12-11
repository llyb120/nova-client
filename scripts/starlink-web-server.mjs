#!/usr/bin/env node
/**
 * Nova Starlink Web 托管 + WebSocket 鉴权桥接服务（零第三方依赖）。
 *
 * 作用：
 *   1. 静态托管 `dist-web/`（手机 PWA 前端），自动向 `index.html` 注入代理标记；
 *   2. 接管浏览器发来的 `GET /v2/starlink/client?token=...&server=...` WebSocket 升级，
 *      转换为 `Authorization: Bearer <token>` 请求头后透传至任意中转站（HTTP/HTTPS 皆可），
 *      即使现有中转站尚未升级浏览器 query 鉴权，也能立刻用手机直连桌面 Starlink。
 *
 * 用法：
 *   node scripts/starlink-web-server.mjs --port 8321 --upstream https://relay.example.com
 */
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import tls from "node:tls";
import { fileURLToPath } from "node:url";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const UPSTREAM_TIMEOUT_MS = 15_000;

const MIME_TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".webmanifest": "application/manifest+json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
};

function deriveAcceptKey(wsKey) {
  return crypto.createHash("sha1").update(wsKey + WS_GUID).digest("base64");
}

function buildWsCloseFrame(code, reason) {
  const reasonBytes = Buffer.from(reason || "", "utf8").subarray(0, 120);
  const payload = Buffer.alloc(2 + reasonBytes.length);
  payload.writeUInt16BE(code, 0);
  reasonBytes.copy(payload, 2);
  // 服务端发给客户端的帧不加掩码；payload <= 122 字节固定 2 字节帧头。
  const header = Buffer.from([0x88, payload.length]);
  return Buffer.concat([header, payload]);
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

function normalizeUpstreamUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed) return null;
  const withScheme = /^[a-z]+:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
  try {
    const parsed = new URL(withScheme);
    if (!["http:", "https:", "ws:", "wss:"].includes(parsed.protocol)) return null;
    return parsed;
  } catch {
    return null;
  }
}

function escapeHtmlAttr(value) {
  return String(value)
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

function injectProxyMeta(html, defaultUpstream) {
  const tags = [
    `<meta name="nova-starlink-proxy" content="1" />`,
    defaultUpstream
      ? `<meta name="nova-starlink-server" content="${escapeHtmlAttr(defaultUpstream)}" />`
      : "",
  ]
    .filter(Boolean)
    .join("\n    ");
  if (html.includes("</head>")) {
    return html.replace("</head>", `    ${tags}\n  </head>`);
  }
  return `${tags}\n${html}`;
}

export function createStarlinkWebServer(options = {}) {
  const distDir = path.resolve(
    options.distDir || fileURLToPath(new URL("../dist-web", import.meta.url)),
  );
  const defaultUpstream = String(options.upstream || process.env.NOVA_RELAY_SERVER || "").trim().replace(/\/+$/, "");

  const server = http.createServer((req, res) => {
    if (!req.url) {
      res.writeHead(400);
      res.end("Bad Request");
      return;
    }
    const parsedUrl = new URL(req.url, `http://${req.headers.host || "localhost"}`);
    if (parsedUrl.pathname === "/healthz") {
      res.writeHead(200, { "Content-Type": "application/json; charset=utf-8" });
      res.end(JSON.stringify({ ok: true, proxy: true, defaultUpstream }));
      return;
    }

    let relPath = decodeURIComponent(parsedUrl.pathname).replace(/^\/+/, "");
    if (!relPath || relPath.endsWith("/")) relPath += "index.html";
    let filePath = path.resolve(distDir, relPath);
    if (!filePath.startsWith(distDir)) {
      res.writeHead(403);
      res.end("Forbidden");
      return;
    }
    if (!fs.existsSync(filePath) || fs.statSync(filePath).isDirectory()) {
      filePath = path.join(distDir, "index.html");
    }
    if (!fs.existsSync(filePath)) {
      res.writeHead(503, { "Content-Type": "text/plain; charset=utf-8" });
      res.end("未找到 dist-web/index.html，请先执行 npm run build:web。");
      return;
    }

    const ext = path.extname(filePath).toLowerCase();
    const contentType = MIME_TYPES[ext] || "application/octet-stream";
    if (ext === ".html") {
      const html = injectProxyMeta(fs.readFileSync(filePath, "utf8"), defaultUpstream);
      res.writeHead(200, {
        "Content-Type": contentType,
        "Cache-Control": "no-store",
      });
      res.end(html);
      return;
    }

    const headers = { "Content-Type": contentType };
    if (filePath.includes(`${path.sep}assets${path.sep}`)) {
      headers["Cache-Control"] = "public, max-age=31536000, immutable";
    } else {
      headers["Cache-Control"] = "no-cache";
    }
    res.writeHead(200, headers);
    fs.createReadStream(filePath).pipe(res);
  });

  server.on("upgrade", (req, clientSocket, head) => {
    const parsedReq = new URL(req.url || "/", `http://${req.headers.host || "localhost"}`);
    if (!parsedReq.pathname.endsWith("/v2/starlink/client")) {
      clientSocket.end("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    const wsKey = String(req.headers["sec-websocket-key"] || "");
    const token = (parsedReq.searchParams.get("token") || "").trim();
    const serverParam = (parsedReq.searchParams.get("server") || "").trim();
    const version = (parsedReq.searchParams.get("version") || "").trim();
    const upstreamUrl = normalizeUpstreamUrl(serverParam || defaultUpstream);

    if (!token) {
      rejectWsUpgradeWithClose(clientSocket, wsKey, 401, "缺少目标机团队 Token");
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

    const cleanup = () => {
      clearTimeout(timer);
    };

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
      if (handshakeComplete) clientSocket.end();
    });
  });

  return server;
}

function parseCliArgs(argv) {
  const out = {
    host: "0.0.0.0",
    port: Number(process.env.PORT || 8321),
    upstream: process.env.NOVA_RELAY_SERVER || "",
    distDir: "",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--port" && argv[i + 1]) out.port = Number(argv[++i]);
    else if (arg === "--host" && argv[i + 1]) out.host = argv[++i];
    else if (arg === "--upstream" && argv[i + 1]) out.upstream = argv[++i];
    else if (arg === "--dir" && argv[i + 1]) out.distDir = argv[++i];
  }
  return out;
}

function localLanAddresses() {
  const result = [];
  const nets = os.networkInterfaces();
  for (const entries of Object.values(nets)) {
    for (const entry of entries || []) {
      if (entry.family === "IPv4" && !entry.internal) result.push(entry.address);
    }
  }
  return result;
}

if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url))) {
  const opts = parseCliArgs(process.argv.slice(2));
  const server = createStarlinkWebServer(opts);
  server.listen(opts.port, opts.host, () => {
    console.log(`[Nova Starlink Web] 已启动：`);
    console.log(`  本机访问：http://127.0.0.1:${opts.port}/`);
    for (const ip of localLanAddresses()) {
      console.log(`  手机同局域网访问：http://${ip}:${opts.port}/`);
    }
    if (opts.upstream) {
      console.log(`  默认上游中转站：${opts.upstream}`);
    } else {
      console.log(`  提示：可在页面中填写任意中转站地址，或启动时传 --upstream https://your-relay`);
    }
  });
}
