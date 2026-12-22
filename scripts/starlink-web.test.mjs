// Web Starlink 协议、gzip 帧编解码、WebChannel 保序投递、Cookie 鉴权与纯中转/桥接服务单测。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import zlib from "node:zlib";
import { build } from "esbuild";
import {
  attachWsStream,
  createStarlinkRelayServer,
  createStarlinkWebServer,
  encodeWsFrame,
} from "./starlink-web-server.mjs";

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
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

/** 轻量 RFC 6455 客户端握手（支持自定义 Authorization / Cookie / X-Relay-* 头，供纯中转单测使用）。 */
function connectRawWs(port, reqPath, headers = {}, handlers = {}) {
  return new Promise((resolve, reject) => {
    const socket = net.connect({ host: "127.0.0.1", port });
    const wsKey = crypto.randomBytes(16).toString("base64");
    let headerBuf = Buffer.alloc(0);
    let settled = false;

    const fail = (err) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      reject(err);
    };

    socket.on("error", fail);
    socket.on("connect", () => {
      const lines = [
        `GET ${reqPath} HTTP/1.1`,
        `Host: 127.0.0.1:${port}`,
        `Upgrade: websocket`,
        `Connection: Upgrade`,
        `Sec-WebSocket-Key: ${wsKey}`,
        `Sec-WebSocket-Version: 13`,
      ];
      for (const [k, v] of Object.entries(headers)) {
        if (v != null && v !== "") lines.push(`${k}: ${v}`);
      }
      lines.push("", "");
      socket.write(lines.join("\r\n"));
    });

    const onData = (chunk) => {
      headerBuf = Buffer.concat([headerBuf, chunk]);
      const marker = headerBuf.indexOf("\r\n\r\n");
      if (marker < 0) return;
      socket.off("data", onData);
      const headerText = headerBuf.subarray(0, marker).toString("latin1");
      const statusLine = headerText.split("\r\n")[0] || "";
      const trailing = headerBuf.subarray(marker + 4);
      if (!/^HTTP\/\d\.\d\s+101\b/.test(statusLine)) {
        fail(new Error(`WS upgrade failed: ${statusLine}`));
        return;
      }
      settled = true;
      const ws = attachWsStream(socket, trailing, { ...handlers, maskedSend: true });
      resolve({ ws, socket });
    };

    socket.on("data", onData);
  });
}

async function loadEnvModule() {
  const result = await build({
    entryPoints: [path.resolve("src/starlink/env.ts")],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

async function loadWebLocalCommandsModule() {
  const result = await build({
    entryPoints: [path.resolve("src/starlink/webLocalCommands.ts")],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

const mod = await loadWebClientModule();
const envMod = await loadEnvModule();
const webLocalMod = await loadWebLocalCommandsModule();

test("report_activity is forwarded to Host so streaming updates stay enabled", () => {
  assert.equal(webLocalMod.isWebLocalCommand("report_activity"), false);
  assert.equal(webLocalMod.isWebLocalCommand("starlink_status"), true);
});

test("deriveWebStarlinkBaseUrl preserves reverse-proxy subpath prefixes", () => {
  assert.equal(envMod.deriveWebStarlinkBaseUrl("https://relay.example.com", "/starlink/"), "https://relay.example.com");
  assert.equal(envMod.deriveWebStarlinkBaseUrl("https://relay.example.com", "/starlink"), "https://relay.example.com");
  assert.equal(envMod.deriveWebStarlinkBaseUrl("https://relay.example.com", "/nova/starlink/"), "https://relay.example.com/nova");
  assert.equal(envMod.deriveWebStarlinkBaseUrl("https://relay.example.com", "/a/b/starlink/index.html"), "https://relay.example.com/a/b");
  assert.equal(envMod.deriveWebStarlinkBaseUrl("http://127.0.0.1:4173", "/"), "http://127.0.0.1:4173");
  assert.equal(
    mod.buildStarlinkClientWsUrl(
      envMod.deriveWebStarlinkBaseUrl("https://relay.example.com", "/nova/starlink/"),
      { caps: "bin,batch" },
    ),
    "wss://relay.example.com/nova/v2/starlink/client?caps=bin%2Cbatch",
  );
});

test("WebSocket URLs only carry capabilities, and switching returns to the neutral entry", () => {
  assert.equal(mod.normalizeServerUrl("relay.example.com/"), "https://relay.example.com");
  assert.equal(mod.normalizeServerUrl("http://127.0.0.1:8320///"), "http://127.0.0.1:8320");

  assert.throws(() => mod.buildStarlinkClientWsUrl("https://relay.example.com/?token=secret"));
  assert.throws(() => mod.buildStarlinkClientWsUrl("https://user:secret@relay.example.com"));
  const site = "https://sl-" + "c".repeat(32) + ".relay.example.com:8443/nova/starlink/";
  assert.equal(envMod.pairingEntry(site + "?a=b#token=test"), "https://relay.example.com:8443/nova/starlink/");
  assert.equal(envMod.pairingEntry("https://relay.example.com/starlink/"), null);
  const cookieWs = mod.buildStarlinkClientWsUrl("https://relay.example.com", {
    version: "0.1.807",
    caps: "bin,batch",
  });
  assert.equal(cookieWs, "wss://relay.example.com/v2/starlink/client?version=0.1.807&caps=bin%2Cbatch");
  assert.ok(!cookieWs.includes("token="));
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
  assert.deepEqual(JSON.parse(zlib.gunzipSync(Buffer.from(largeEncoded)).toString("utf8")), large);
  assert.deepEqual(await mod.decodeStarlinkFrame(largeEncoded), large);

  // NV 二进制直通封包（零 Base64）：`[2B "NV"][4B headerLen BE][JSON header][binary body]`。
  const binBody = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]);
  const env = mod.encodeStarlinkBinaryEnvelope({ op: "asset.res", id: 9, ok: true, mime: "image/png" }, binBody);
  assert.equal(env[0], 0x4e);
  assert.equal(env[1], 0x56);
  const decodedEnv = await mod.decodeStarlinkFrame(env);
  assert.deepEqual(decodedEnv, { op: "asset.res", id: 9, ok: true, mime: "image/png" });
  assert.deepEqual(Array.from(mod.getDecodedBinaryBody(decodedEnv)), Array.from(binBody));

  // _z 零解压透传封包：发送端包裹 NV {"op":"_z"} + gzip 体，接收端自动还原内层 JSON。
  const routedLarge = await mod.encodeStarlinkFrame(large, true);
  assert.ok(routedLarge instanceof Uint8Array);
  assert.equal(routedLarge[0], 0x4e);
  assert.equal(routedLarge[1], 0x56);
  assert.deepEqual(await mod.decodeStarlinkFrame(routedLarge), large);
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

test("WebStarlinkClient supports cookie-auth connect and multiplexes invoke, raw, channel, event, asset", async () => {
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
        this.emitIncoming({ op: "ready", hostName: "office-pc", hostVersion: "0.1.807", targetId: "abcd1234ef567890" });
      });
    }
    send(data) {
      this.sent.push(data);
      void mod.decodeStarlinkFrame(data).then((frame) => {
        if (frame.op === "invoke" && frame.cmd === "get_status") {
          this.emitIncoming({ op: "invoke.res", id: frame.id, ok: true, kind: "json", data: JSON.stringify({ ok: true, n: 42 }) });
        } else if (frame.op === "invoke" && frame.cmd === "get_raw") {
          // 验证 NV 二进制封包直通 raw invoke 响应（零 Base64）。
          const env = mod.encodeStarlinkBinaryEnvelope(
            { op: "invoke.res", id: frame.id, ok: true, kind: "raw" },
            new Uint8Array([1, 2, 3, 4]),
          );
          this.onmessage?.({ data: env });
        } else if (frame.op === "invoke" && frame.cmd === "start_pty") {
          const chStr = String(frame.payload.onEvent);
          const chId = Number(chStr.replace("__CHANNEL__:", ""));
          // 验证 16ms 微批 channel.batch 帧按序投递。
          this.emitIncoming({
            op: "channel.batch",
            items: [
              { chId, index: 0, kind: "json", data: { type: "data", text: "hello" } },
              { chId, index: 1, kind: "json", data: { type: "data", text: " world" } },
            ],
          });
          this.emitIncoming({ op: "invoke.res", id: frame.id, ok: true, kind: "json", data: JSON.stringify({ pid: 99 }) });
        } else if (frame.op === "asset") {
          const env = mod.encodeStarlinkBinaryEnvelope(
            { op: "asset.res", id: frame.id, ok: true, mime: "image/png" },
            new Uint8Array([137, 80, 78, 71]),
          );
          this.onmessage?.({ data: env });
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
  const status = await client.connect("https://relay.test");
  assert.equal(status.active, true);
  assert.equal(status.state, "connected");
  assert.equal(status.hostName, "office-pc");
  assert.equal(status.targetId, "abcd1234ef567890");
  assert.ok(!sockets[0].url.includes("token="), "Cookie 模式 WS URL 不应携带 token");

  const jsonRes = await client.invoke("get_status", { x: 1 });
  assert.deepEqual(jsonRes, { ok: true, n: 42 });

  const rawRes = await client.invoke("get_raw");
  assert.deepEqual(Array.from(new Uint8Array(rawRes)), [1, 2, 3, 4]);

  const channelEvents = [];
  const ch = new mod.WebChannel((msg) => channelEvents.push(msg));
  const ptyRes = await client.invoke("start_pty", { onEvent: ch });
  assert.deepEqual(ptyRes, { pid: 99 });
  assert.deepEqual(channelEvents, [
    { type: "data", text: "hello" },
    { type: "data", text: " world" },
  ]);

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

test("paired history shares SQLite search hits without listing a native private Bot brain",
  { skip: !process.env.NOVA_HISTORY_FIXTURE, timeout: 15000 }, async t => {
  const { spawn } = await import("node:child_process");
  const { createInterface } = await import("node:readline");
  const native=spawn(process.env.NOVA_HISTORY_FIXTURE,[],{stdio:["pipe","pipe","inherit"]});
  const pending=[];
  const lines=createInterface({input:native.stdout});
  lines.on("line",line=>{
    const next=pending.shift();
    if (!next) return;
    const result=JSON.parse(line);
    if (result.error) next.reject(Error(result.error)); else next.resolve(result.ok);
  });
  const ipc=(cmd,args={})=>new Promise((resolve,reject)=>{
    pending.push({resolve,reject});native.stdin.write(JSON.stringify({cmd,args})+"\n");
  });
  native.on("error",error=>{for (const req of pending.splice(0)) req.reject(error);});
  t.after(()=>{native.stdin.end();lines.close();});
  const token="sl1_0123456789abcdef0123456789abcdef";
  const relay=createStarlinkRelayServer({hostToken:"history-fixture-host"});
  await new Promise(resolve=>relay.listen(0,"127.0.0.1",resolve));
  const port=relay.address().port;
  t.after(()=>{relay.closeAllConnections?.();relay.close();});
  let ready;
  const hostReady=new Promise(resolve=>{ready=resolve;});
  const host=await connectRawWs(port,"/v2/starlink/host",{
    Authorization:"Bearer history-fixture-host","X-Starlink-Pairing":token,
    "X-Relay-Version":"0.1.999","X-Relay-Device":"history-host",
  },{onFrame(frame){
    if(frame.op==="host.ready") ready();
    if(frame.op==="invoke"){
      void ipc(frame.cmd,frame.payload).then(data=>host.ws.send({op:"invoke.res",id:frame.id,
        clientId:frame.clientId,kind:"json",ok:true,data:JSON.stringify(data)}),
      error=>host.ws.send({op:"invoke.res",id:frame.id,clientId:frame.clientId,ok:false,error:String(error)}));
    }
  }});
  t.after(()=>host.socket.destroy());await hostReady;
  const paired=await fetch(`http://127.0.0.1:${port}/starlink/login`,{method:"POST",body:new URLSearchParams({token}),redirect:"manual"});
  assert.equal(paired.status,303);
  const auth=paired.headers.get("set-cookie").split(";")[0];
  const replies=new Map();let readyClient;
  const clientReady=new Promise(resolve=>{readyClient=resolve;});
  const viewer=await connectRawWs(port,"/v2/starlink/client",{Cookie:auth},{onFrame(frame){
    if(frame.op==="ready") readyClient();
    if(frame.op==="invoke.res") { replies.get(frame.id)?.(frame);replies.delete(frame.id); }
  }});
  t.after(()=>viewer.socket.destroy());await clientReady;
  let request=0;
  const invoke=(cmd,payload)=>new Promise(resolve=>{
    const id=++request;replies.set(id,resolve);viewer.ws.send({op:"invoke",id,cmd,payload});
  }).then(frame=>{assert.equal(frame.ok,true,frame.error);return JSON.parse(frame.data);});
  for (const showAutomationMcpSessions of [false,true]){
    assert.deepEqual(await invoke("list_threads",{showAutomationMcpSessions}),["history-a","history-b"]);
    assert.deepEqual(await invoke("search_threads",{query:"共同检索词",showAutomationMcpSessions}),["history-a"]);
  }
  assert.deepEqual(await invoke("search_threads",{query:"private-synthetic-only"}),[]);
  assert.equal((await ipc("get_thread",{threadId:"history-private-brain"})).acpSessionId,"private-resume-id");
});

test("pure-relay server relays frontend via Host web.asset with (version, path) cache and Cookie WS auth", async () => {
  const relay = createStarlinkRelayServer({ hostToken: "pure-relay-tok" });
  await new Promise((resolve) => relay.listen(0, "127.0.0.1", resolve));
  const port = relay.address().port;
  const origin = `http://127.0.0.1:${port}`;

  const hostSockets = [];
  const openMockHost = async ({ version, htmlBody, jsBody }) => {
    const assetCalls = [];
    let hostReadyPromiseResolve;
    const hostReady = new Promise((r) => { hostReadyPromiseResolve = r; });

    const conn = await connectRawWs(
      port,
      "/v2/starlink/host",
      {
        Authorization: "Bearer pure-relay-tok",
        "X-Starlink-Pairing": "sl1_0123456789abcdef0123456789abcdef",
        "X-Relay-Version": version,
        "X-Relay-Device": "test-host",
        "X-Relay-Name-Encoded": encodeURIComponent("Office-PC"),
      },
      {
        onFrame(frame) {
          if (frame.op === "host.ready") {
            hostReadyPromiseResolve(frame);
            return;
          }
          if (frame.op === "web.asset") {
            assetCalls.push(frame.path);
            if (frame.path === "index.html") {
              conn.ws.send({
                op: "web.asset.res",
                id: frame.id,
                ok: true,
                path: "index.html",
                mime: "text/html; charset=utf-8",
                immutable: false,
                version,
                dataBase64: Buffer.from(`<!doctype html><html><head><title>Nova ${version}</title></head><body>${htmlBody}</body></html>`).toString("base64"),
              });
            } else if (frame.path === "assets/app.js") {
              conn.ws.send({
                op: "web.asset.res",
                id: frame.id,
                ok: true,
                path: "assets/app.js",
                mime: "text/javascript; charset=utf-8",
                immutable: true,
                version,
                dataBase64: Buffer.from(jsBody).toString("base64"),
              });
            } else {
              conn.ws.send({ op: "web.asset.res", id: frame.id, ok: false, status: 404, error: "not found" });
            }
            return;
          }
          if (frame.op === "invoke" && frame.cmd === "ping_host") {
            conn.ws.send({
              op: "invoke.res",
              clientId: frame.clientId,
              id: frame.id,
              ok: true,
              kind: "json",
              data: JSON.stringify({ pong: version }),
            });
          }
        },
      },
    );
    hostSockets.push(conn.socket);
    await hostReady;
    return { conn, assetCalls };
  };

  try {
    // 1) 未带 Cookie 访问 /starlink/ 返回极简内置登录壳（无需部署前端页面）。
    const loginPage = await fetch(`${origin}/starlink/`);
    assert.equal(loginPage.status, 200);
    assert.match(await loginPage.text(), /form method="POST" action="\.\/login"/);

    // 2) Host v0.1.807 上线。
    const hostV1 = await openMockHost({
      version: "0.1.807",
      htmlBody: "hello-v1",
      jsBody: "console.log('v1');",
    });

    // The QR fragment is consumed locally. Only the POST carries the code.
    const query = await fetch(`${origin}/starlink/?token=ignored`, { redirect:"manual" });
    assert.equal(query.status,401);
    const qrRes = await fetch(`${origin}/starlink/login`, {
      method:"POST", body:new URLSearchParams({token:"sl1_0123456789abcdef0123456789abcdef"}),redirect:"manual"
    });
    assert.equal(qrRes.status, 303);
    assert.equal(qrRes.headers.get("location"), "./");
    const setCookie = qrRes.headers.get("set-cookie") || "";
    assert.match(setCookie, /starlink_token=[a-f0-9]{64};/);
    assert.match(setCookie, /HttpOnly/i);
    const cookieHeader = setCookie.split(";")[0];

    // 4) 携带 Cookie 访问 `/starlink/`：首跳走 Host web.asset，并自动注入 Cookie 鉴权 meta。
    const htmlRes = await fetch(`${origin}/starlink/`, { headers: { Cookie: cookieHeader } });
    assert.equal(htmlRes.status, 200);
    assert.equal(htmlRes.headers.get("cache-control"), "no-store");
    assert.equal(htmlRes.headers.get("x-starlink-cache"), "MISS");
    const htmlText = await htmlRes.text();
    assert.match(htmlText, /hello-v1/);
    assert.match(htmlText, /meta name="nova-starlink-auth" content="cookie"/);

    // 5) 拉取 immutable 静态资源：首跳 MISS，二次直接 HIT 中转站缓存（不重复问 Host）。
    const js1 = await fetch(`${origin}/starlink/assets/app.js`, { headers: { Cookie: cookieHeader } });
    assert.equal(js1.status, 200);
    assert.equal(js1.headers.get("x-starlink-cache"), "MISS");
    assert.equal(js1.headers.get("cache-control"), "public, max-age=31536000, immutable");
    assert.equal(await js1.text(), "console.log('v1');");

    const js2 = await fetch(`${origin}/starlink/assets/app.js`, { headers: { Cookie: cookieHeader } });
    assert.equal(js2.status, 200);
    assert.equal(js2.headers.get("x-starlink-cache"), "HIT");
    assert.equal(hostV1.assetCalls.filter((p) => p === "assets/app.js").length, 1, "命中缓存不应重复向 Host 发 web.asset");

    // 6) 缺失资源返回真实 404，而不是 HTML。
    const missing = await fetch(`${origin}/starlink/assets/missing.js`, { headers: { Cookie: cookieHeader } });
    assert.equal(missing.status, 404);

    // 7) 浏览器仅凭 HttpOnly Cookie（无 Bearer / 无 ?token=）建立 /v2/starlink/client WS 并完成 invoke 往返。
    const receivedFrames = [];
    const clientConn = await connectRawWs(
      port,
      "/v2/starlink/client?version=0.1.807",
      { Cookie: cookieHeader },
      {
        onFrame(frame) {
          receivedFrames.push(frame);
        },
      },
    );
    hostSockets.push(clientConn.socket);
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(receivedFrames[0]?.op, "ready");
    assert.equal(receivedFrames[0]?.hostName, "Office-PC");
    assert.equal(receivedFrames[0]?.hostVersion, "0.1.807");
    assert.equal(receivedFrames[0]?.targetId, crypto.createHash("sha256").update("sl1_0123456789abcdef0123456789abcdef").digest("hex").slice(0, 16));

    clientConn.ws.send({ op: "invoke", id: 1, cmd: "ping_host", payload: {} });
    await new Promise((r) => setTimeout(r, 30));
    const invokeReply = receivedFrames.find((f) => f.op === "invoke.res");
    assert.equal(invokeReply?.ok, true);
    assert.deepEqual(JSON.parse(invokeReply.data), { pong: "0.1.807" });
    clientConn.ws.close();

    // 8) 桌面端升级到 v0.1.808 重连后，(version, path) 缓存自动失效并拉取新版页面！
    await openMockHost({
      version: "0.1.808",
      htmlBody: "hello-v2-upgraded",
      jsBody: "console.log('v2');",
    });
    const htmlV2 = await fetch(`${origin}/starlink/`, { headers: { Cookie: cookieHeader } });
    assert.equal(htmlV2.status, 200);
    assert.equal(htmlV2.headers.get("x-starlink-host-version"), "0.1.808");
    assert.equal(htmlV2.headers.get("x-starlink-cache"), "MISS");
    assert.match(await htmlV2.text(), /hello-v2-upgraded/);

    // 9) POST /starlink/logout 清除 Cookie。
    const logoutRes = await fetch(`${origin}/starlink/logout`, { method: "POST", headers: { Cookie: cookieHeader } });
    assert.equal(logoutRes.status, 200);
    assert.match(logoutRes.headers.get("set-cookie") || "", /Max-Age=0/);
    const stale = await fetch(`${origin}/starlink/assets/app.js`, { headers: { Cookie: cookieHeader } });
    assert.equal(stale.status, 401);
  } finally {
    for (const s of hostSockets) s.destroy();
    relay.closeAllConnections?.();
    relay.close();
  }
});

test("starlink-web-server bridge mode injects Authorization header on WS upgrade", async () => {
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
    socket.write(encodeWsFrame(0x1, ready, false));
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

    const readyFrame = await new Promise((resolve, reject) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client?version=0.1.807`, { headers: { Authorization: "Bearer my-secret" } });
      ws.onmessage = (event) => {
        resolve(JSON.parse(String(event.data)));
        ws.close();
      };
      ws.onerror = (err) => reject(err);
    });
    assert.equal(observedAuth, "Bearer my-secret");
    assert.equal(observedVersion, "0.1.807");
    assert.deepEqual(readyFrame, { op: "ready", hostName: "home-mac", hostVersion: "0.1.807" });

    upstreamMode = "401";
    const close401 = await new Promise((resolve) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client`, { headers: { Authorization: "Bearer bad" } });
      ws.onclose = (ev) => resolve({ code: ev.code, reason: ev.reason });
    });
    assert.equal(close401.code, 4401);

    upstreamMode = "503";
    const close503 = await new Promise((resolve) => {
      const ws = new WebSocket(`ws://127.0.0.1:${webPort}/v2/starlink/client`, { headers: { Authorization: "Bearer offline" } });
      ws.onclose = (ev) => resolve({ code: ev.code, reason: ev.reason });
    });
    assert.equal(close503.code, 4503);
  } finally {
    for (const s of openSockets) s.destroy();
    webServer.closeAllConnections?.();
    upstream.closeAllConnections?.();
    webServer.close();
    upstream.close();
    await fs.rm(tmpDir, { recursive: true, force: true });
  }
});

test("disconnect cancels a pending handshake immediately", { timeout: 2000 }, async () => {
  const client = new mod.WebStarlinkClient(() => ({ close() {} }));
  const attempt = client.connect("https://relay.test");
  client.disconnect();
  await assert.rejects(attempt, /取消/);
  assert.equal(client.getStatus().state, "disconnected");
});

test("reconnect subscribes before resync, rejects in-flight actions and never resends them", { timeout: 5000 }, async t => {
  const sockets = [];
  const client = new mod.WebStarlinkClient(() => {
    const ws = {
      sent: [],
      readyState: 1,
      send(data) { this.sent.push(JSON.parse(data)); },
      close() { this.readyState = 3; this.onclose?.({ code: 1006 }); },
    };
    sockets.push(ws);
    queueMicrotask(() => ws.onmessage?.({ data: JSON.stringify({ op: "ready", targetId: "same-host" }) }));
    return ws;
  });
  t.after(() => client.disconnect());
  await client.connect("https://relay.test");
  client.subscribe("acp:update");
  const pending = client.invoke("send_prompt", { text: "only once" });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(sockets[0].sent.at(-1).cmd, "send_prompt");
  const reconnected = new Promise(resolve => client.onStatusChange(status => {
    if (status.state !== "connected") return;
    void client.invoke("report_activity", { threadId: "t" }).catch(() => {});
    resolve();
  }));
  sockets[0].close();
  await assert.rejects(pending, /执行结果未知/);
  await assert.rejects(client.invoke("send_prompt"), /未在目标机执行/);
  await reconnected;
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sockets[1].sent.map(frame => frame.cmd || frame.op), ["subscribe", "report_activity"]);
  assert.equal(sockets[1].sent[0].event, "acp:update");
});

test("cookie relay rejects cross-origin form and websocket requests", async t => {
  const server = createStarlinkRelayServer({ hostToken: "test" });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => { server.closeAllConnections(); server.close(); });
  const port = server.address().port;
  const origin = "http://127.0.0.1:" + port;
  for (const foreign of ["https://elsewhere.invalid", "null"]) {
    const login = await fetch(origin + "/starlink/login", {
      method: "POST", headers: { Origin: foreign }, body: "token=test", redirect: "manual",
    });
    assert.equal(login.status, 403);
    assert.equal(login.headers.get("set-cookie"), null);
    await assert.rejects(connectRawWs(port, "/v2/starlink/client", { Origin: foreign, Cookie: "starlink_token=test" }), /403/);
  }
  const same = await fetch(origin + "/starlink/login", {
    method: "POST", headers: { Origin: origin }, body: "token=test", redirect: "manual",
  });
  assert.equal(same.status, 401);
  assert.equal(same.headers.get("set-cookie"), null);
});

async function loadAttachmentNormalizeModule() {
  const result = await build({
    entryPoints: [path.resolve("src/attachmentNormalize.ts")],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

async function loadWebFilesModule() {
  const result = await build({
    entryPoints: [path.resolve("src/starlink/webFiles.ts")],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
  });
  const code = result.outputFiles[0].text;
  const dataUrl = `data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`;
  return import(dataUrl);
}

function installMockMobileLifecycle(t) {
  const winListeners = new Map();
  const docListeners = new Map();
  let visibilityState = "visible";
  const prevWindow = globalThis.window;
  const prevDocument = globalThis.document;
  globalThis.window = {
    location: { origin: "https://relay.test" },
    addEventListener(type, fn) {
      if (!winListeners.has(type)) winListeners.set(type, new Set());
      winListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      winListeners.get(type)?.delete(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of [...(winListeners.get(type) ?? [])]) fn(event);
    },
  };
  globalThis.document = {
    get visibilityState() { return visibilityState; },
    setVisibility(next) { visibilityState = next; },
    querySelector() { return null; },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, new Set());
      docListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      docListeners.get(type)?.delete(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of [...(docListeners.get(type) ?? [])]) fn(event);
    },
  };
  t.after(() => {
    if (prevWindow === undefined) delete globalThis.window; else globalThis.window = prevWindow;
    if (prevDocument === undefined) delete globalThis.document; else globalThis.document = prevDocument;
  });
  return { window: globalThis.window, document: globalThis.document };
}

test("mobile foreground resume probes half-open WS_OPEN socket and forces reconnect on timeout", { timeout: 5000 }, async t => {
  const { document } = installMockMobileLifecycle(t);
  const sockets = [];
  const client = new mod.WebStarlinkClient(() => {
    const ws = {
      sent: [],
      readyState: 1,
      closed: false,
      send(data) { this.sent.push(JSON.parse(data)); },
      close() { this.closed = true; this.readyState = 3; },
    };
    sockets.push(ws);
    queueMicrotask(() => ws.onmessage?.({ data: JSON.stringify({ op: "ready", targetId: "mobile-host" }) }));
    return ws;
  }, { livenessTimeoutMs: 60 });
  t.after(() => client.disconnect());
  await client.connect("https://relay.test");
  client.subscribe("terminal:agy-turns");
  const states = [];
  const reconnected = new Promise(resolve => client.onStatusChange(status => {
    states.push(status.state);
    if (states.includes("reconnecting") && status.state === "connected") resolve();
  }));
  // 模拟手机切后台后回到前台，原 WebSocket 处于半开（readyState=1 但不再回包）。
  document.setVisibility("hidden");
  document.dispatch("visibilitychange");
  document.setVisibility("visible");
  document.dispatch("visibilitychange");
  await reconnected;
  assert.equal(sockets.length, 2);
  assert.equal(sockets[0].closed, true);
  assert.ok(sockets[0].sent.some(f => f.op === "invoke" && f.cmd === "starlink_ping"));
  assert.ok(states.includes("reconnecting"));
  assert.equal(client.getStatus().state, "connected");
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(sockets[1].sent.some(f => f.op === "subscribe" && f.event === "terminal:agy-turns"));
});

test("mobile foreground resume keeps socket alive when host replies to starlink_ping (new or legacy error)", { timeout: 5000 }, async t => {
  const { window, document } = installMockMobileLifecycle(t);
  const sockets = [];
  let pingReplyMode = "ok";
  const client = new mod.WebStarlinkClient(() => {
    const ws = {
      sent: [],
      readyState: 1,
      closed: false,
      send(data) {
        const frame = JSON.parse(data);
        this.sent.push(frame);
        if (frame.op === "invoke" && frame.cmd === "starlink_ping") {
          queueMicrotask(() => ws.onmessage?.({
            data: JSON.stringify(
              pingReplyMode === "ok"
                ? { op: "invoke.res", id: frame.id, ok: true, kind: "json", data: "true" }
                : { op: "invoke.res", id: frame.id, ok: false, error: "Starlink 控制命令不能在远端执行" },
            ),
          }));
        }
      },
      close() { this.closed = true; this.readyState = 3; },
    };
    sockets.push(ws);
    queueMicrotask(() => ws.onmessage?.({ data: JSON.stringify({ op: "ready", targetId: "mobile-host" }) }));
    return ws;
  }, { livenessTimeoutMs: 80 });
  t.after(() => client.disconnect());
  await client.connect("https://relay.test");

  // 1) 新主机返回 ok: true
  document.setVisibility("hidden");
  document.dispatch("visibilitychange");
  document.setVisibility("visible");
  document.dispatch("visibilitychange");
  await new Promise(resolve => setTimeout(resolve, 130));
  assert.equal(sockets.length, 1);
  assert.equal(sockets[0].closed, false);

  // 2) 旧主机返回 invoke.res ok: false，同样证明连接存活，不误断线
  pingReplyMode = "legacy-err";
  window.dispatch("pageshow", { persisted: true });
  await new Promise(resolve => setTimeout(resolve, 130));
  assert.equal(sockets.length, 1);
  assert.equal(sockets[0].closed, false);
  assert.equal(sockets[0].sent.filter(f => f.cmd === "starlink_ping").length, 2);
});

test("mobile foreground resume abandons socket stuck in CONNECTING and reconnects immediately", { timeout: 5000 }, async t => {
  const { document } = installMockMobileLifecycle(t);
  const sockets = [];
  const client = new mod.WebStarlinkClient(() => {
    const idx = sockets.length;
    const ws = {
      sent: [],
      readyState: idx === 1 ? 0 : 1, // 第二次连接模拟停在 CONNECTING
      closed: false,
      send(data) { this.sent.push(JSON.parse(data)); },
      close() { this.closed = true; this.readyState = 3; },
    };
    sockets.push(ws);
    if (idx !== 1) {
      queueMicrotask(() => ws.onmessage?.({ data: JSON.stringify({ op: "ready", targetId: "mobile-host" }) }));
    }
    return ws;
  }, { livenessTimeoutMs: 60 });
  t.after(() => client.disconnect());
  await client.connect("https://relay.test");
  // 先触发一次断线进入 CONNECTING 态（由 scheduleReconnect 或强制断线模拟）
  sockets[0].onclose?.({ code: 1006 });
  // 模拟立即回到前台拉起第二条（卡在 CONNECTING），再从后台切回前台应立刻放弃它并建第三条。
  document.setVisibility("visible");
  document.dispatch("visibilitychange");
  assert.equal(sockets.length, 2);
  assert.equal(sockets[1].readyState, 0);
  const recovered = new Promise(resolve => client.onStatusChange(status => {
    if (status.state === "connected") resolve();
  }));
  document.setVisibility("hidden");
  document.dispatch("visibilitychange");
  document.setVisibility("visible");
  document.dispatch("visibilitychange");
  await recovered;
  assert.equal(sockets.length, 3);
  assert.equal(sockets[1].closed, true);
  assert.equal(client.getStatus().state, "connected");
});

test("attachment normalization sniffs mobile image magic bytes and repairs extensions for native CLI paste", async () => {
  const norm = await loadAttachmentNormalizeModule();
  const webFiles = await loadWebFilesModule();

  const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00]);
  const jpgBytes = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]);
  const webpBytes = new Uint8Array([0x52, 0x49, 0x46, 0x46, 0x24, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50]);
  const heicBytes = new Uint8Array([
    0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63,
    0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x68, 0x65, 0x69, 0x63,
  ]);
  const avifBytes = new Uint8Array([
    0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x61, 0x76, 0x69, 0x66,
    0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x61, 0x76, 0x69, 0x66,
  ]);

  assert.equal(norm.sniffImageMimeFromBytes(pngBytes), "image/png");
  assert.equal(norm.sniffImageMimeFromBytes(jpgBytes), "image/jpeg");
  assert.equal(norm.sniffImageMimeFromBytes(webpBytes), "image/webp");
  assert.equal(norm.sniffImageMimeFromBytes(heicBytes), "image/heic");
  assert.equal(norm.sniffImageMimeFromBytes(avifBytes), "image/avif");

  // 普通文本文件即使以 <svg 开头也不能误判为图片。
  const svgSnippet = new TextEncoder().encode("<svg><rect/></svg>");
  assert.equal(norm.normalizeAttachmentMime("text/plain", "notes.txt", svgSnippet), "text/plain");
  assert.equal(norm.normalizeAttachmentMime("application/octet-stream", "notes.txt", svgSnippet), "text/plain");
  assert.equal(norm.normalizeAttachmentMime("application/octet-stream", "icon", svgSnippet), "image/svg+xml");

  // 无扩展名 / 点号日期名 / jfif / svg+xml 都补齐为 CLI 原生可识别扩展名。
  assert.equal(norm.ensureImageAttachmentName("1000012345", "image/jpeg"), "1000012345.jpg");
  assert.equal(norm.ensureImageAttachmentName("IMG.2026.12.20", "image/png"), "IMG.2026.12.20.png");
  assert.equal(norm.ensureImageAttachmentName("photo.jfif", "image/jpeg"), "photo.jpg");
  assert.equal(norm.ensureImageAttachmentName("IMG_0001.HEIC", "image/jpeg"), "IMG_0001.jpg");
  assert.equal(norm.ensureImageAttachmentName("clipboard.svg+xml", "image/svg+xml"), "clipboard.svg");
  assert.equal(norm.ensureImageAttachmentName("shot.jpeg", "image/jpeg"), "shot.jpeg");

  // 端到端通过虚拟文件句柄读取手机相册无扩展名/点号名图片。
  const androidFile = new File([jpgBytes], "1000012345", { type: "" });
  const androidPath = webFiles.registerVirtualFile(androidFile);
  const androidAtt = await webFiles.readVirtualAttachment(androidPath);
  assert.equal(androidAtt.mimeType, "image/jpeg");
  assert.equal(androidAtt.name, "1000012345.jpg");
  assert.equal(androidAtt.data, Buffer.from(jpgBytes).toString("base64"));

  const dottedFile = new File([pngBytes], "IMG.2026.12.20", { type: "application/octet-stream" });
  const dottedPath = webFiles.registerVirtualFile(dottedFile);
  const dottedAtt = await webFiles.readVirtualAttachment(dottedPath);
  assert.equal(dottedAtt.mimeType, "image/png");
  assert.equal(dottedAtt.name, "IMG.2026.12.20.png");
  assert.equal(dottedAtt.data, Buffer.from(pngBytes).toString("base64"));
});

test("mobile foreground liveness probe ignores stale buffered events and orders foregroundAlive before probing=false", { timeout: 5000 }, async t => {
  const { window, document } = installMockMobileLifecycle(t);
  const sockets = [];
  let replyToPing = false;
  const client = new mod.WebStarlinkClient(() => {
    const ws = {
      sent: [],
      readyState: 1,
      closed: false,
      send(data) {
        const frame = JSON.parse(data);
        this.sent.push(frame);
        if (frame.op === "invoke" && frame.cmd === "starlink_ping" && replyToPing) {
          queueMicrotask(() => ws.onmessage?.({
            data: JSON.stringify({ op: "invoke.res", id: frame.id, ok: true, kind: "json", data: "true" }),
          }));
        }
      },
      close() { this.closed = true; this.readyState = 3; },
    };
    sockets.push(ws);
    queueMicrotask(() => ws.onmessage?.({ data: JSON.stringify({ op: "ready", targetId: "mobile-host" }) }));
    return ws;
  }, { livenessTimeoutMs: 60 });
  t.after(() => client.disconnect());
  await client.connect("https://relay.test");

  const timeline = [];
  client.onPageFrozenChange((frozen) => timeline.push(`frozen:${frozen}`));
  client.onLivenessChange((probing) => timeline.push(`probing:${probing}`));
  client.onForegroundAlive(() => timeline.push("foregroundAlive"));

  // 1) Half-open socket: stale buffered acp:turn event arriving during probe must NOT falsely confirm liveness.
  window.dispatch("pagehide");
  assert.equal(timeline.at(-1), "frozen:true");
  const reconnected = new Promise(resolve => client.onStatusChange(status => {
    if (status.state === "connected" && sockets.length >= 2) resolve();
  }));
  window.dispatch("pageshow", { persisted: true });
  assert.equal(client.isLivenessProbing(), true);
  // Stale buffered RX event while TX is dead:
  sockets[0].onmessage?.({ data: JSON.stringify({ op: "event", event: "acp:turn", id: 1, payload: { running: false } }) });
  await new Promise(resolve => setTimeout(resolve, 15));
  assert.equal(client.isLivenessProbing(), true, "stale event frame must not clear liveness probe");
  assert.equal(timeline.includes("foregroundAlive"), false);
  await reconnected;
  assert.equal(sockets.length, 2);
  assert.equal(sockets[0].closed, true);

  // 2) Healthy socket: ping succeeds -> foregroundAlive fires BEFORE probing:false (eliminating sync race gap).
  timeline.length = 0;
  replyToPing = true;
  document.setVisibility("hidden");
  document.dispatch("visibilitychange");
  document.setVisibility("visible");
  document.dispatch("visibilitychange");
  await new Promise(resolve => setTimeout(resolve, 40));
  assert.deepEqual(timeline, ["probing:true", "foregroundAlive", "probing:false"]);

  // 3) Background verifyConnectionAlive() confirms live socket and returns false when socket hangs.
  assert.equal(await client.verifyConnectionAlive(), true);
  replyToPing = false;
  assert.equal(await client.verifyConnectionAlive(), false);
  assert.equal(sockets.length, 3);
});
