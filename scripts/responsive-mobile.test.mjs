// 端到端真浏览器测试：使用真实 dist-web 构建产物 + starlink-web-server 桥接 + 真实模拟 Starlink Host WS，
// 在手机视口（390x844）与桌面视口（1280x800）完整验证连接页、抽屉导航、对话/输入区、工作区、设置页与远程图片通道。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import zlib from "node:zlib";
import { chromium } from "playwright-core";
import { createStarlinkWebServer } from "./starlink-web-server.mjs";

const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const distWebDir = path.resolve("dist-web");
assert.ok(fs.existsSync(path.join(distWebDir, "index.html")), "请先执行 npm run build:web 构建 dist-web/");

// 1x1 蓝色 PNG 用于验证 Starlink WS asset 图片帧加载。
const DEMO_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

function encodeServerWsFrame(opcode, payloadBuf) {
  const len = payloadBuf.length;
  let header;
  if (len < 126) {
    header = Buffer.from([0x80 | opcode, len]);
  } else if (len < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payloadBuf]);
}

function sendStarlinkJson(socket, obj) {
  const raw = Buffer.from(JSON.stringify(obj), "utf8");
  if (raw.length >= 1024) {
    socket.write(encodeServerWsFrame(0x2, zlib.gzipSync(raw)));
  } else {
    socket.write(encodeServerWsFrame(0x1, raw));
  }
}

function attachWsFrameReader(socket, onMessage) {
  let buf = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length >= 2) {
      const opcode = buf[0] & 0x0f;
      const masked = (buf[1] & 0x80) !== 0;
      let payloadLen = buf[1] & 0x7f;
      let offset = 2;
      if (payloadLen === 126) {
        if (buf.length < 4) return;
        payloadLen = buf.readUInt16BE(2);
        offset = 4;
      } else if (payloadLen === 127) {
        if (buf.length < 10) return;
        payloadLen = Number(buf.readBigUInt64BE(2));
        offset = 10;
      }
      const maskOffset = offset;
      if (masked) offset += 4;
      if (buf.length < offset + payloadLen) return;
      const payload = Buffer.from(buf.subarray(offset, offset + payloadLen));
      if (masked) {
        const mask = buf.subarray(maskOffset, maskOffset + 4);
        for (let i = 0; i < payload.length; i += 1) payload[i] ^= mask[i & 3];
      }
      buf = buf.subarray(offset + payloadLen);
      if (opcode === 0x8) {
        socket.end();
        return;
      }
      if (opcode === 0x9) {
        socket.write(encodeServerWsFrame(0xa, payload));
        continue;
      }
      if (opcode === 0x1 || opcode === 0x2) {
        const text = opcode === 0x2 && payload[0] === 0x1f && payload[1] === 0x8b
          ? zlib.gunzipSync(payload).toString("utf8")
          : payload.toString("utf8");
        onMessage(JSON.parse(text));
      }
    }
  });
}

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
  title: "移动端 Starlink 响应式验收会话",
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
      text: "帮我检查一下 Starlink 移动端页面效果",
      images: [{ name: "shot.png", mimeType: "image/png", uri: "file:///tmp/demo.png" }],
    },
    {
      id: 2,
      type: "assistant",
      text: "已完成检查：\n\n1. 顶栏自适应单行显示；\n2. 侧栏在手机上以滑出抽屉呈现；\n3. 远程图片直接走 Starlink asset 帧。\n",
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
        text: "# Demo Project\n\nStarlink mobile preview works!",
        size: 48,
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

let assetRequested = 0;

const openSockets = new Set();
const upstream = http.createServer((_req, res) => {
  res.writeHead(404);
  res.end();
});
upstream.on("upgrade", (req, socket) => {
  openSockets.add(socket);
  socket.on("close", () => openSockets.delete(socket));
  if (req.headers.authorization !== "Bearer mobile-test-token") {
    socket.end("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
    return;
  }
  const accept = crypto.createHash("sha1").update(String(req.headers["sec-websocket-key"]) + WS_GUID).digest("base64");
  socket.write(
    `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );
  sendStarlinkJson(socket, { op: "ready", hostName: "Office-PC", hostVersion: "0.1.807" });

  attachWsFrameReader(socket, (frame) => {
    if (frame.op === "invoke") {
      try {
        const result = handleMockCommand(frame.cmd, frame.payload);
        sendStarlinkJson(socket, {
          op: "invoke.res",
          id: frame.id,
          ok: true,
          kind: "json",
          data: JSON.stringify(result),
        });
      } catch (err) {
        sendStarlinkJson(socket, { op: "invoke.res", id: frame.id, ok: false, error: String(err) });
      }
    } else if (frame.op === "asset") {
      assetRequested += 1;
      sendStarlinkJson(socket, {
        op: "asset.res",
        id: frame.id,
        ok: true,
        mime: "image/png",
        dataBase64: DEMO_PNG_BASE64,
      });
    }
  });
});

await new Promise((resolve) => upstream.listen(0, "127.0.0.1", resolve));
const upstreamUrl = `http://127.0.0.1:${upstream.address().port}`;
const webServer = createStarlinkWebServer({ distDir: distWebDir, upstream: upstreamUrl });
await new Promise((resolve) => webServer.listen(0, "127.0.0.1", resolve));
const baseUrl = `http://127.0.0.1:${webServer.address().port}`;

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
  page.on("pageerror", (error) => pageErrors.push(error.stack || error.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") pageErrors.push(`[console.error] ${msg.text()}`);
  });

  // 1) 手机打开 Starlink Web，默认进入连接引导页（不依赖 Tauri）。
  await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await page.locator(".sl-connect-card").waitFor({ state: "visible", timeout: 15_000 });
  assert.equal(await page.evaluate(() => document.documentElement.dataset.mobile), "1");
  assert.equal(await page.evaluate(() => document.documentElement.dataset.web), "1");
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= 390), "连接页无横向溢出");

  // 2) 填写 Token 并连接目标机 -> 无需整页刷新无缝进入主界面。
  await page.locator('.sl-connect-token-row input').fill("mobile-test-token");
  await page.locator(".sl-connect-submit").click();
  await page.locator(".window-titlebar").waitFor({ state: "visible", timeout: 15_000 });
  await page.locator(".home-composer").waitFor({ state: "visible", timeout: 15_000 });

  // 验证手机首页布局：无桌面窗口三键、侧栏 0px 占位、无横向溢出。
  const homeMetrics = await page.evaluate(() => {
    const winCtrls = document.querySelector(".titlebar-window-controls");
    const shell = document.querySelector(".sidebar-shell");
    const navBtn = document.querySelector(".mobile-nav-btn");
    const sendBtn = document.querySelector(".composer-btn.send");
    const attachBtn = document.querySelector(".composer-btn.attach");
    const input = document.querySelector(".home-composer .composer-input");
    return {
      scrollWidth: document.documentElement.scrollWidth,
      winCtrlsDisplay: winCtrls ? getComputedStyle(winCtrls).display : "none",
      shellWidth: shell ? shell.getBoundingClientRect().width : -1,
      navBtnVisible: !!navBtn && navBtn.getBoundingClientRect().width >= 36,
      sendRight: sendBtn ? sendBtn.getBoundingClientRect().right : 999,
      attachVisible: !!attachBtn && attachBtn.getBoundingClientRect().width >= 32,
      inputFontSize: input ? parseFloat(getComputedStyle(input).fontSize) : 0,
    };
  });
  assert.ok(homeMetrics.scrollWidth <= 390, `手机首页横向溢出：${homeMetrics.scrollWidth}`);
  assert.equal(homeMetrics.winCtrlsDisplay, "none", "Web 模式隐藏原生窗口三键");
  assert.equal(homeMetrics.shellWidth, 0, `手机端收起态侧栏占位应为 0px (errors: ${pageErrors.join("; ")})`);
  assert.equal(homeMetrics.navBtnVisible, true, "手机顶栏显示汉堡菜单按钮");
  assert.equal(homeMetrics.attachVisible, true, "手机输入框显示附件选择按钮");
  assert.ok(homeMetrics.sendRight <= 390, "发送按钮不超出手机屏幕右边界");
  assert.ok(homeMetrics.inputFontSize >= 16, `输入字号应 >=16px 防 iOS 缩放，当前 ${homeMetrics.inputFontSize}`);

  // 3) 点顶栏菜单按钮打开滑出抽屉 -> 点选历史会话后自动收起抽屉进入对话页。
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

  // 4) 打开右侧工作区面板：移动端全屏铺满 390px 宽度，点文件后自动收起目录树进入预览。
  await page.getByRole("button", { name: "打开右侧栏" }).click();
  await page.locator(".workspace-panel").waitFor({ state: "visible" });
  const wsBox = await page.locator(".workspace-panel").boundingBox();
  assert.ok(wsBox && Math.abs(wsBox.width - 390) <= 2, `移动端工作区应全宽显示，当前 ${wsBox?.width}`);
  await page.getByRole("button", { name: "关闭文件面板" }).click();
  await page.locator(".workspace-panel").waitFor({ state: "hidden" });

  // 5) 打开设置弹窗：移动端全屏铺满，页签单行横滑不换行堆叠。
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

  // 切回桌面视口 1280x800：自动切回桌面常驻侧栏布局。
  await page.locator(".settings-modal .modal-head .icon-btn").click();
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.waitForFunction(() => document.documentElement.dataset.mobile !== "1");
  const desktopSidebarWidth = await page.locator("#main-sidebar").evaluate((el) => el.getBoundingClientRect().width);
  assert.ok(desktopSidebarWidth >= 240, `切回桌面宽度后侧栏应恢复展开，当前 ${desktopSidebarWidth}`);

  assert.deepEqual(pageErrors, [], `运行期间不应有未捕获异常：${pageErrors.join("\n")}`);
  console.log("Responsive mobile & Web Starlink E2E checks passed (390x844 mobile + 1280x800 desktop).");
} finally {
  await browser.close();
  for (const s of openSockets) s.destroy();
  webServer.closeAllConnections?.();
  upstream.closeAllConnections?.();
  webServer.close();
  upstream.close();
}
