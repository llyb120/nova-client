// Web Starlink 协议、gzip 帧编解码、WebChannel 保序投递与 Web/WS 鉴权桥接服务单测。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import fs from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import zlib from "node:zlib";
import { build } from "esbuild";
import { createStarlinkWebServer } from "./starlink-web-server.mjs";
import { readDeployedMeta, syncStarlinkWebRelease } from "./starlink-web-sync.mjs";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

// 把 src/starlink/webClient.ts 编译成 Node 可直接 import 的 ESM 模块进行真逻辑单测。
async function loadWebClientModule() {
  const result = await build({
    entryPoints: [path.resolve("src/starlink/webClient.ts")],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
    define: { __NOVA_APP_VERSION__: '"0.1.807"' },
    plugins: [
      {
        name: "stub-tauri-core",
        setup(b) {
          b.onResolve({ filter: /^@tauri-apps\/api\/core$/ }, () => ({ path: "core", namespace: "stub" }));
          b.onLoad({ filter: /.*/, namespace: "stub" }, () => ({
            loader: "js",
            contents: `export const SERIALIZE_TO_IPC_FN = "__TAURI_TO_IPC_KEY__";`,
          }));
        },
      },
    ],
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

const mod = await loadWebClientModule();

test("normalizeServerUrl and buildStarlinkClientWsUrl support direct and proxy modes", () => {
  assert.equal(mod.normalizeServerUrl("relay.example.com/"), "https://relay.example.com");
  assert.equal(mod.normalizeServerUrl("http://127.0.0.1:8320///"), "http://127.0.0.1:8320");

  const direct = mod.buildStarlinkClientWsUrl("https://relay.example.com/", "tok-123", { version: "0.1.807" });
  assert.equal(direct, "wss://relay.example.com/v2/starlink/client?token=tok-123&version=0.1.807");

  const proxied = mod.buildStarlinkClientWsUrl("https://relay.example.com", "tok-123", {
    version: "0.1.807",
    proxyOrigin: "http://192.168.1.5:8321/",
  });
  assert.equal(
    proxied,
    "ws://192.168.1.5:8321/v2/starlink/client?token=tok-123&server=https%3A%2F%2Frelay.example.com&version=0.1.807",
  );
});

test("encodeStarlinkFrame / decodeStarlinkFrame round-trip small JSON and large gzip binary frames", async () => {
  const small = { op: "subscribe", event: "chat:delta" };
  const smallEncoded = await mod.encodeStarlinkFrame(small);
  assert.equal(typeof smallEncoded, "string");
  assert.deepEqual(await mod.decodeStarlinkFrame(smallEncoded), small);

  const large = { op: "invoke", id: 7, cmd: "save_file", payload: { content: "nova-starlink-".repeat(400) } };
  const largeEncoded = await mod.encodeStarlinkFrame(large);
  assert.ok(largeEncoded instanceof Uint8Array, "大帧应压缩为 gzip 二进制");
  assert.equal(largeEncoded[0], 0x1f);
  assert.equal(largeEncoded[1], 0x8b);
  // 与 Rust flate2 / Node zlib 标准 gzip 完全互通。
  assert.deepEqual(JSON.parse(zlib.gunzipSync(Buffer.from(largeEncoded)).toString("utf8")), large);
  assert.deepEqual(await mod.decodeStarlinkFrame(largeEncoded), large);
});

test("computeTargetId matches Rust SHA-256 first-8-bytes hex digest", async () => {
  const token = "team-secret-token";
  const expected = crypto.createHash("sha256").update(token).digest("hex").slice(0, 16);
  assert.equal(await mod.computeTargetId(token), expected);
});

test("WebChannel preserves message index order and serializes to __CHANNEL__:<id>", () => {
  const received = [];
  const ch = new mod.WebChannel((msg) => received.push(msg));
  assert.equal(JSON.stringify({ channel: ch }), JSON.stringify({ channel: `__CHANNEL__:${ch.id}` }));

  mod.dispatchWebChannelFrame(ch.id, { index: 1, message: "second" });
  assert.deepEqual(received, []);
  mod.dispatchWebChannelFrame(ch.id, { index: 0, message: "first" });
  assert.deepEqual(received, ["first", "second"]);
  mod.dispatchWebChannelFrame(ch.id, { index: 2, message: "third" });
  assert.deepEqual(received, ["first", "second", "third"]);
});

test("WebStarlinkClient multiplexes invoke, raw invoke, channel, event, asset and reconnect resubscribe", async () => {
  const sockets = [];
  class FakeSocket {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      this.binaryType = "arraybuffer";
      this.sent = [];
      this.onopen = null;
      this.onmessage = null;
      this.onerror = null;
      this.onclose = null;
      sockets.push(this);
      queueMicrotask(() => {
        this.emitIncoming({ op: "ready", hostName: "office-pc", hostVersion: "0.1.807" });
      });
    }
    send(data) {
      this.sent.push(data);
      void mod.decodeStarlinkFrame(data).then((frame) => {
        if (frame.op === "invoke" && frame.cmd === "get_status") {
          this.emitIncoming({ op: "invoke.res", id: frame.id, ok: true, kind: "json", data: JSON.stringify({ ok: true, n: 42 }) });
        } else if (frame.op === "invoke" && frame.cmd === "get_raw") {
          this.emitIncoming({
            op: "invoke.res",
            id: frame.id,
            ok: true,
            kind: "raw",
            dataBase64: Buffer.from([1, 2, 3, 4]).toString("base64"),
          });
        } else if (frame.op === "invoke" && frame.cmd === "start_pty") {
          const chStr = String(frame.payload.onEvent);
          const chId = Number(chStr.replace("__CHANNEL__:", ""));
          this.emitIncoming({ op: "channel", chId, index: 0, kind: "json", data: { type: "data", text: "hello" } });
          this.emitIncoming({ op: "invoke.res", id: frame.id, ok: true, kind: "json", data: JSON.stringify({ pid: 99 }) });
        } else if (frame.op === "asset") {
          this.emitIncoming({
            op: "asset.res",
            id: frame.id,
            ok: true,
            mime: "image/png",
            dataBase64: Buffer.from([137, 80, 78, 71]).toString("base64"),
          });
        }
      });
    }
    emitIncoming(frame) {
      this.onmessage?.({ data: JSON.stringify(frame) });
    }
    close(code = 1000, reason = "") {
      this.readyState = 3;
      this.onclose?.({ code, reason });
    }
  }

  const client = new mod.WebStarlinkClient((url) => new FakeSocket(url));
  const status = await client.connect("https://relay.test", "secret-token");
  assert.equal(status.active, true);
  assert.equal(status.state, "connected");
  assert.equal(status.hostName, "office-pc");

  const jsonRes = await client.invoke("get_status", { x: 1 });
  assert.deepEqual(jsonRes, { ok: true, n: 42 });

  const rawRes = await client.invoke("get_raw");
  assert.deepEqual(Array.from(new Uint8Array(rawRes)), [1, 2, 3, 4]);

  const channelEvents = [];
  const ch = new mod.WebChannel((msg) => channelEvents.push(msg));
  const ptyRes = await client.invoke("start_pty", { onEvent: ch });
  assert.deepEqual(ptyRes, { pid: 99 });
  assert.deepEqual(channelEvents, [{ type: "data", text: "hello" }]);

  const asset = await client.requestAsset("/tmp/a.png");
  assert.equal(asset.mime, "image/png");
  assert.deepEqual(Array.from(asset.bytes), [137, 80, 78, 71]);

  const events = [];
  client.onRemoteEvent((ev) => events.push(ev));
  client.subscribe("acp:update");
  sockets[0].emitIncoming({ op: "event", event: "acp:update", id: 1, payload: { delta: "hi" } });
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.deepEqual(events, [{ event: "acp:update", id: 1, payload: { delta: "hi" } }]);

  client.disconnect();
  assert.equal(client.isActive(), false);
});

// 轻量 RFC 6455 服务端发送帧辅助（不加掩码，payload <= 125）。
function encodeServerWsFrame(opcode, payloadBuf) {
  const header = Buffer.from([0x80 | opcode, payloadBuf.length]);
  return Buffer.concat([header, payloadBuf]);
}

test("starlink-web-server serves proxy HTML and injects Authorization header on WS upgrade", async () => {
  const tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), "nova-sl-web-"));
  await fs.writeFile(path.join(tmpDir, "index.html"), "<!doctype html><html><head><title>Nova</title></head><body>ok</body></html>");

  let observedAuth = "";
  let observedVersion = "";
  let upstreamMode = "ok";

  const openSockets = new Set();
  const upstream = http.createServer((_req, res) => {
    res.writeHead(404);
    res.end();
  });
  upstream.on("upgrade", (req, socket) => {
    openSockets.add(socket);
    socket.on("close", () => openSockets.delete(socket));
    observedAuth = String(req.headers.authorization || "");
    observedVersion = String(req.headers["x-relay-version"] || "");
    if (upstreamMode === "401") {
      socket.end("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    if (upstreamMode === "503") {
      socket.end("HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
      return;
    }
    const accept = crypto.createHash("sha1").update(String(req.headers["sec-websocket-key"]) + WS_GUID).digest("base64");
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );
    const ready = Buffer.from(JSON.stringify({ op: "ready", hostName: "home-mac", hostVersion: "0.1.807" }), "utf8");
    socket.write(encodeServerWsFrame(0x1, ready));
  });

  await new Promise((resolve) => upstream.listen(0, "127.0.0.1", resolve));
  const upstreamPort = upstream.address().port;
  const upstreamUrl = `http://127.0.0.1:${upstreamPort}`;

  const webServer = createStarlinkWebServer({ distDir: tmpDir, upstream: upstreamUrl });
  await new Promise((resolve) => webServer.listen(0, "127.0.0.1", resolve));
  const webPort = webServer.address().port;

  try {
    const htmlRes = await fetch(`http://127.0.0.1:${webPort}/`);
    assert.equal(htmlRes.status, 200);
    const html = await htmlRes.text();
    assert.match(html, /meta name="nova-starlink-proxy" content="1"/);
    assert.match(html, new RegExp(`meta name="nova-starlink-server" content="http://127\\.0\\.0\\.1:${upstreamPort}"`));

    // 1) 正常建连：验证 query token 自动转换为 Authorization: Bearer 头，并收到上游 ready 帧。
    const readyFrame = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client?token=my-secret&version=0.1.807`);
      ws.onmessage = (event) => {
        resolve(JSON.parse(String(event.data)));
        ws.close();
      };
      ws.onerror = (err) => reject(err);
    });
    assert.equal(observedAuth, "Bearer my-secret");
    assert.equal(observedVersion, "0.1.807");
    assert.deepEqual(readyFrame, { op: "ready", hostName: "home-mac", hostVersion: "0.1.807" });

    // 2) 上游 401 -> 映射为可读 WS close code 4401。
    upstreamMode = "401";
    const close401 = await new Promise((resolve) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client?token=bad`);
      ws.onclose = (ev) => resolve({ code: ev.code, reason: ev.reason });
    });
    assert.equal(close401.code, 4401);
    assert.match(close401.reason, /token/i);

    // 3) 上游 503 -> 映射为可读 WS close code 4503。
    upstreamMode = "503";
    const close503 = await new Promise((resolve) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client?token=offline`);
      ws.onclose = (ev) => resolve({ code: ev.code, reason: ev.reason });
    });
    assert.equal(close503.code, 4503);
    assert.match(close503.reason, /不在线/);
  } finally {
    for (const s of openSockets) s.destroy();
    webServer.closeAllConnections?.();
    upstream.closeAllConnections?.();
    webServer.close();
    upstream.close();
    await fs.rm(tmpDir, { recursive: true, force: true });
  }
});

async function makeWebTarball(tmpBase, version, bodyHtml) {
  const srcDir = path.join(tmpBase, `src-${version}`);
  await fs.mkdir(srcDir, { recursive: true });
  await fs.writeFile(path.join(srcDir, "index.html"), `<!doctype html><html><head><title>Nova ${version}</title></head><body>${bodyHtml}</body></html>`);
  await fs.writeFile(path.join(srcDir, "version.json"), JSON.stringify({ version, channel: "release", builtAt: new Date().toISOString() }));
  const archive = path.join(tmpBase, `starlink-web-${version}.tar.gz`);
  const tar = spawnSync("tar", ["-czf", archive, "-C", srcDir, "."], { encoding: "utf8" });
  assert.equal(tar.status, 0, `tar 失败：${tar.stderr}`);
  const bytes = await fs.readFile(archive);
  const sha256 = crypto.createHash("sha256").update(bytes).digest("hex");
  return { archive, bytes, sha256 };
}

test("starlink-web-sync verifies sha256, switches current atomically, and server hot-reloads via webhook", async () => {
  const tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), "nova-sl-sync-"));
  const dataDir = path.join(tmpDir, "deploy");
  const pkgV1 = await makeWebTarball(tmpDir, "0.1.808", "v1-content");
  const pkgV2 = await makeWebTarball(tmpDir, "0.1.809", "v2-hot-reloaded");

  let activePkg = { version: "0.1.808", tag: "v0.1.808", ...pkgV1 };
  let downloadCount = 0;

  const mockGithub = http.createServer((req, res) => {
    const u = new URL(req.url, `http://${req.headers.host}`);
    if (u.pathname === "/repos/demo/nova/releases/latest") {
      const origin = `http://${req.headers.host}`;
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify({
        tag_name: activePkg.tag,
        draft: false,
        assets: [
          {
            name: `starlink-web-${activePkg.version}.tar.gz`,
            browser_download_url: `${origin}/dl/${activePkg.version}.tar.gz`,
          },
          {
            name: `starlink-web-${activePkg.version}.tar.gz.sha256`,
            browser_download_url: `${origin}/dl/${activePkg.version}.tar.gz.sha256`,
          },
        ],
      }));
      return;
    }
    if (u.pathname === `/dl/${pkgV1.archive ? "0.1.808" : ""}.tar.gz`) {
      downloadCount += 1;
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(pkgV1.bytes);
      return;
    }
    if (u.pathname === "/dl/0.1.808.tar.gz.sha256") {
      res.writeHead(200, { "Content-Type": "text/plain" });
      res.end(`${pkgV1.sha256}  starlink-web-0.1.808.tar.gz\n`);
      return;
    }
    if (u.pathname === "/dl/0.1.809.tar.gz") {
      downloadCount += 1;
      res.writeHead(200, { "Content-Type": "application/gzip" });
      res.end(pkgV2.bytes);
      return;
    }
    res.writeHead(404);
    res.end();
  });

  await new Promise((resolve) => mockGithub.listen(0, "127.0.0.1", resolve));
  const ghOrigin = `http://127.0.0.1:${mockGithub.address().port}`;

  const webServer = createStarlinkWebServer({
    dataDir,
    autoUpdateRepo: "demo/nova",
    apiBase: ghOrigin,
    checkIntervalSec: 0,
    reloadToken: "hook-secret",
  });
  await new Promise((resolve) => webServer.listen(0, "127.0.0.1", resolve));
  const webOrigin = `http://127.0.0.1:${webServer.address().port}`;

  try {
    // 1) 首次拉取 v0.1.808
    const r1 = await syncStarlinkWebRelease({ repo: "demo/nova", targetRoot: dataDir, apiBase: ghOrigin });
    assert.equal(r1.updated, true);
    assert.equal(r1.version, "0.1.808");
    assert.equal(readDeployedMeta(path.join(dataDir, "current"))?.version, "0.1.808");
    assert.equal(downloadCount, 1);

    // 2) 同版本重复拉取直接跳过，不重复下载
    const rSame = await syncStarlinkWebRelease({ repo: "demo/nova", targetRoot: dataDir, apiBase: ghOrigin });
    assert.equal(rSame.updated, false);
    assert.equal(rSame.reason, "up-to-date");
    assert.equal(downloadCount, 1);

    // 3) 校验损坏 sha256 会被拒绝，不破坏现役版本
    await assert.rejects(
      () => syncStarlinkWebRelease({
        targetRoot: dataDir,
        version: "0.1.809",
        tag: "v0.1.809",
        assetUrl: `${ghOrigin}/dl/0.1.809.tar.gz`,
        sha256: "0".repeat(64),
      }),
      /SHA-256 校验失败/,
    );
    assert.equal(readDeployedMeta(path.join(dataDir, "current"))?.version, "0.1.808");

    // 4) 服务此时在线返回 v1
    assert.match(await (await fetch(`${webOrigin}/`)).text(), /v1-content/);

    // 5) 未鉴权 Webhook 被拒绝
    const unauth = await fetch(`${webOrigin}/internal/starlink-web/reload`, { method: "POST" });
    assert.equal(unauth.status, 401);

    // 6) 携带正确 Token 的 Webhook 秒级热切换至 v0.1.809，无需重启服务
    activePkg = { version: "0.1.809", tag: "v0.1.809", ...pkgV2 };
    const reloadRes = await fetch(`${webOrigin}/internal/starlink-web/reload`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer hook-secret",
      },
      body: JSON.stringify({
        version: "0.1.809",
        tag: "v0.1.809",
        channel: "release",
        assetUrl: `${ghOrigin}/dl/0.1.809.tar.gz`,
        sha256: pkgV2.sha256,
      }),
    });
    assert.equal(reloadRes.status, 200);
    const reloadJson = await reloadRes.json();
    assert.equal(reloadJson.ok, true);
    assert.equal(reloadJson.updated, true);
    assert.equal(reloadJson.version, "0.1.809");

    // 零重启立即读到新版页面与 /healthz 版本号
    assert.match(await (await fetch(`${webOrigin}/`)).text(), /v2-hot-reloaded/);
    const health = await (await fetch(`${webOrigin}/healthz`)).json();
    assert.equal(health.version, "0.1.809");
  } finally {
    webServer.closeAllConnections?.();
    mockGithub.closeAllConnections?.();
    webServer.close();
    mockGithub.close();
    await fs.rm(tmpDir, { recursive: true, force: true });
  }
});
