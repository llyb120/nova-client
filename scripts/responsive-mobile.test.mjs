// 端到端真浏览器测试（纯中转架构）：
//   - 服务端 `createStarlinkRelayServer` 零静态文件部署；
//   - 模拟桌面端 Host 接入 `/v2/starlink/host`，通过 `web.asset` 按需吐出真实 `dist/` 前端产物，同时响应 `invoke` 与 `asset`；
//   - 手机视口（390x844）验证未登录壳页 -> 扫码 `/starlink/?token=...` 种 HttpOnly Cookie 跳回 `/starlink/` -> Cookie 自动建连 WS
//     -> 抽屉导航、对话页、远程图片、工作区、设置页 -> 切回桌面视口（1280x800）。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import path from "node:path";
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

function handleMockCommand(cmd, payload) {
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

let assetRequested = 0;
let webAssetRequested = 0;

const relayServer = createStarlinkRelayServer();
await new Promise((resolve) => relayServer.listen(0, "127.0.0.1", resolve));
const relayPort = relayServer.address().port;
const baseUrl = `http://127.0.0.1:${relayPort}`;

// 模拟桌面端 Nova Host 接入纯中转站 `/v2/starlink/host`。
const hostSocket = await new Promise((resolve, reject) => {
  const socket = net.connect({ host: "127.0.0.1", port: relayPort });
  const wsKey = crypto.randomBytes(16).toString("base64");
  let headerBuf = Buffer.alloc(0);
  socket.on("error", reject);
  socket.on("connect", () => {
    socket.write([
      `GET /v2/starlink/host HTTP/1.1`,
      `Host: 127.0.0.1:${relayPort}`,
      `Upgrade: websocket`,
      `Connection: Upgrade`,
      `Sec-WebSocket-Key: ${wsKey}`,
      `Sec-WebSocket-Version: 13`,
      `Authorization: Bearer mobile-test-token`,
      `X-Relay-Version: 0.1.807`,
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
        if (frame.op === "web.asset") {
          webAssetRequested += 1;
          const asset = readDistWebAsset(frame.path);
          if (asset) {
            ws.send({
              op: "web.asset.res",
              id: frame.id,
              ok: true,
              path: asset.path,
              mime: asset.mime,
              immutable: asset.immutable,
              version: "0.1.807",
              dataBase64: asset.bytes.toString("base64"),
            });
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
            const result = handleMockCommand(frame.cmd, frame.payload);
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

const browser = await chromium.launch({
  headless: true,
  channel: process.env.PLAYWRIGHT_CHANNEL ?? "msedge",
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
    if (res.status() >= 400) failedUrls.push(`${res.status()} ${res.url()}`);
  });
  page.on("pageerror", (error) => pageErrors.push(error.stack || error.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") pageErrors.push(`[console.error] ${msg.text()}`);
  });

  // 1) 未带 Cookie 访问 `/starlink/`：直接返回中转站内置 20 行 Token 登录壳，无横向溢出。
  await page.goto(`${baseUrl}/starlink/`, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await page.locator('form[action="./login"] input[name="token"]').waitFor({ state: "visible", timeout: 10_000 });
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= 390), "内置登录壳无横向溢出");

  // 2) 模拟手机扫码 `/starlink/?token=mobile-test-token`：
  //    中转站写 HttpOnly Cookie -> 302 跳转 `/starlink/`（剥离 URL token）-> 通过 Host `web.asset` 吐出真实前端
  //    -> 页面凭 Cookie 自动直连 `/v2/starlink/client` 进入主界面！
  await page.goto(`${baseUrl}/starlink/?token=mobile-test-token`, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await page.locator(".window-titlebar").waitFor({ state: "visible", timeout: 15_000 });
  await page.locator(".home-composer").waitFor({ state: "visible", timeout: 15_000 });

  assert.ok(!page.url().includes("token="), `扫码重定向后地址栏不应残留 token：${page.url()}`);
  assert.ok(webAssetRequested >= 2, `前端资源应经 Host web.asset 拉取，当前次数=${webAssetRequested}`);
  assert.equal(await page.evaluate(() => document.documentElement.dataset.mobile), "1");
  assert.equal(await page.evaluate(() => document.documentElement.dataset.web), "1");

  // 验证手机首页布局：无桌面窗口三键、侧栏 0px 占位、无横向溢出、不暴露 token 到 localStorage。
  const homeMetrics = await page.evaluate(() => {
    const winCtrls = document.querySelector(".titlebar-window-controls");
    const shell = document.querySelector(".sidebar-shell");
    const navBtn = document.querySelector(".mobile-nav-btn");
    const sendBtn = document.querySelector(".composer-btn.send");
    const attachBtn = document.querySelector(".composer-btn.attach");
    const input = document.querySelector(".home-composer .composer-input");
    const hasPlainToken = Object.values(localStorage).some((v) => String(v).includes("mobile-test-token"));
    return {
      scrollWidth: document.documentElement.scrollWidth,
      winCtrlsDisplay: winCtrls ? getComputedStyle(winCtrls).display : "none",
      shellWidth: shell ? shell.getBoundingClientRect().width : -1,
      navBtnVisible: !!navBtn && navBtn.getBoundingClientRect().width >= 36,
      sendRight: sendBtn ? sendBtn.getBoundingClientRect().right : 999,
      attachVisible: !!attachBtn && attachBtn.getBoundingClientRect().width >= 32,
      inputFontSize: input ? parseFloat(getComputedStyle(input).fontSize) : 0,
      hasPlainToken,
    };
  });
  assert.ok(homeMetrics.scrollWidth <= 390, `手机首页横向溢出：${homeMetrics.scrollWidth}`);
  assert.equal(homeMetrics.winCtrlsDisplay, "none", "Web 模式隐藏原生窗口三键");
  assert.equal(homeMetrics.shellWidth, 0, `手机端收起态侧栏占位应为 0px (errors: ${pageErrors.join("; ")})`);
  assert.equal(homeMetrics.navBtnVisible, true, "手机顶栏显示汉堡菜单按钮");
  assert.equal(homeMetrics.attachVisible, true, "手机输入框显示附件选择按钮");
  assert.ok(homeMetrics.sendRight <= 390, "发送按钮不超出手机屏幕右边界");
  assert.ok(homeMetrics.inputFontSize >= 16, `输入字号应 >=16px 防 iOS 缩放，当前 ${homeMetrics.inputFontSize}`);
  assert.equal(homeMetrics.hasPlainToken, false, "Cookie 模式下 localStorage 不应明文存 token");

  // 3) 刷新页面验证纯中转缓存命中：同版本不重复向 Host 拉取已缓存前端文件。
  const hitsBeforeReload = webAssetRequested;
  await page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 });
  await page.locator(".home-composer").waitFor({ state: "visible", timeout: 15_000 });
  assert.equal(webAssetRequested, hitsBeforeReload, "二次加载应全部命中中转站 (version, path) 缓存");

  // 4) 点顶栏菜单按钮打开滑出抽屉 -> 点选历史会话后自动收起抽屉进入对话页。
  await page.locator(".mobile-nav-btn").click();
  await page.locator(".mobile-drawer-backdrop").waitFor({ state: "visible" });
  const drawerBox = await page.locator("#main-sidebar").boundingBox();
  assert.ok(drawerBox && drawerBox.width >= 260 && drawerBox.width <= 340, "移动端抽屉宽度合理");

  await page.locator(".thread-item").first().click();
  await page.locator(".mobile-drawer-backdrop").waitFor({ state: "hidden" });
  await page.locator(".chat-foot .composer").waitFor({ state: "visible" });

  // 验证对话页无溢出、远程图片经 WS asset 帧成功渲染。
  await page.waitForFunction(() => {
    const img = document.querySelector(".ht-bubble-images img");
    return !!img && img.complete && img.naturalWidth === 1;
  }, { timeout: 10_000 });
  assert.ok(assetRequested >= 1, "目标机图片应通过 Starlink WS asset 帧拉取成功");
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= 390), "手机对话页无横向溢出");

  // 5) 打开右侧工作区面板：移动端全屏铺满 390px 宽度。
  await page.getByRole("button", { name: "打开右侧栏" }).click();
  await page.locator(".workspace-panel").waitFor({ state: "visible" });
  const wsBox = await page.locator(".workspace-panel").boundingBox();
  assert.ok(wsBox && Math.abs(wsBox.width - 390) <= 2, `移动端工作区应全宽显示，当前 ${wsBox?.width}`);
  await page.getByRole("button", { name: "关闭文件面板" }).click();
  await page.locator(".workspace-panel").waitFor({ state: "hidden" });

  // 6) 打开设置弹窗：移动端全屏铺满，页签单行横滑不换行堆叠。
  await page.locator(".mobile-nav-btn").click();
  await page.locator(".sidebar-foot .settings-btn", { hasText: "设置" }).click();
  await page.locator(".settings-modal").waitFor({ state: "visible" });
  const settingsMetrics = await page.evaluate(() => {
    const modal = document.querySelector(".settings-modal").getBoundingClientRect();
    const tabs = document.querySelector(".settings-tabs");
    return {
      modalWidth: modal.width,
      tabsHeight: tabs.getBoundingClientRect().height,
      tabsWrap: getComputedStyle(tabs).flexWrap,
    };
  });
  assert.ok(Math.abs(settingsMetrics.modalWidth - 390) <= 2, `设置页应全宽铺满，当前 ${settingsMetrics.modalWidth}`);
  assert.equal(settingsMetrics.tabsWrap, "nowrap", "移动端设置页签应单行横滑");
  assert.ok(settingsMetrics.tabsHeight <= 64, `设置页签高度应保持单行，当前 ${settingsMetrics.tabsHeight}`);

  // 7) 切回桌面视口 1280x800：自动切回桌面常驻侧栏布局。
  await page.locator(".settings-modal .modal-head .icon-btn").click();
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.waitForFunction(() => document.documentElement.dataset.mobile !== "1");
  const desktopSidebarWidth = await page.locator("#main-sidebar").evaluate((el) => el.getBoundingClientRect().width);
  assert.ok(desktopSidebarWidth >= 240, `切回桌面宽度后侧栏应恢复展开，当前 ${desktopSidebarWidth}`);

  assert.deepEqual(pageErrors, [], `运行期间不应有未捕获异常：${pageErrors.join("\n")} (4xx/5xx: ${failedUrls.join(", ")})`);
  console.log("Pure-Relay responsive mobile & Web Starlink E2E checks passed (390x844 mobile + 1280x800 desktop).");
} finally {
  await browser.close();
  hostSocket.destroy();
  relayServer.closeAllConnections?.();
  relayServer.close();
}
