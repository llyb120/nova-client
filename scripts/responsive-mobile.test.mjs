// 端到端真浏览器测试（纯中转架构）：
//   - 服务端 `createStarlinkRelayServer` 零静态文件部署；
//   - 模拟桌面端 Host 接入 `/v2/starlink/host`，通过 `web.asset` 按需吐出真实 `dist/` 前端产物，同时响应 `invoke` 与 `asset`；
//   - 手机视口（390x844）验证未登录壳页 -> 扫码 `/starlink/#token=...` 种 HttpOnly Cookie 跳回 `/starlink/` -> Cookie 自动建连 WS
//     -> 抽屉导航、对话页、远程图片、工作区、设置页 -> 切回桌面视口（1280x800）。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { tabFixtures, testMobileTabs } from "./starlink-mobile-tabs.mjs";
import { chromium } from "playwright-core";
import { attachWsStream, createStarlinkRelayServer } from "./starlink-web-server.mjs";

const distDir = path.resolve("dist");
assert.ok(fs.existsSync(path.join(distDir, "index.html")), "请先执行 npm run build 构建 dist/");

// 回归校验：确保根目录 3 MB 原图 app-icon.png 不再被打进 dist/assets/。
const bundledBigIcons = fs.readdirSync(path.join(distDir, "assets")).filter((name) => name.startsWith("app-icon-"));
assert.deepEqual(bundledBigIcons, [], `不应把根目录 3MB app-icon.png 打入 dist/assets/：${bundledBigIcons.join(", ")}`);

// 1x1 蓝色 PNG 用于验证 Starlink WS asset 图片帧加载。
const DEMO_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

const MIME_BY_EXT = {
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
  ".ico": "image/x-icon",
  ".woff": "font/woff",
  ".woff2": "font/woff2",
  ".ttf": "font/ttf",
  ".wasm": "application/wasm",
};

const mockSettings = {
  theme: "ink-dark",
  relayServer: "http://127.0.0.1:0",
  relayToken: "mobile-test-token",
  relayName: "office-pc",
  starlinkHostEnabled: true,
  starlinkServer: "",
  simpleMode: false,
  headlessBrowserEnabled: false,
  knowledgeGraphEnabled: false,
  lyraEnabled: true,
  antigravityEnabled: false,
  modelFavorites: [],
  sceneModels: {
    lightweight: [{ agentKind: "lyra", model: "demo/model-a" }],
    coding: [{ agentKind: "lyra", model: "demo/model-a" }],
    computer: [{ agentKind: "lyra", model: "demo/model-a" }],
  },
  sessionShortcuts: [],
  terminalMenuItems: [],
  terminalFontSize: 13,
  lyraProviders: [],
};

const demoThreadMeta = {
  id: "thread-mobile-1",
  title: "移动端 Starlink 纯中转验收会话",
  cwd: "D:/code/demo-project",
  agentKind: "lyra",
  model: "demo/model-a",
  mode: "",
  createdAt: Date.now() - 60_000,
  updatedAt: Date.now() - 10_000,
  running: false,
  starred: false,
  unreadTurns: 0,
};

const demoThreadFull = {
  ...demoThreadMeta,
  items: [
    {
      id: 1,
      type: "user",
      text: "帮我检查一下 Starlink 纯中转移动端页面效果",
      images: [{ name: "shot.png", mimeType: "image/png", uri: "file:///tmp/demo.png" }],
    },
    {
      id: 2,
      type: "assistant",
      text: "已完成检查：\n\n1. 前端由桌面端 Host 通过 web.asset 按需吐出并缓存；\n2. 侧栏在手机上以滑出抽屉呈现；\n3. 远程图片直接走 Starlink asset 帧。\n",
    },
    {
      id: 3,
      type: "turn",
      totalTokens: 1200,
      costUsd: 0.01,
    },
  ],
};

let tabFixture;
function handleMockCommand(cmd, payload) {
  const result = tabFixture?.(cmd, payload);
  if (result !== undefined) return result;
  switch (cmd) {
    case "get_settings":
      return mockSettings;
    case "get_status":
      return { connected: true, agent: "lyra" };
    case "get_backend_availability":
      return { lyra: true, antigravity: false };
    case "get_relay_status":
      return { enabled: false, connected: false, server: "", name: "office-pc" };
    case "get_relay_peers":
    case "get_relay_inbox":
    case "list_roaming_folders":
    case "get_roaming_folders":
    case "get_logs":
    case "get_achievements":
    case "list_slash_commands":
    case "list_skills":
    case "list_achievements":
    case "list_scheduled_tasks":
    case "list_vault":
    case "list_worktrees":
      return [];
    case "scratch_dir":
      return "D:/tmp/__nova_scratch__";
    case "list_projects":
      return [{ path: "D:/code/demo-project", name: "demo-project", exists: true }];
    case "list_threads":
      return [demoThreadMeta];
    case "load_threads":
      return [[demoThreadMeta], [demoThreadFull]];
    case "get_thread":
    case "get_thread_view":
      return demoThreadFull;
    case "get_thread_items":
      return demoThreadFull.items;
    case "get_model_options":
      return {
        models: [{ id: "demo/model-a", name: "Demo Model A", group: "Demo" }],
        modes: [],
        defaultModel: "demo/model-a",
      };
    case "get_models":
    case "list_models":
      return {
        lyra: {
          models: [{ id: "demo/model-a", name: "Demo Model A", group: "Demo" }],
          modes: [],
          defaultModel: "demo/model-a",
        },
      };
    case "list_codex_accounts":
    case "list_antigravity_accounts":
      return { accounts: [], activeAccountId: null };
    case "delegate_snapshot":
    case "get_delegate_snapshot":
      return { configs: {}, presets: [], activities: [] };
    case "list_workspace_directory":
      return {
        entries: [
          { name: "README.md", path: "README.md", directory: false },
          { name: "src", path: "src", directory: true },
        ],
        truncated: false,
      };
    case "preview_workspace_file":
      return {
        path: payload?.path || "README.md",
        kind: "markdown",
        text: "# Demo Project\n\nStarlink pure-relay mobile preview works!",
        size: 56,
        data: null,
      };
    case "check_update":
      return { hasUpdate: false, staged: false, version: "0.1.807" };
    case "get_time_machine_timeline":
    case "price_session":
    case "get_exclusive_identity":
      return null;
    case "layout_cmd":
      return { active: "", layouts: [], presets: [] };
    default:
      return null;
  }
}

function readDistWebAsset(rawPath) {
  let clean = String(rawPath || "").split(/[?#]/)[0].replace(/^\/+/, "");
  if (!clean || clean.endsWith("/")) clean += "index.html";
  const resolved = path.resolve(distDir, clean);
  if (!resolved.startsWith(distDir + path.sep) || !fs.existsSync(resolved) || fs.statSync(resolved).isDirectory()) {
    return null;
  }
  const bytes = fs.readFileSync(resolved);
  const ext = path.extname(resolved).toLowerCase();
  return {
    path: clean,
    mime: MIME_BY_EXT[ext] || "application/octet-stream",
    immutable: clean.startsWith("assets/"),
    bytes,
  };
}

const calls = [];
let assetRequested = 0;
let webAssetRequested = 0;

// Optional loopback Go relay with a dedicated test account.
const relayServer = process.env.TEST_RELAY_PORT ? null : createStarlinkRelayServer({ hostToken: "mobile-test-token" });
if (relayServer) await new Promise((resolve) => relayServer.listen(0, "127.0.0.1", resolve));
const relayPort = relayServer?.address().port ?? Number(process.env.TEST_RELAY_PORT);
const resources = [];
const pairingCode = "sl1_" + crypto.randomUUID().replaceAll("-", "");
const buildVersion = "mobile-" + Date.now();
const clients = new Set();
const lanIP = process.env.TEST_RELAY_LAN_IP;
if (lanIP) {
  assert.ok(!relayServer && net.isIPv4(lanIP) && Object.values(os.networkInterfaces()).flat()
    .some(n => n.address === lanIP && !n.internal), "Use a local isolated test relay");
}
const relayIP = lanIP || "127.0.0.1";
const baseUrl = `http://${relayIP}:${relayPort}`;
const sessionCookie = c => c.name === "starlink_token" || c.name.startsWith("starlink_tokensl-lan-");

// 模拟桌面端 Nova Host 接入纯中转站 `/v2/starlink/host`。
const connectHost = (device = "A", code = pairingCode, delayAsset) => new Promise((resolve, reject) => {
  const socket = net.connect({ host: relayIP, port: relayPort });
  const wsKey = crypto.randomBytes(16).toString("base64");
  let headerBuf = Buffer.alloc(0);
  socket.on("error", reject);
  socket.once("close", () => reject(new Error("Host registration failed")));
  socket.on("connect", () => {
    socket.write([
      `GET /v2/starlink/host HTTP/1.1`,
      `Host: ${relayIP}:${relayPort}`,
      `Upgrade: websocket`,
      `Connection: Upgrade`,
      `Sec-WebSocket-Key: ${wsKey}`,
      `Sec-WebSocket-Version: 13`,
      `Authorization: Bearer mobile-test-token`,
      `X-Relay-Device: mobile-test-host-${device}`,
      `X-Starlink-Pairing: ${code}`,
      `X-Relay-Version: ${buildVersion}`,
      `X-Relay-Name-Encoded: ${encodeURIComponent("Office-PC")}`,
      "",
      "",
    ].join("\r\n"));
  });
  const onData = (chunk) => {
    headerBuf = Buffer.concat([headerBuf, chunk]);
    const marker = headerBuf.indexOf("\r\n\r\n");
    if (marker < 0) return;
    socket.off("data", onData);
    const trailing = headerBuf.subarray(marker + 4);
    const ws = attachWsStream(socket, trailing, {
      maskedSend: true,
      onFrame(frame) {
        if (frame.op === "host.ready") {
          resolve(socket);
          return;
        }
        if (frame.op === "client.open") clients.add(frame.clientId);
        if (frame.op === "web.asset") {
          resources.push(frame.path);
          webAssetRequested += 1;
          // Both Hosts use the same build version and URLs but distinct bytes.
          const asset = frame.path === "assets/shared.css"
            ? { path: frame.path, immutable: true, mime: "text/css", bytes: Buffer.from(":root{--host:" + device + "}") }
            : readDistWebAsset(frame.path);
          if (asset?.path === "index.html") {
            asset.bytes = Buffer.from(asset.bytes.toString().replace("<head>", '<head><meta name="test-host" content="' + device + '">'));
          }
          if (asset) {
            const send = () => ws.send({
              op: "web.asset.res",
              id: frame.id,
              ok: true,
              path: asset.path,
              mime: asset.mime,
              immutable: asset.immutable,
              version: buildVersion,
              dataBase64: asset.bytes.toString("base64"),
            });
            const delay = delayAsset?.(frame.path);
            if (delay) void delay.then(() => { if (!socket.destroyed) send(); });
            else send();
          } else {
            ws.send({
              op: "web.asset.res",
              id: frame.id,
              ok: false,
              status: 404,
              error: `not found: ${frame.path}`,
            });
          }
          return;
        }
        if (frame.op === "invoke") {
          try {
            calls.push([frame.cmd, frame.payload]);
            const result = device === "B" && frame.cmd === "get_settings"
              ? { ...mockSettings, theme: "ink-light" }
              : device === "B" && frame.cmd === "list_threads"
              ? [{ ...demoThreadMeta, title: "Only on machine B" }]
              : handleMockCommand(frame.cmd, frame.payload);
            ws.send({
              op: "invoke.res",
              clientId: frame.clientId,
              id: frame.id,
              ok: true,
              kind: "json",
              data: JSON.stringify(result),
            });
          } catch (err) {
            ws.send({
              op: "invoke.res",
              clientId: frame.clientId,
              id: frame.id,
              ok: false,
              error: String(err),
            });
          }
        } else if (frame.op === "asset") {
          assetRequested += 1;
          ws.send({
            op: "asset.res",
            clientId: frame.clientId,
            id: frame.id,
            ok: true,
            mime: "image/png",
            dataBase64: DEMO_PNG_BASE64,
          });
        }
      },
    });
  };
  socket.on("data", onData);
});

async function testHostIsolation(context) {
  const otherCode = "sl1_" + crypto.randomBytes(16).toString("hex");
  const second = await connectHost("B", otherCode);
  const a = await context.newPage();
  const b = await context.newPage();
  const entry = baseUrl + "/starlink/";
  const urls = [];
  const diagnostics = [];
  for (const page of [a,b]) {
    page.setDefaultTimeout(12000);
    page.on("response", res => {
      if (res.status() >= 400 || res.request().isNavigationRequest()) {
        diagnostics.push([res.status(),new URL(res.url()).pathname]);
      }
    });
    page.on("pageerror", err => diagnostics.push(err.name));
    page.on("request", req => urls.push(req.url()));
    page.on("websocket", ws => urls.push(ws.url()));
  }
  // A returning browser may restore the last thread instead of showing Home.
  const ready = page => page.locator(".home-composer:visible, .chat-foot textarea.composer-input:visible").first().waitFor();
  const select = async (page, code) => {
    await page.locator('input[name="token"]').fill(code);
    await page.getByRole("button",{name:"连接目标机"}).click();
    await ready(page);
  };
  const verify = async (page, device) => {
    assert.equal(await page.locator('meta[name="test-host"]').getAttribute("content"),device);
    const theme = device === "B" ? "ink-light" : "ink-dark";
    await page.waitForFunction(t => document.documentElement.dataset.theme === t, theme);
    const values=await page.evaluate(async () => {
      const read = async () => {
        const r=await fetch("./assets/shared.css",{cache:"no-store"});
        return [r.headers.get("X-Starlink-Cache"),await r.text()];
      };
      return [await read(),await read()];
    });
    assert.equal(values[1][0],"HIT");
    for (const [,body] of values) assert.equal(body,":root{--host:"+device+"}");
  };
  try {
    await a.goto(entry+"#token="+pairingCode,{waitUntil:"commit"});
    await ready(a);
    await b.goto(entry);
    await select(b,otherCode);
    const origins = [a,b].map(p => new URL(p.url()).origin);
    assert.notEqual(origins[0],origins[1]);
    await verify(a,"A");
    await verify(b,"B");
    await a.evaluate(() => localStorage.setItem("isolation-probe","A"));
    assert.equal(await b.evaluate(() => localStorage.getItem("isolation-probe")), null);
    assert.ok(urls.every(u => !u.includes(pairingCode) && !u.includes(otherCode) && !/[?&](token|ticket)=/.test(u)));
    const cookies=(await context.cookies()).filter(sessionCookie);
    assert.equal(cookies.length,2);
    assert.ok(cookies.every(c=>c.httpOnly && !c.domain.startsWith(".") && c.value!==pairingCode && c.value!==otherCode));
    if (lanIP) {
      for (const tab of [a, b]) {
        assert.equal((await context.cookies(tab.url())).filter(sessionCookie).length, 1);
        assert.equal(await tab.evaluate(() => document.cookie.includes("starlink_token")), false);
      }
      assert.equal((await context.cookies(entry)).filter(sessionCookie).length, 0);
      // The paired A page and a third-party page must not use B's credentials.
      const third = await context.newPage();
      await third.route("http://third.invalid/", route => route.fulfill({ contentType: "text/html", body: "<!doctype html>" }));
      await third.goto("http://third.invalid/");
      for (const tab of [a, third]) {
        const result = await tab.evaluate(async target => {
          const check = new URL("../v2/starlink/check", target);
          const ws = new URL("../v2/starlink/client", target);
          ws.protocol = "ws:";
          const readable = await fetch(check, { credentials: "include" }).then(() => true, () => false);
          const opened = await new Promise(resolve => {
            const socket = new WebSocket(ws);
            socket.onopen = () => { socket.close(); resolve(true); };
            socket.onerror = () => resolve(false);
          });
          return [readable, opened];
        }, b.url());
        assert.deepEqual(result, [false, false]);
      }
      await third.close();
      console.log("PASS LAN cookie paths, third-party and sibling HTTP / WS rejected");
    }
    await a.getByRole("button",{name:"打开导航",exact:true}).click();
    await a.locator('.rail-btn[aria-label="设置"]').click();
    await a.locator(".settings-tab").getByText("Starlink",{exact:true}).click();
    await a.getByRole("button",{name:"切换目标机",exact:true}).click();
    await select(a,otherCode);
    assert.equal(new URL(a.url()).origin,origins[1]);
    await verify(a,"B");
    await b.getByRole("button",{name:"全部会话",exact:true}).click();
    await b.getByText("Only on machine B",{exact:true}).first().waitFor();
    console.log("PASS two isolated Hosts, same build and account, QR/manual, CSS cache, storage, data and A to B switch");
  } catch (error) {
    console.error("Host isolation", diagnostics);
    throw error;
  } finally {
    await a.close();
    await b.close();
    second.destroy();
  }
}

const publicPort = Number(process.env.TEST_PUBLIC_PORT);
if (process.env.TEST_PUBLIC_PORT) {
  assert.ok(!relayServer && Number.isInteger(publicPort) && publicPort > 0 && publicPort <= 65535);
}
let hostSocket = await connectHost();
const browser = await chromium.launch({
  headless: true,
  args: publicPort ? ["--no-proxy-server", "--host-resolver-rules=MAP relay.example 127.0.0.1"] : lanIP ? ["--no-proxy-server"] : [],
  executablePath: process.env.TEST_BROWSER || process.env.CHROME_BIN,
  channel: process.env.PLAYWRIGHT_CHANNEL,
});

try {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    isMobile: true,
  });
  const page = await context.newPage();
  const pageErrors = [];
  const failedUrls = [];
  page.on("response", (res) => {
    if (res.status() >= 400) failedUrls.push(`${res.status()} ${new URL(res.url()).pathname}`);
  });
  page.on("pageerror", (error) => pageErrors.push(error.stack || error.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") pageErrors.push(`[console.error] ${msg.text()}`);
  });

  // 1) 未带 Cookie 访问 `/starlink/`：直接返回中转站内置 20 行 Token 登录壳，无横向溢出。
  await page.goto(`${baseUrl}/starlink/`, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await page.locator('form[action="./login"] input[name="token"]').waitFor({ state: "visible", timeout: 10_000 });
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= 390), "内置登录壳无横向溢出");

  page.setDefaultTimeout(12000);
  const snapshot = async (name) => {
    if (!process.env.TEST_OUTPUT_DIR) return;
    fs.mkdirSync(process.env.TEST_OUTPUT_DIR, { recursive: true });
    await page.screenshot({ path: path.join(process.env.TEST_OUTPUT_DIR, "starlink-" + name + ".png") });
  };
  try {
    // 从新文档扫码，避免同页 hash 导航跳过登录壳初始化。
    await page.addInitScript(() => {
      const order = window.novaMountOrder = [];
      new MutationObserver(() => {
        for (const selector of [".home-composer", ".sky-backdrop"]) {
          if (document.querySelector(selector) && !order.includes(selector)) order.push(selector);
        }
      }).observe(document, {childList: true, subtree: true});
    });
    await page.goto("about:blank");
    await page.goto(`${baseUrl}/starlink/#token=${pairingCode}`, { waitUntil: "commit" });
    await page.locator(".mobile-bar").waitFor();
    await page.locator(".home-composer").waitFor();
    if (lanIP) {
      const target = new URL(page.url());
      assert.equal(target.hostname, lanIP);
      assert.notEqual(target.origin, baseUrl);
      assert.equal(target.pathname, `/sl-lan-${relayPort}-${target.port}/starlink/`);
      assert.ok(await page.evaluate(() => !isSecureContext && typeof crypto.randomUUID === "function" &&
        /^[a-f0-9-]{36}$/.test(crypto.randomUUID())));
    } else if (relayServer) assert.equal(page.url(), baseUrl + "/starlink/");
    else {
      assert.match(new URL(page.url()).hostname, /^sl-[a-f0-9]{32}\.localhost$/);
      assert.equal(new URL(page.url()).pathname, "/starlink/");
      assert.ok(!page.url().includes(pairingCode));
    }
    assert.ok(webAssetRequested > 1);
    await page.waitForFunction(() => document.querySelector(".sky-backdrop")?.width >= innerWidth);
    assert.deepEqual(await page.evaluate(() => window.novaMountOrder), [".home-composer", ".sky-backdrop"]);
    assert.equal(resources.some(p => /(?:FateHome|Shinjuku)-.*js|\.webp$/i.test(p)), false);
    console.log("PASS composer before sky, no inactive theme assets", resources.length);
    assert.ok((await context.cookies()).some(c => sessionCookie(c) && c.httpOnly));
    assert.equal(await page.evaluate(code => JSON.stringify(localStorage).includes(code), pairingCode), false);
    for (const width of [320, 390]) {
      await page.setViewportSize({ width, height: 844 });
      const send = await page.locator(".home-composer .composer-btn.send").boundingBox();
      assert.ok(send && send.x >= 0 && send.x + send.width <= width + 1, "发送按钮应落在视口内");
      assert.equal(await page.locator(".titlebar-window-controls").isVisible(), false);
      const atlas = await page.locator(".atlas-toggle").boundingBox();
      const themes = await page.locator(".atlas-intro .home-theme-picker").boundingBox();
      assert.ok(atlas && themes && atlas.x + atlas.width <= themes.x, "观星入口与主题切换不重叠");
      await snapshot("home-" + width);
    }
    await page.getByRole("button", { name: "全部会话", exact: true }).click();
    await page.locator(".session-manager-row").first().waitFor();
    await snapshot("sessions");
    await page.locator(".session-manager-row .session-search-recent-main").first().click();
    await page.locator(".chat-foot .composer").waitFor();
    await page.waitForFunction(() => Array.from(document.querySelectorAll(".chat img")).some(i => i.naturalWidth === 1));
    assert.ok(assetRequested > 0);
    assert.ok(calls.some(([cmd, payload]) => cmd === "report_activity" && payload.threadId === demoThreadMeta.id));
    const input = page.locator(".chat-foot textarea.composer-input").first();
    await input.fill("保留草稿");
    await input.press("Enter");
    assert.equal(await input.inputValue(), "保留草稿\n");
    const actions = await page.locator(".ht-user-actions").first().boundingBox();
    assert.ok(actions && actions.x >= 0 && actions.x + actions.width <= 390);
    await snapshot("chat");
    if (!relayServer) {
      const prior = calls.length;
      hostSocket.destroy();
      await new Promise(resolve => setTimeout(resolve, 300));
      hostSocket = await connectHost();
      await page.waitForFunction(() => !document.body.innerText.includes("正在重连"));
      for (let i = 0; i < 60 && !calls.slice(prior).some(([cmd]) => cmd === "report_activity"); i++) {
        await page.waitForTimeout(100);
      }
      assert.equal(clients.size, 2);
      assert.ok(calls.slice(prior).some(([cmd]) => cmd === "report_activity"));
      assert.equal(await input.inputValue(), "保留草稿\n");
      console.log("PASS Host restart with fresh client ID, activity recovery, retained draft");
    }
    await page.getByRole("button", { name: "打开工作区", exact: true }).click();
    await page.locator(".global-right-dock .workspace-panel").waitFor();
    const workspace = page.locator(".global-right-dock .workspace-panel");
    await workspace.getByRole("button", { name: "文件", exact: true }).click();
    await workspace.getByRole("treeitem", { name: "README.md", exact: true }).click();
    await workspace.getByRole("heading", { name: "Demo Project" }).waitFor();
    assert.equal(await workspace.locator(".workspace-picker").count(), 0);
    await snapshot("workspace");
    await page.getByText("返回会话", { exact: true }).click();
    await page.getByRole("button", { name: "打开工作区", exact: true }).click();
    await workspace.getByRole("heading", { name: "Demo Project" }).waitFor();
    await page.getByText("返回会话", { exact: true }).click();
    await page.getByRole("button", { name: "打开导航", exact: true }).click();
    await snapshot("nav");
    await page.locator('.rail-btn[aria-label="设置"]').click();
    await page.locator(".settings-tab").getByText("Starlink", { exact: true }).click();
    await page.locator(".starlink-card.on").waitFor();
    await snapshot("settings");
    if (!relayServer) {
      await page.locator(".settings-tab").getByText("外观", { exact: true }).click();
      await page.locator('.theme-series-card[data-series="shinjuku"]').click();
      await page.locator('.sj-stage[data-phase="idle"], .sj-stage[data-phase="playing"]').first().waitFor({state:"attached"});
      assert.ok(resources.some(p => /Shinjuku-.*js/.test(p)) && resources.some(p => p.endsWith(".webp")));
      await page.locator('.theme-series-card[data-series="classic"]').click();
      await page.locator(".sj-stage").waitFor({state:"detached"});
      console.log("PASS switching to Shinjuku loads artwork and renders the stage on demand");
    }
    await page.locator(".settings-modal > .modal-head button").click();
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.locator(".mobile-bar").waitFor({ state: "hidden" });
    await page.locator(".sidebar-rail").waitFor();
    assert.equal(await input.inputValue(), "保留草稿\n");
    await snapshot("wide");
    if (relayServer || process.env.TEST_MOBILE_TABS === "1") {
      tabFixture = tabFixtures(mockSettings, demoThreadMeta, demoThreadFull);
      for (const width of [360, 390]) await testMobileTabs(page, width, snapshot);
      tabFixture = undefined;
    }
    if (!relayServer) {
      await page.setViewportSize({width: 390, height: 844});
      await page.getByRole("button", {name:"打开导航", exact:true}).click();
      await page.locator('.rail-btn[aria-label="设置"]').click();
      await page.locator(".settings-tab").getByText("Starlink", {exact:true}).click();
      await page.getByRole("button", {name:"断开连接", exact:true}).click();
      await page.locator('form[action="./login"]').waitFor();
      assert.equal((await context.cookies()).some(sessionCookie), false);
      const after = calls.length;
      await page.waitForTimeout(1500);
      assert.equal(calls.length, after);
      console.log("PASS logout stops calls and clears cookie");
      await testHostIsolation(context);
      if (publicPort) {
        const { testPublic } = await import("./starlink-public.test.mjs");
        await testPublic(browser, publicPort, connectHost, pairingCode);
      }
    }
    assert.deepEqual(pageErrors.filter(msg => !msg.startsWith("[console.error]")), []);
    console.log("PASS Starlink QR / mobile sessions / image / workspace / settings / wide-screen draft");
  } catch (error) {
    await snapshot("failure");
    console.error({ pageErrors, failedUrls, commands: calls.map(([cmd]) => cmd).slice(-40) });
    console.error((await page.locator("body").innerText()).slice(0, 600));
    throw error;
  }
} finally {
  await browser.close();
  hostSocket.destroy();
  relayServer?.closeAllConnections();
  relayServer?.close();
}
