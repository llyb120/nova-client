// 端到端真浏览器测试（纯中转架构）：
//   - 服务端 `createStarlinkRelayServer` 零静态文件部署；
//   - 模拟桌面端 Host 接入 `/v2/starlink/host`，通过 `web.asset` 按需吐出真实 `dist/` 前端产物，同时响应 `invoke` 与 `asset`；
//   - 手机视口（390x844）验证未登录壳页 -> 扫码 `/starlink/#token=...` 种 HttpOnly Cookie 跳回 `/starlink/` -> Cookie 自动建连 WS
//     -> 抽屉导航、对话页、远程图片、工作区、设置页 -> 切回桌面视口（1280x800）。
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { chromium } from "playwright-core";
import { checkJeanneBattle, testJeanneAtlas } from "./jeanne-battle.mjs";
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
  lyraScheduler: "ctf",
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

const restoredThreads = [
  demoThreadMeta,
  { ...demoThreadMeta, id: "thread-mobile-2", title: "跨分屏恢复 · 很长的标题 " + "分支验收记录".repeat(6) },
  { ...demoThreadMeta, id: "thread-mobile-3", title: "第三个会话" },
];
let workbookData;
let listedThreads = [demoThreadMeta];
let windowTabs = null;
let failWindowRead = false;
let dropEditAck = false;
let liveTerminals = [];
let busyCli = false;
let customCliTurns = null;
let customCliState = null;
let detachPty;
let snapshotDelay = 0;
let rejectResumeFor = "";
let beforeHostResume = null;
let mockResumeStarts = 0;
let exitPty;
let invalidateWindowTabs;
let progressItems;
let emitProgress;
let holdProgressRead;
const longHistory = Array.from({ length: 12 }, (_, i) => [
  { id: 3 * i + 1, type: "user", text: `第 ${i + 1} 轮检查` },
  { id: 3 * i + 2, type: "assistant", text: "请保留切换前正在阅读的轮次和段落。".repeat(7) },
  { id: 3 * i + 3, type: "turn", totalTokens: 1200, costUsd: 0.01 },
]).flat();
const threadItems = id => id === "progress" ? progressItems
  : id === "desktop-stage"
  ? [{ id: 1, type: "user", text: "仅出现在目标机子阶段的内容" }]
  : id === restoredThreads[1].id ? longHistory : demoThreadFull.items;
let browserTabs = ["页面一", "页面二", "页面三"].map((title, i) => ({ title, tag: "tab-" + (i + 1) }));
let legacyBots = [{ id: "host-bot", name: "配对助手", body: "目标机历史" },
  { id: "second-bot", name: "第二助手", body: "第二段聊天" }];
let otherBots = [{ id: "host-bot", name: "另一目标机助手", body: "另一目标机正文" }];
let nativeBrainApproval;
const nativeBrainId = "paired-bot-native-brain";
let rejectedBotRead = "";
let rejectedBotIndex = false;
let holdBotReply;
const mockCreateTickets=new Map();
function handleMockCommand(cmd, payload, device) {
  switch (cmd) {
    case "get_host_window_tabs":
      if (device === "B" && windowTabs?.personalBotIndex) {
        return { ...windowTabs, source: "bot-host-B", editSession: "phone-B" };
      }
      if (failWindowRead) throw new Error("Host read failed");
      return windowTabs;
    case "host_bot_request": {
      assert.equal(payload.session, device === "B" ? "phone-B" : windowTabs.editSession);
      const { kind, revision } = payload.action;
      const list = device === "B" ? otherBots : legacyBots;
      const index = list.map(({ id, name }) => ({ id, name }));
      if (kind === "index") {
        assert.equal(windowTabs.personalBotIndex, true);
        if (rejectedBotIndex) throw Error("Synthetic directory error");
        return index;
      }
      const createScope=JSON.stringify([device,payload.session]);
      if(kind==="prepare_create"){
        assert.equal(windowTabs.personalBotCreateGrants,true,"old Host must not receive grant RPC");
        const id=crypto.randomUUID();
        mockCreateTickets.set(id,createScope);
        return id;
      }
      if(kind==="cancel_create"){
        if(mockCreateTickets.get(payload.action.request)===createScope)mockCreateTickets.delete(payload.action.request);
        return null;
      }
      if (kind === "create") {
        const { name, request } = payload.action;
        const existing=list.find(b=>b.id===request);
        if(existing&&existing.name===name)return request;
        assert.equal(mockCreateTickets.get(request),createScope,"the UI must use the Host-prepared grant");
        mockCreateTickets.delete(request);
        assert.ok(!list.some(b => b.id === request));
        list.push({ id: request, name, body: "网页新建正文" });
        return request;
      }
      if (kind === "send") return true; // Host receipt; tests count writes at the real relay boundary.
      if (kind === "approval") {
        assert.deepEqual([device, payload.action.id, payload.action.task], ["A", "host-bot", nativeBrainId]);
        return nativeBrainApproval ? [nativeBrainApproval] : [];
      }
      if (kind === "memory") return { items: [{key:"时区", value:"测试地区", scope:"", kind:"fact", version:1}], more:false };
      assert.equal(kind, "read");
      if (rejectedBotRead && rejectedBotRead === payload.action.id) throw Error("Synthetic read error");
      const entry = list.find(b => b.id === payload.action.id) ?? list[0];
      const brain = device === "A" && entry?.id === "host-bot" && entry.padded;
      const waiting = brain && nativeBrainApproval ? [nativeBrainId] : [];
      if (!entry || (revision === 1 && entry.id === payload.action.id)) return { index, waiting };
      const lines = entry.padded ? Array.from({length:24}, (_,i) => ({
        id:"history-"+i, role:"assistant", text:"长聊天第 " + i + " 条。".repeat(40),
      })) : [];
      lines.push({id:"host-line", role:"assistant", text:entry.body});
      return { index, waiting, lineCount:lines.length, taskCursor:0, bot: {
        id:entry.id, name:entry.name, revision:1, remember:true, tasks:[],
        ...(brain ? { brainThreadId:nativeBrainId } : {}),
        lines,
      }};
    }
    case "edit_host_window_tab": {
      const { action, rootId, threadId, window, session, revision, source } = payload;
      assert.deepEqual([window, session, revision, source],
        ["main", windowTabs.editSession, windowTabs.revision, windowTabs.source]);
      const tabs = windowTabs.tabs.slice();
      const tab = tabs.find(t => t.rootId === rootId);
      if (action.kind === "resumeTerminal") {
        assert.equal(tab.threadId, threadId);
        if (rejectResumeFor && rejectResumeFor === threadId) throw Error("原 CLI 会话存档不可用");
        beforeHostResume?.(threadId);
        if (!liveTerminals.some(t => t.threadId === threadId)) {
          mockResumeStarts++;
          liveTerminals.push({ id: "restored-pty", threadId, cliKind: action.mode, running: false });
        }
        return null;
      }
      if (action.kind === "open") {
        assert.ok(!tab);
        tabs.push({ rootId, threadId, pinned: false });
      } else if (action.kind === "move") {
        tabs.splice(tabs.indexOf(tab), 1);
        tabs.splice(tabs.findIndex(t => t.rootId === action.anchor) + Number(action.after), 0, tab);
      } else if (action.kind === "pin") {
        tab.pinned = action.pinned;
        tabs.sort((a, b) => Number(b.pinned) - Number(a.pinned));
      } else {
        assert.equal(action.kind, "close");
        assert.ok(!tab.pinned);
        tabs.splice(tabs.indexOf(tab), 1);
      }
      windowTabs = { ...windowTabs, revision: revision + 1, tabs };
      if (dropEditAck) {
        dropEditAck = false;
        throw new Error("Synthetic lost acknowledgement");
      }
      return null;
    }
    case "close_host_window_tab": {
      const tab = windowTabs.tabs.find(t => t.rootId === payload.rootId);
      if (!tab || tab.pinned || !windowTabs.canClose) throw new Error("protected tab");
      const { source, window, revision } = windowTabs;
      assert.deepEqual(payload, { source, window, revision, rootId: tab.rootId, threadId: tab.threadId });
      const tabs = windowTabs.tabs.filter(t => t !== tab);
      windowTabs = { ...windowTabs, tabs, revision: revision + 1,
        current: windowTabs.current === tab.threadId ? tabs[0]?.threadId ?? null : windowTabs.current };
      return null;
    }
    case "starlink_ping":
      return true;
    case "create_terminal_thread": {
      const id = "created-cli-" + Date.now();
      const created = {
        ...demoThreadMeta,
        id,
        title: payload.title || "反重力 CLI",
        cwd: payload.cwd || demoThreadMeta.cwd,
        terminalThread: true,
        terminalConfig: payload.terminalConfig ?? { mode: "antigravity" },
        running: false,
      };
      listedThreads = [created, ...listedThreads];
      return created;
    }
    case "terminal_create": {
      const thread = listedThreads.find(t => t.id === payload.threadId);
      const cliKind = thread?.terminalConfig?.mode === "antigravity"
        ? "antigravity"
        : thread?.terminalConfig?.mode === "codex"
          ? "codex"
          : thread?.terminalConfig?.mode === "devin"
            ? "devin"
            : undefined;
      return {
        sessionId: payload.id,
        viewerId: 1,
        primary: true,
        altScreen: cliKind === "antigravity" || cliKind === "codex",
        cliKind,
        reused: false,
        cols: payload.cols ?? 104,
        rows: payload.rows ?? 30,
      };
    }
    case "save_terminal_attachments":
      return (payload.attachments ?? []).map((att, idx) => {
        if (!att?.data) return null;
        return `C:\\Users\\Host\\AppData\\Local\\Temp\\Nova-attachments\\t-${idx}\\${att.name}`;
      }).filter(Boolean);
    case "terminal_paste_agy_images":
      return { pastedPaths: payload.paths ?? [], fallbackPaths: [] };
    case "terminal_write_prompt":
      return null;
    case "terminal_runtime_snapshot":
      if (snapshotDelay > 0) { snapshotDelay--; return []; }
      return liveTerminals;
    case "terminal_attach":
      return { sessionId: payload.id, viewerId: 7, primary: false, altScreen: false, cols: 80, rows: 24 };
    case "get_terminal_cli_state":
      if (customCliState) return customCliState;
      return busyCli ? { phase: "working", coordinatorBusy: true, hasSwarm: true, subagentCount: 2, taskCount: 2 } : null;
    case "get_agy_terminal_swarm":
      return busyCli ? {
        title: "Planner and Validator 长名称", activeWorkers: 2, totalWorkers: 2, postCount: 15,
        members: ["Planner", "Validator"].map(name => ({
          name, role: name, state: "working", task: "正在核对" + "LongEnglishTextPayload".repeat(8), isAux: false,
        })),
      } : null;
    case "get_agy_terminal_turns":
      if (customCliTurns) return customCliTurns;
      if (busyCli) return Array.from({ length: 4 }, (_, i) => ({
        index: i, prompt: "验证长标题、任务进度与终端重连 " + (i + 1), promptTimestamp: Date.now() - 7000 + i * 500,
        response: i === 3 ? null : "已核对。正在检查移动端布局。",
      }));
      return [{ index: 0, prompt: "已保存的问题", promptTimestamp: 100, response: "保留下来的回答", responseTimestamp: 200 }];
    case "get_settings":
      return mockSettings;
    case "set_settings":
      mockSettings.headlessBrowserEnabled = payload.settings.headlessBrowserEnabled;
      return null;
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
      return listedThreads;
    case "load_threads":
      return [[demoThreadMeta], [demoThreadFull]];
    case "create_thread":
      return { ...demoThreadMeta, id: "http-new", items: [] };
    case "get_thread":
    case "get_thread_view":
      return { ...(listedThreads.find(t => t.id === payload.threadId) ?? demoThreadMeta), items: threadItems(payload.threadId) };
    case "headless_browser_view":
      return { running: true, tabs: browserTabs, tabTag: payload.tabTag || "tab-3" };
    case "headless_browser_close_tab":
      browserTabs = browserTabs.filter(t => t.tag !== payload.tabTag);
      return null;
    case "get_thread_items":
      return threadItems(payload.threadId);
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
          { name: "使用说明与交付记录-第二次验收.md", path: "使用说明与交付记录-第二次验收.md", directory: false },
          ...(workbookData ? [{ name: "fixture.xlsx", path: "fixture.xlsx", directory: false }] : []),
          { name: "README.md", path: "README.md", directory: false },
          { name: "src", path: "src", directory: true },
        ],
        truncated: false,
      };
    case "preview_workspace_file":
      if (payload.path === "fixture.xlsx") return { path: payload.path, kind: "spreadsheet", text: null, data: workbookData, size: Buffer.byteLength(workbookData, "base64") };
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
const pairingCode = "sl1_" + crypto.randomBytes(16).toString("hex");
const buildVersion = "mobile-" + Date.now();
const clients = new Set();
const baseUrl = `http://127.0.0.1:${relayPort}`;

// 模拟桌面端 Nova Host 接入纯中转站 `/v2/starlink/host`。
const connectHost = (device = "A", code = pairingCode, version = buildVersion, port = relayPort) => new Promise((resolve, reject) => {
  const socket = net.connect({ host: "127.0.0.1", port });
  const wsKey = crypto.randomBytes(16).toString("base64");
  let headerBuf = Buffer.alloc(0);
  socket.on("error", reject);
  socket.once("close", () => reject(new Error("Host registration failed")));
  socket.on("connect", () => {
    socket.write([
      `GET /v2/starlink/host HTTP/1.1`,
      `Host: 127.0.0.1:${port}`,
      `Upgrade: websocket`,
      `Connection: Upgrade`,
      `Sec-WebSocket-Key: ${wsKey}`,
      `Sec-WebSocket-Version: 13`,
      `Authorization: Bearer mobile-test-token`,
      `X-Relay-Device: mobile-test-host-${device}`,
      `X-Starlink-Pairing: ${code}`,
      `X-Relay-Version: ${version}`,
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
            ws.send({
              op: "web.asset.res",
              id: frame.id,
              ok: true,
              path: asset.path,
              mime: asset.mime,
              immutable: asset.immutable,
              version,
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
            calls.push([frame.cmd, frame.payload]);
            if (frame.cmd === "get_host_window_tabs" && device === "A") {
              emitProgress = (event, payload) => ws.send({ op: "event", event, payload, clientId: frame.clientId });
              invalidateWindowTabs = () => ws.send({
                op: "event", event: "window-tabs:changed", clientId: frame.clientId, id: 1,
                // Untrusted event data must never replace the Host's reply.
                payload: { ...windowTabs, revision: 999, tabs: [], current: null },
              });
            }
            const result = device === "B" && frame.cmd === "get_settings"
              ? { ...mockSettings, theme: "ink-light" }
              : device === "B" && frame.cmd === "list_threads"
              ? [{ ...demoThreadMeta, title: "Only on machine B" }]
              : handleMockCommand(frame.cmd, frame.payload, device);
            const reply = () => ws.send({
              op: "invoke.res",
              clientId: frame.clientId,
              id: frame.id,
              ok: true,
              kind: "json",
              data: JSON.stringify(result),
            });
            if (frame.cmd === "get_thread_view" && frame.payload.threadId === "progress" && holdProgressRead?.(reply)) { /* controlled reconnect snapshot */ }
            else if (frame.cmd === "host_bot_request" && holdBotReply?.(device, frame.payload.action, reply)) { /* released by the fixture */ }
            else if (frame.cmd === "headless_browser_control") setTimeout(reply, 650);
            else if (frame.cmd === "headless_browser_view" && frame.payload.tabTag === "tab-1") setTimeout(reply, 250);
            else reply();
            if (frame.cmd === "terminal_create" || frame.cmd === "terminal_attach") {
              // 合成 PTY 就绪回显，测试不启动任何 CLI 或模型。
              const channel = {
                op: "channel", clientId: frame.clientId, kind: "json",
                chId: Number(frame.payload.onEvent.replace("__CHANNEL__:", "")),
              };
              let nextIdx = 1;
              ws.send({ ...channel, index: 0,
                data: { type: "data", data: [...Buffer.from(frame.cmd === "terminal_create" ? "PTY READY\r\n" : "HOST PTY\r\n")] },
              });
              detachPty = () => ws.send({ ...channel, index: nextIdx++, data: { type: "detached", message: "后台输出积压" } });
              exitPty = () => ws.send({ ...channel, index: nextIdx++, data: { type: "exit", code: 0 } });
              if (frame.cmd === "terminal_create" && result?.cliKind === "antigravity") {
                setTimeout(() => {
                  ws.send({
                    op: "event",
                    clientId: frame.clientId,
                    event: "terminal:agy-state",
                    payload: { threadId: frame.payload.threadId, sessionId: frame.payload.id, state: "idle" },
                  });
                }, 80);
              }
            }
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
    const cookies=(await context.cookies()).filter(c => c.name.endsWith("starlink_token"));
    assert.equal(cookies.length,2);
    assert.ok(cookies.every(c=>c.httpOnly && !c.domain.startsWith(".") && c.value!==pairingCode && c.value!==otherCode));
    await a.getByRole("button",{name:"打开导航",exact:true}).click();
    await a.locator('.rail-btn[aria-label="设置"]').click();
    await a.locator(".settings-tab").getByText("Starlink",{exact:true}).click();
    await a.getByRole("button",{name:"切换目标机",exact:true}).click();
    await select(a,otherCode);
    assert.equal(new URL(a.url()).origin,origins[1]);
    await verify(a,"B");
    await b.getByRole("button",{name:"搜索会话",exact:true}).click();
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

const hostLayout = (source, revision, open, active) => ({
  version: 1, source, window: "main", revision, current: active?.id ?? null,
  tabs: open.map(t => ({ rootId: t.id, threadId: t.id, pinned: !!t.pinned })),
});

// A paired browser may have an old two-column layout for this exact target.
// Neither a missing desktop nor a failed read may turn those into Host tabs.
async function testRestoredTabs(page, snapshot) {
  const [a, b, c] = restoredThreads;
  listedThreads = restoredThreads;
  mockSettings.headlessBrowserEnabled = true;
  await page.evaluate(([a, b, c]) => {
    localStorage.setItem("fd:sessionTabs", JSON.stringify([a, b, c]));
    localStorage.setItem("fd:activeSessionTab", b);
    localStorage.setItem("fd:paneColumns:v1", JSON.stringify({
      focusedColumnId: "right",
      columns: [
        { id: "left", size: .5, tabIds: [a], activeTabId: a, activeThreadId: a },
        { id: "right", size: .5, tabIds: [b, c], activeTabId: b, activeThreadId: b },
      ],
    }));
  }, restoredThreads.map(t => t.id));
  await page.setViewportSize({ width: 360, height: 780 });
  await page.reload();
  const button = name => page.getByRole("button", { name, exact: true });
  const tabs = button("已打开标签");
  const input = page.locator(".pane-column.is-focused .chat-foot textarea.composer-input");
  const current = async thread => {
    await page.locator(`.pane-column.is-focused [data-pane-thread-id="${thread.id}"]`).waitFor();
    assert.equal(await page.locator(".pane-column:visible").count(), 1);
    assert.equal(await page.locator(".pane-titlebar:visible").count(), 0);
    assert.equal(await page.locator(".mobile-title strong").innerText(), thread.title);
  };
  const pick = async thread => {
    await tabs.tap();
    await page.locator(".mobile-tab-main").filter({ hasText: thread.title }).tap();
    await current(thread);
  };
  await page.locator(".home-composer").waitFor();
  await page.setViewportSize({ width: 1280, height: 800 });
  await button("目标机未提供窗口标签").waitFor();
  assert.equal(await page.locator(".session-tab[data-tab-id]").count(), 0);
  await page.setViewportSize({ width: 360, height: 780 });
  await tabs.tap();
  await page.getByText("目标机未提供窗口标签", { exact: true }).waitFor();
  assert.equal(await page.locator(".mobile-tab-main").count(), 0);
  assert.equal(await page.locator("[data-pane-thread-id]").count(), 0);
  failWindowRead = true;
  await button("重新读取标签").tap();
  await page.getByText("无法读取目标机标签", { exact: true }).waitFor();
  assert.equal(await page.locator(".mobile-tab-main").count(), 0);
  failWindowRead = false;
  windowTabs = hostLayout("desktop", 1, [a, b, c], b);
  await button("重新读取标签").tap();
  await current(b);
  await page.locator(".mobile-tab-main").filter({ hasText: b.title }).tap();
  console.log("PASS absent or unavailable snapshots never restore phone tabs, retry selects the Host");
  await input.fill("草稿 B");
  await page.locator(".mobile-options-trigger").tap();
  await page.locator(".mobile-composer-options .sel .pill").first().tap();
  await page.locator(".sel-pop.portal").waitFor();
  await page.goBack();
  await page.locator(".sel-pop.portal").waitFor({ state: "hidden" });
  await page.locator(".mobile-chat-sheet").waitFor();
  await page.goBack();
  await page.locator(".mobile-chat-sheet").waitFor({ state: "hidden" });
  assert.equal(await input.inputValue(), "草稿 B");
  const transcript = page.locator(".pane-column.is-focused .html-transcript");
  const readingPosition = () => transcript.evaluate(el => {
    const top = el.getBoundingClientRect().top;
    return [...el.querySelectorAll("[data-group-index]")]
      .map(row => [row.dataset.groupIndex, Math.round(row.getBoundingClientRect().top - top)])
      .filter(([, inset]) => inset <= 32).at(-1);
  });
  await page.waitForFunction(() => document.querySelector(".pane-column.is-focused .html-transcript")?.scrollTop > 1400);
  await transcript.evaluate(el => { el.scrollTop = 900; });
  await page.waitForTimeout(300);
  const anchor = await readingPosition();
  assert.ok(anchor && Number(anchor[0]) > 0);
  await pick(a);
  await input.fill("草稿 A");
  await pick(b);
  await page.waitForTimeout(300);
  assert.deepEqual(await readingPosition(), anchor, "切回目标机标签时应保留阅读位置");
  await pick(c);
  await input.fill("草稿 C");
  await pick(a);
  assert.equal(await input.inputValue(), "草稿 A");
  await pick(b);
  assert.equal(await input.inputValue(), "草稿 B");
  await page.waitForTimeout(300);
  assert.deepEqual(await readingPosition(), anchor, "同列切换会话再返回时应保留阅读位置");
  await input.focus();
  const editor = await input.elementHandle();
  for (const [width, height] of [[360, 420], [844, 390], [1280, 800], [390, 844]]) {
    await page.setViewportSize({ width, height });
    await page.waitForFunction(w => innerWidth === w && !!document.documentElement.dataset.mobile === (w !== 1280), width);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.ok(await editor.evaluate(el => el === document.activeElement && el.getBoundingClientRect().bottom <= innerHeight));
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    assert.equal(await page.locator(".pane-column:visible").count(), 1);
  }
  await tabs.tap();
  assert.equal(await page.locator(".mobile-tab-main").count(), 3);
  assert.ok((await page.locator(".mobile-tab-main[aria-current=true]").innerText()).includes(b.title));
  await snapshot("restored");
  await button("当前标签操作").tap();
  await page.locator(".tab-ctx-menu").waitFor();
  await page.goBack();
  await page.locator(".tab-ctx-menu").waitFor({ state: "hidden" });
  await tabs.tap();
  assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  windowTabs = hostLayout("desktop", 2, [b, c], b);
  invalidateWindowTabs();
  await page.locator(".mobile-tab-main").filter({hasText:a.title}).waitFor({state:"hidden"});
  await page.goBack();
  await current(b);
  assert.equal(await input.inputValue(), "草稿 B");

  await button("打开工作区").tap();
  const workspace = page.locator(".global-right-dock .workspace-panel");
  const file = async name => {
    await workspace.getByRole("button", { name: "文件", exact: true }).tap();
    await workspace.getByRole("treeitem", { name, exact: true }).tap();
    await workspace.getByRole("tab", { name, selected: true }).waitFor();
  };
  await file("README.md");
  await button("编辑").tap();
  const code = workspace.locator(".cm-content[contenteditable=true]");
  await code.focus();
  await page.keyboard.insertText("项目草稿");
  await file("使用说明与交付记录-第二次验收.md");
  await workspace.getByRole("tab", { name: "README.md" }).tap();
  assert.match(await code.innerText(), /项目草稿/);
  await button("关闭 README.md").tap();
  await page.getByRole("alertdialog").waitFor();
  await page.goBack();
  await page.getByRole("alertdialog").waitFor({state: "hidden"});
  await button("工具").tap();
  await button("浏览器").tap();
  const browserTabs = workspace.locator(".browser-tab");
  await browserTabs.nth(2).waitFor();
  assert.ok(await workspace.getByRole("tab", { name: "页面三", selected: true }).isVisible());
  // 第一页快照晚到，也不能把最后一次选择覆盖回去。
  await browserTabs.first().tap();
  await browserTabs.nth(1).tap();
  await workspace.getByRole("tab", { name: "页面二", selected: true }).waitFor();
  await button("开始操作").tap();
  await button("上滚").tap();
  await button("下滚").tap();
  await browserTabs.first().tap();
  await workspace.getByRole("tab", { name: "页面一", selected: true }).waitFor();
  for (let i = 0; i < 50 && calls.filter(([cmd]) => cmd === "headless_browser_control").length < 2; i++) await page.waitForTimeout(50);
  const controls = calls.filter(([cmd]) => cmd === "headless_browser_control");
  assert.deepEqual(controls.map(([,args]) => [args.threadId, args.tabTag]), [[b.id, "tab-2"], [b.id, "tab-2"]]);
  await button("关闭标签页 页面一").tap();
  await browserTabs.nth(2).waitFor({ state: "detached" });
  await button("返回会话").tap();
  await tabs.tap();
  windowTabs = hostLayout("desktop", 3, [c], c);
  invalidateWindowTabs();
  await page.goBack();
  await current(c);
  assert.equal(await input.inputValue(), "草稿 C");
  await input.fill("发送到 C");
  await page.locator(".pane-column.is-focused .composer-btn.send").tap();
  for (let i = 0; i < 50 && !calls.some(([cmd]) => cmd === "send_prompt"); i++) await page.waitForTimeout(50);
  assert.equal(calls.find(([cmd]) => cmd === "send_prompt")?.[1].threadId, c.id);
  assert.equal(calls.some(([cmd]) => cmd === "delete_thread"), false);
  assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("fd:sessionTabs"))), [a.id, b.id, c.id]);
  console.log("PASS mirrored tabs / drafts / scroll / file edits / Back / browser target / prompt target");
}

// A real window is authoritative even when the same phone previously used
// this target in headless mode. History remains accessible outside the strip.
async function testHostWindowTabs(page) {
  const [a, b, c] = restoredThreads;
  const make = (revision, open, active) => hostLayout("main-1", revision, open.map(t => ({ ...t, pinned: t.id === b.id })), active);
  const update = (revision, open, active) => {
    windowTabs = make(revision, open, active);
    invalidateWindowTabs();
  };
  const rows = page.locator(".mobile-tab-main strong");
  const show = () => page.getByRole("button", { name: "已打开标签", exact: true }).tap();
  const current = t => page.locator(`.pane-column.is-focused [data-pane-thread-id="${t.id}"]`).waitFor();
  const expectList = async (...threads) => {
    await page.waitForFunction(titles =>
      JSON.stringify([...document.querySelectorAll(".mobile-tab-main strong")].map(el => el.innerText)) === JSON.stringify(titles),
      threads.map(t => t.title));
    assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  };
  const before = calls.length;
  const stage = { ...a, id: "desktop-stage", title: "目标机所选阶段", parentThreadId: a.id };
  listedThreads = [...restoredThreads, stage];
  windowTabs = make(1, [b, a], a);
  await page.reload();
  await current(a);
  await show();
  await expectList(b, a);
  await rows.first().tap();
  await current(b);
  const input = page.locator(".pane-column.is-focused .chat-foot textarea.composer-input");
  await input.fill("只在手机");
  await show();
  update(3, [b, c, a], c);
  await expectList(b, c, a);
  update(2, [a], a);
  await page.waitForTimeout(180);
  await expectList(b, c, a);
  assert.equal(await input.inputValue(), "只在手机");
  windowTabs = make(4, [a, c], c);
  windowTabs.tabs[0].threadId = stage.id;
  invalidateWindowTabs();
  await expectList(stage, c);
  await current(c);
  await rows.first().tap();
  await current(stage);
  await page.locator(".pane-column.is-focused .html-transcript").filter({ hasText: "仅出现在目标机子阶段的内容" }).waitFor();
  assert.ok(calls.slice(before).some(([cmd, args]) => ["get_thread", "get_thread_view"].includes(cmd) && args.threadId === stage.id));
  update(5, [], null);
  await page.locator(".home-composer").waitFor();
  await show();
  await page.getByText("当前没有已打开的会话标签", { exact: true }).waitFor();
  assert.equal(await page.locator(".mobile-tab-main").count(), 0);
  assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("fd:sessionTabs"))), [a.id, b.id, c.id]);
  assert.equal(calls.slice(before).some(([cmd]) => ["starlink_publish_window_tabs", "delete_thread", "create_thread"].includes(cmd)), false);
  windowTabs = null;
  invalidateWindowTabs();
  await page.getByText("目标机未提供窗口标签", { exact: true }).waitFor();
  console.log("PASS desktop tabs override phone storage, preserve independent selection, ignore stale revisions and follow close");
}

// Only normal transcript items already shown in Nova. No provider or raw event payloads.
async function testMobileProgress(page) {
  const live = { ...demoThreadMeta, id: "progress", title: "进度示例", running: true };
  const other = restoredThreads[2];
  listedThreads = [live, other];
  windowTabs = hostLayout("progress-demo", 1, listedThreads, live);
  const items = [{ id: 1, type: "user", text: "检查目录" }];
  progressItems = items;
  // Close only the client socket; retain the live document and real IPC bridge.
  await page.addInitScript(() => {
    const NativeWebSocket = window.WebSocket;
    const sockets = new Set();
    window.dropProgressTransport = () => { for (const ws of sockets) ws.close(4001, "simulated connection loss"); };
    window.WebSocket = class extends NativeWebSocket {
      constructor(...args) {
        super(...args);
        if (new URL(this.url).pathname === "/v2/starlink/client") {
          sockets.add(this);
          this.addEventListener("close", () => sockets.delete(this), { once: true });
        }
      }
    };
  });
  await page.reload();
  const turn = page.locator(".html-turn").last();
  const body = turn.locator(".ht-thought-body");
  const fold = turn.locator(".ht-process-fold");
  await turn.getByRole("status").filter({ hasText: "处理中…" }).waitFor();
  const emit = op => emitProgress("acp:update", { threadId: live.id, op });
  const thought = { id: 2, type: "thought", text: "思考中…" };
  items.push(thought);
  emit({ t: "upsert", item: thought });
  await fold.filter({ hasText: "思考中…" }).waitFor();
  const summary = "进度摘要：已核对目录。";
  thought.text = summary;
  emit({ t: "upsert", item: thought });
  await fold.filter({ hasText: "思考过程" }).filter({ hasText: summary }).waitFor();
  await fold.tap();
  await body.filter({ hasText: summary }).waitFor();
  const delta = "已核对第二项。";
  thought.text += delta;
  emit({ t: "delta", itemId: thought.id, text: delta });
  await body.filter({ hasText: delta }).waitFor();
  await fold.tap();
  await body.waitFor({ state: "hidden" });
  const select = async t => {
    await page.getByRole("button", { name: "已打开标签", exact: true }).tap();
    await page.locator(".mobile-tab-main").filter({ hasText: t.title }).tap();
    await page.locator(`[data-pane-thread-id="${t.id}"]`).waitFor();
  };
  await select(other);
  thought.text += "切换后继续。";
  await select(live);
  await turn.locator(".ht-live-preview").filter({ hasText: "切换后继续。" }).waitFor();
  // Exercise incremental answer text and tool updates in the same production renderer.
  const output = { id: 4, type: "assistant", text: "检查" };
  for (const item of [
    { id: 3, type: "tool", kind: "read", title: "检查文件", toolCallId: "test", status: "in_progress", locations: [], content: [] },
    output,
  ]) { items.push(item); emit({ t: "upsert", item }); }
  for (const text of ["**完", "成**。"]) { output.text += text; emit({ t: "delta", itemId: output.id, text }); }
  await turn.locator(".ht-assistant strong").filter({ hasText: "完成" }).waitFor();
  // Live, no turn-finished event. 2,200 chars are below the size guard but
  // would take over 2.7 s at the old max reveal rate (0.8 chars/ms).
  const slowTail = "x".repeat(2200) + "流式同步标记";
  output.text += slowTail; emit({ t: "delta", itemId: output.id, text: slowTail });
  await turn.locator(".ht-assistant").filter({ hasText: "流式同步标记" }).waitFor({ timeout: 2000 });
  for (const item of [
    { id: 3, type: "tool", kind: "read", title: "检查文件", toolCallId: "test", status: "completed", locations: [], content: [] },
    { id: 5, type: "turn", durationMs: 2300 },
  ]) {
    const index = items.findIndex(existing => existing.id === item.id);
    if (index < 0) items.push(item); else items[index] = item;
    emit({ t: "upsert", item });
  }
  live.running = false;
  emitProgress("acp:turn", { threadId: live.id, running: false });
  for (const history of [false, true]) {
    if (history) await page.reload();
    const finished = turn.locator(".ht-turn-fold").filter({ hasText: "思考过程" });
    await finished.waitFor();
    assert.equal(await body.count(), 0);
    await finished.tap();
    assert.equal(await body.count(), 0, "opening the turn must not expand every nested thought");
    await fold.tap();
    const thoughtButton = turn.locator(".ht-thought-fold");
    await thoughtButton.waitFor();
    assert.equal(await thoughtButton.getAttribute("aria-expanded"), "false");
    await thoughtButton.tap();
    await body.filter({ hasText: summary }).waitFor();
    if (history) {
      const until = async fn => {
        const end = Date.now() + 12_000;
        while (!await fn()) { assert.ok(Date.now() < end, "same-target reconnect timed out"); await new Promise(r => setTimeout(r, 25)); }
      };
      let release;
      output.text += "已校准。"; // only in the reconnect snapshot, not a prior event
      holdProgressRead = reply => { release = reply; return true; };
      try {
        await page.evaluate(() => window.dropProgressTransport());
        await until(() => release);
        assert.equal(await thoughtButton.getAttribute("aria-expanded"), "true", "same-host reconnect keeps explicit disclosure");
        assert.equal(await turn.locator(".ht-assistant strong").textContent(), "完成");
        holdProgressRead = undefined; release();
        await turn.locator(".ht-assistant").filter({ hasText: "已校准。" }).waitFor();
        // A subsequent event proves the reconnected socket is live.
        output.text += "重连后。"; emit({ t: "delta", itemId: output.id, text: "重连后。" });
        await turn.locator(".ht-assistant").filter({ hasText: "重连后。" }).waitFor();
        for (const width of [1280, 390]) {
          await page.setViewportSize({ width, height: 844 });
          assert.equal(await thoughtButton.getAttribute("aria-expanded"), "true");
          assert.equal(await turn.locator(".ht-assistant").count(), 1);
        }
      } finally { holdProgressRead = undefined; }
    }
    await thoughtButton.tap();
    await fold.tap();
    await finished.tap();
    await body.waitFor({ state: "hidden" });
    await turn.locator(".ht-assistant").filter({ hasText: "检查完成。" }).waitFor();
  }
  progressItems = undefined;
  console.log("PASS mobile progress / nested disclosure / streaming Markdown / completed history / same-target reconnect");
}

// A browser Back may skip history created before the first interaction. A trusted Escape
// exercises Chromium's CloseWatcher path (Android system Back still needs device testing).
async function testPassiveClose(page) {
  const cdp = await page.context().newCDPSession(page);
  try {
    // Normal page.evaluate can itself activate the document, hiding the problem.
    const read = async () => (await cdp.send("Runtime.evaluate", {
      expression: `({ supported: typeof CloseWatcher === "function", active: navigator.userActivation.hasBeenActive,
        index: history.state?.novaMobile?.index, home: !!document.querySelector(".home-composer") })`,
      userGesture: false, returnByValue: true,
    })).result.value;
    if (!(await read()).supported) {
      console.log("SKIP platform close (no CloseWatcher)");
      return;
    }
    const expect = async (index, home) => {
      for (let i = 0; i < 100; i++) {
        const state = await read();
        assert.equal(state.active, false);
        if (state.index === index && state.home === home) return;
        await page.waitForTimeout(50);
      }
      assert.fail("Unexpected passive mobile route " + JSON.stringify(await read()));
    };
    await expect(1, false);
    await page.keyboard.press("Escape");
    await expect(0, true);
    await page.keyboard.press("Escape");
    await expect(0, true);
    console.log("PASS unactivated platform close returns to home exactly once");
  } finally {
    await cdp.detach();
  }
}

async function testMobileHistory(page) {
  const [a, b, c] = restoredThreads;
  listedThreads = restoredThreads;
  windowTabs = hostLayout("back", 1, listedThreads, a);
  const before = calls.length;
  const start = page.url();
  // An unrelated preceding document gives us a real boundary, with no external requests.
  const outside = "http://previous.invalid/entry";
  await page.route(outside, route => route.fulfill({ contentType: "text/html", body: "Previous document" }));
  await page.goto(outside);
  await page.goto(start);
  await testPassiveClose(page);
  await page.goto(outside);
  await page.goto(start);
  const btn = name => page.getByRole("button", { name, exact: true });
  const active = t => page.locator(`[data-pane-thread-id="${t.id}"]`).waitFor();
  const input = page.locator(".chat-foot textarea.composer-input");
  const select = async t => {
    await btn("已打开标签").tap();
    await page.locator(".mobile-tab-main").filter({ hasText: t.title }).tap();
    await active(t);
  };
  const home = page.locator(".home-composer");
  await active(a);
  await input.fill("/");
  await page.locator(".slash-menu").waitFor();
  await page.goBack();
  await page.locator(".slash-menu").waitFor({ state: "hidden" });
  await active(a);
  assert.equal(await input.inputValue(), "/");
  await input.fill("甲的草稿");
  await select(b);
  await input.fill("乙的草稿");
  await page.setViewportSize({ width: 960, height: 820 });
  await page.locator(".mobile-bar").waitFor({ state: "detached" });
  await page.setViewportSize({ width: 360, height: 780 });
  await btn("打开导航").tap();
  const drawer = page.locator(".mobile-scrim");
  await drawer.waitFor();
  const length = await page.evaluate(() => history.length);
  for (let i = 0; i < 2; i++) {
    await page.goBack();
    await drawer.waitFor({ state: "hidden" });
    await active(b);
    await page.goForward();
    await drawer.waitFor();
  }
  assert.equal(await page.evaluate(() => history.length), length);
  await page.goBack();
  await drawer.waitFor({ state: "hidden" });
  await page.goBack();
  await active(a);
  assert.equal(await input.inputValue(), "甲的草稿");
  await page.goForward();
  await active(b);
  assert.equal(await input.inputValue(), "乙的草稿");
  await select(b); // selecting the same tab closes the list, without another detail entry
  await page.waitForFunction(() => !history.state?.novaMobile?.layer);
  assert.equal(await btn("返回上一页").count(), 0, "mobile top bar must not render a back button");
  await page.goBack();
  await active(a);
  await select(b);
  await select(c);
  windowTabs = hostLayout("back", 2, [a, c], c);
  invalidateWindowTabs();
  await btn("已打开标签").tap();
  await page.locator(".mobile-tab-main").filter({ hasText: b.title }).waitFor({ state: "hidden" });
  await page.goBack();
  await page.locator(".mobile-tab-main").first().waitFor({ state: "hidden" });
  await page.goBack();
  await active(a);
  await page.goForward();
  await active(c);
  await page.goBack();
  await active(a);
  assert.equal(page.url(), start);
  assert.doesNotMatch(await page.evaluate(() => JSON.stringify(history.state)), /thread-mobile|草稿/);
  await page.goBack();
  await home.waitFor();
  await page.goForward();
  await active(a);
  assert.equal(await input.inputValue(), "甲的草稿");
  await select(c);
  await btn("搜索会话").tap();
  await page.reload();
  await active(c);
  await page.goBack();
  await home.waitFor();
  await page.goBack();
  await page.getByText("Previous document").waitFor();
  assert.equal(calls.slice(before).some(([cmd]) => ["delete_thread", "terminal_close", "send_prompt", "create_thread"].includes(cmd)), false);
  await page.goto(start);
  await active(c);
  console.log("PASS real popstate / Back & Forward / no-op / drafts / closed Host tab / reload / root exits");
}

async function testTerminalSettings(page) {
  await page.locator(".settings-tab").getByText("通用", { exact: true }).tap();
  const group = page.locator(".terminal-settings");
  await group.getByRole("button", { name: "添加菜单" }).tap();
  const field = label => group.getByLabel(label, { exact: true }).last();
  await field("自定义终端菜单名称").fill("演示终端".repeat(12));
  await field("自定义终端执行命令").fill("echo " + "long-command".repeat(24));
  await group.locator("summary").last().tap();
  const shell = field("自定义终端 Shell");
  await shell.fill("/path/".repeat(30));
  for (const width of [390, 320, 360]) {
    await page.setViewportSize({ width, height: 780 });
    assert.deepEqual(await page.locator(".settings-modal .modal-body, .terminal-settings, .terminal-menu-config, .terminal-menu-card")
      .evaluateAll(els => els.filter(el => el.scrollWidth > el.clientWidth).map(el => el.className)), []);
  }
  await shell.focus();
  await page.setViewportSize({ width: 360, height: 462 });
  await page.waitForFunction(() => {
    const el = document.querySelector(".terminal-settings .field-input:focus")?.getBoundingClientRect();
    const foot = document.querySelector(".settings-modal .modal-foot").getBoundingClientRect();
    return el && el.bottom <= foot.top + 1 && foot.bottom <= innerHeight + 1;
  });
  await page.setViewportSize({ width: 390, height: 844 });
  console.log("PASS narrow terminal presets, long fields and keyboard resize");
}

async function testCloseHostTab(page) {
  const [a, b, c] = restoredThreads;
  const before = calls.length;
  listedThreads = [a, b, c];
  windowTabs = { ...hostLayout("close-test", 1, [a, b, { ...c, pinned: true }], a), canClose: true };
  await page.setViewportSize({ width: 320, height: 780 });
  await page.reload();
  const input = page.locator(".pane-column.is-focused .chat-foot textarea.composer-input");
  await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
  await input.fill("保留未发送的内容");
  const button = name => page.getByRole("button", { name, exact: true });
  await button("已打开标签").tap();
  const close = t => button("关闭标签 " + t.title);
  // 默认切换模式下不展示关闭按钮，避免单手切换标签时误点关闭/终止会话。
  assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  await button("管理").tap();
  assert.ok(await close(c).isDisabled());
  assert.equal(await page.getByRole("tab", { name: /最近关闭/ }).count(), 0);
  await button("刷新标签").tap();
  assert.deepEqual(await page.locator(".session-manager-tabs,.mobile-tab-row,.mobile-session-manage-bar").evaluateAll(els =>
    els.filter(e => e.scrollWidth > e.clientWidth).map(e => e.className)), []);
  await close(b).tap();
  await button("取消").waitFor();
  await page.goBack();
  await page.locator(".web-dialog-modal").waitFor({ state: "hidden" });
  await close(b).tap();
  await button("取消").tap();
  await close(b).tap();
  windowTabs = { ...windowTabs, revision: 2, current: c.id, tabs: windowTabs.tabs.toReversed() };
  invalidateWindowTabs();
  await page.locator(".mobile-tab-main").first().filter({ hasText: c.title }).waitFor();
  await button("关闭标签").tap();
  await page.locator(".web-dialog-text").filter({ hasText: "目标标签已变化" }).waitFor();
  await page.locator(".web-dialog-modal .primary").tap();
  assert.ok(!calls.slice(before).some(([cmd]) => cmd === "close_host_window_tab"));
  const depth = await page.evaluate(() => history.length);
  for (const t of [b, a]) {
    await close(t).tap();
    await button("关闭标签").tap();
    await close(t).waitFor({ state: "detached" });
  }
  await button("完成").tap();
  assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  await page.locator(`[data-pane-thread-id="${c.id}"]`).waitFor();
  assert.equal(await page.evaluate(() => history.length), depth, "Host close must not duplicate the manager's history entry");
  await page.goBack();
  await page.locator(".session-search-modal").waitFor({ state: "hidden" });
  await page.locator(`[data-pane-thread-id="${c.id}"]`).waitFor();
  await button("搜索会话").tap();
  // 移动端全部会话列表默认隐藏行内操作条（停止任务/关闭标签/删除会话），防切会话时误触。
  assert.equal(await page.locator(".session-manager-actions").count(), 0);
  await page.locator(".session-manager-row").filter({ hasText: a.title }).locator(".session-search-recent-main").tap();
  await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
  assert.equal(await input.inputValue(), "保留未发送的内容");
  await button("已打开标签").tap();
  await button("结束查看").tap();
  await page.locator(`[data-pane-thread-id="${c.id}"]`).waitFor();
  // 验证移动端运行中会话在切换列表里默认隐藏停止按钮，进入管理模式点停止也需二次确认。
  const runningThread = { ...c, running: true };
  listedThreads = [a, b, runningThread];
  await page.reload();
  await page.locator(`[data-pane-thread-id="${c.id}"]`).waitFor();
  await button("搜索会话").tap();
  await page.getByRole("tab", { name: /^运行中/ }).tap();
  assert.equal(await page.locator(".session-manager-actions").count(), 0);
  await button("管理").tap();
  const stopBtn = button("停止任务 " + runningThread.title);
  await stopBtn.waitFor();
  const beforeStop = calls.length;
  await stopBtn.tap();
  await button("取消").tap();
  assert.equal(calls.slice(beforeStop).some(([cmd]) => cmd === "cancel_turn"), false);
  await stopBtn.tap();
  await button("停止任务").tap();
  for (let i = 0; i < 40 && !calls.slice(beforeStop).some(([cmd]) => cmd === "cancel_turn"); i++) await page.waitForTimeout(50);
  assert.ok(calls.slice(beforeStop).some(([cmd, p]) => cmd === "cancel_turn" && p.threadId === runningThread.id));
  await page.goBack();
  await page.locator(".session-search-modal").waitFor({ state: "hidden" });
  listedThreads = [a, b, c];
  assert.deepEqual(calls.slice(before).filter(([cmd]) => cmd === "close_host_window_tab").map(([,p]) => p.rootId), [b.id, a.id]);
  assert.ok(!calls.slice(before).some(([cmd]) => ["delete_thread", "terminal_close"].includes(cmd)));
  console.log("PASS confirmed close of inactive and active target tabs, stale/cancel/pin safeguards, draft and history");
}

async function testWritableHostTabs(page) {
  const [a, b, c] = restoredThreads;
  const before = calls.length;
  listedThreads = [a, b, c];
  windowTabs = { ...hostLayout("write-test", 1, [a], a), canClose: true, editSession: "viewer-1" };
  await page.reload();
  const button = name => page.getByRole("button", { name, exact: true });
  const current = t => page.locator(`[data-pane-thread-id="${t.id}"]`).waitFor();
  await current(a);
  dropEditAck = true;
  await button("搜索会话").tap();
  await page.locator(".session-manager-row").filter({ hasText: c.title }).locator(".session-search-recent-main").tap();
  await current(c);
  await button("已打开标签").tap();
  const row = page.locator(".mobile-tab-main").filter({ hasText: c.title });
  await row.waitFor();
  assert.equal(await row.count(), 1);
  assert.equal(windowTabs.current, a.id);
  await button("当前标签操作").tap();
  await button("向前移动标签").tap();
  await button("已打开标签").tap();
  await page.locator(".mobile-tab-main").first().filter({ hasText: c.title }).waitFor();
  await button("当前标签操作").tap();
  await button("固定标签").tap();
  await button("已打开标签").tap();
  await row.filter({ hasText: "已固定" }).waitFor();
  assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  await button("管理").tap();
  assert.ok(await button("关闭标签 " + c.title).isDisabled());
  await button("当前标签操作").tap();
  await button("取消固定标签").tap();
  await button("已打开标签").tap();
  assert.equal(await page.locator(".mobile-tab-close").count(), 0);
  await button("管理").tap();
  await button("关闭标签 " + c.title).tap();
  await button("关闭标签").tap();
  await current(a);
  await row.waitFor({ state: "detached" });
  await page.goBack();
  await page.locator(".session-search-modal").waitFor({ state: "hidden" });
  const edits = () => calls.slice(before).filter(([cmd]) => cmd === "edit_host_window_tab").map(([,p]) => p);
  assert.deepEqual(edits().map(p => p.action.kind), ["open", "move", "pin", "pin", "close"]);
  assert.deepEqual(edits().map(p => p.sequence), [1, 2, 3, 4, 5]);
  assert.deepEqual(windowTabs.tabs.map(t => t.rootId), [a.id]);
  await button("新建会话").tap();
  await page.locator(".home-composer textarea.composer-input").first().fill("合成会话");
  assert.equal(edits().length, 5, "an unsent draft is private");
  await page.locator(".home-composer .composer-btn.send").first().tap();
  for (let n = 0; n < 100 && edits().length < 6; n++) await page.waitForTimeout(50);
  assert.deepEqual(edits().slice(5).map(t => [t.action.kind, t.rootId, t.threadId]), [["open", "http-new", "http-new"]]);
  assert.equal(windowTabs.current, a.id);
  assert.ok(!calls.slice(before).some(([cmd]) => ["delete_thread", "terminal_create", "terminal_close"].includes(cmd)));
  console.log("PASS target tab opens, lost ACK, order, pin, close and newly created chat");
}

async function testPairedBot(page) {
  await page.addInitScript(() => {
    const NativeSocket = window.WebSocket;
    let client;
    window.dropBotSocket = () => client.close(4001, "simulated background suspension");
    window.WebSocket = class extends NativeSocket {
      constructor(...args) {
        super(...args);
        if (new URL(this.url).pathname === "/v2/starlink/client") client = this;
      }
    };
  });
  const [a] = restoredThreads;
  const button = name => page.getByRole("button", {name, exact:true});
  const prior = calls.length;
  const actions = () => calls.slice(prior).filter(([cmd]) => cmd === "host_bot_request").map(([,p]) => p.action.kind);
  assert.equal(await page.locator(".bot-rail").count(), 0, "old Host cannot serve Bots");
  windowTabs = { ...hostLayout("bots",1,[a],a), editSession:"phone", personalBots:1 };
  await page.reload();
  await button("打开导航").tap();
  await button("个人 Bot").tap();
  await page.getByText(/请升级目标机 Nova/).first().waitFor();
  assert.deepEqual(actions(), [], "old Bot host requires upgrade before creating");
  legacyBots[0].padded = true;
  windowTabs = { ...windowTabs, personalBots:2 };
  await page.reload();
  await button("打开导航").tap();
  await button("个人 Bot").waitFor();
  assert.deepEqual(actions(), [], "no eager Bot transfer");
  await button("个人 Bot").tap();
  await page.locator(".bot-history").getByText("目标机历史").waitFor();
  assert.ok(!actions().includes("memory"));
  const draft = page.getByLabel("Bot 消息");
  await draft.fill("临时私人草稿");
  const topBotBtn = page.locator(".mobile-bar .mobile-bot-btn");
  const expectTopBotIcon = async (botName, expectedPrefix = "切换 Bot（当前：") => {
    assert.equal(await topBotBtn.locator(".mobile-bot-name").count(), 0, "top-left Bot button must be icon-only without name text");
    assert.equal((await topBotBtn.innerText()).trim(), Array.from(botName)[0]);
    const label = await topBotBtn.getAttribute("aria-label");
    assert.ok(label?.startsWith(expectedPrefix + botName), `unexpected aria-label: ${label}`);
    assert.equal(await topBotBtn.getAttribute("title"), label);
    const box = await topBotBtn.boundingBox();
    assert.ok(box && box.width >= 40 && box.height >= 40, `touch target must be >= 40x40, got ${box?.width}x${box?.height}`);
  };
  const switchBotFromTop = async (botName) => {
    await topBotBtn.tap();
    await page.locator(".mobile-bot-sheet .mobile-bot-option").filter({ hasText: botName }).tap();
  };
  await expectTopBotIcon("配对助手");
  await switchBotFromTop("第二助手");
  await page.locator(".bot-history").getByText("第二段聊天").waitFor();
  await expectTopBotIcon("第二助手");
  assert.equal(await draft.inputValue(),"");
  await switchBotFromTop("配对助手");
  await page.locator(".bot-history").getByText("目标机历史").waitFor();
  await expectTopBotIcon("配对助手");
  assert.equal(await draft.inputValue(),"临时私人草稿");
  const rect = await page.locator(".bot-panel").boundingBox();
  assert.equal(rect.width, page.viewportSize().width);
  await button("记忆").tap();
  await page.locator(".bot-form section").getByText("测试地区").waitFor();
  assert.ok(actions().includes("memory"));
  await page.goBack();
  await page.locator(".bot-tracker").waitFor({ state: "hidden" });
  assert.equal(await page.locator(".bot-panel").isVisible(), true, "Back inside Bot drawer returns to Bot chat first");
  await button("记忆").tap();
  await page.locator(".bot-form section").getByText("测试地区").waitFor();
  await button("返回聊天").tap();
  windowTabs = {...windowTabs,revision:2};
  invalidateWindowTabs();
  await page.waitForTimeout(300);
  assert.equal(await draft.inputValue(), "临时私人草稿");
  assert.equal(await page.evaluate(async () =>
    (await indexedDB.databases()).some(d => d.name === "nova-personal-bots") ||
    JSON.stringify([localStorage, sessionStorage]).includes("临时私人草稿")), false);
  const send = button("发送给 Bot");
  const original = await draft.elementHandle();
  const scroll = await page.locator(".bot-history").evaluate(el => {
    el.scrollTop = 95; el.dispatchEvent(new Event("scroll"));
    return el.scrollTop;
  });
  assert.ok(scroll > 0, "fixture has a scrollable Bot conversation");
  const hostCalls = () => calls.slice(prior).filter(([cmd]) => cmd === "host_bot_request").map(([, p]) => p);
  const wait = async condition => {
    for (let n=0; n<160; n++) { if (condition()) return; await page.waitForTimeout(40); }
    assert.fail("Expected the paired Host request");
  };
  let heldRead, lostAck;
  try {
    holdBotReply = (_device, action, reply) => {
      if (action.kind === "read" && action.revision === undefined && !heldRead) { heldRead = reply; return true; }
      return false;
    };
    await page.evaluate(() => {
      window.dispatchEvent(new PageTransitionEvent("pagehide", {persisted:true}));
      window.dispatchEvent(new PageTransitionEvent("pageshow", {persisted:true}));
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await wait(() => heldRead);
    assert.equal(await send.isDisabled(), true, "cached content is read-only until the fresh snapshot");
    assert.equal(await draft.inputValue(), "临时私人草稿");
    heldRead(); holdBotReply = undefined;
    await page.waitForFunction(() => !document.querySelector('button[aria-label="发送给 Bot"]').disabled);
    holdBotReply = (_device, action, reply) => {
      if (action.kind === "send") { lostAck = reply; return true; }
      return false;
    };
    await send.tap(); await wait(() => lostAck);
    await draft.fill("断线前新写的草稿");
    windowTabs = {...windowTabs, editSession:"next",revision:3};
    await page.evaluate(() => window.dropBotSocket());
    await wait(() => hostCalls().some(p=>p.session === "next" && p.action.kind === "read" && p.action.revision === undefined));
    await page.waitForFunction(() => !document.querySelector('button[aria-label="发送给 Bot"]').disabled);
    lostAck(); holdBotReply = undefined;
    assert.ok(await original.evaluate(node => node === document.querySelector('textarea[aria-label="Bot 消息"]')),
      "same-host reconnect preserves the conversation DOM");
    assert.equal(await draft.inputValue(), "断线前新写的草稿");
    assert.ok(Math.abs(await page.locator(".bot-history").evaluate(el => el.scrollTop) - scroll) <= 2,
      "retain the reading position rather than jumping to the newest reply");
    assert.equal(hostCalls().filter(p=>p.action.kind === "send").length, 1, "never replay an uncertain write");
    await send.tap();
    await page.waitForFunction(() => document.querySelector('textarea[aria-label="Bot 消息"]').value === "");
    assert.deepEqual(hostCalls().filter(p=>p.action.kind === "send").map(p=>[p.session,p.action.text]), [
      ["phone","临时私人草稿"], ["next","断线前新写的草稿"],
    ]);
    // The Host gets a native-brain approval while the phone's stream is disconnected.
    nativeBrainApproval = {
      threadId:nativeBrainId, requestKey:"paired-native-permission",
      toolCall:{ title:"测试操作待确认", rawInput:"fixture only" },
      options:[{ optionId:"once", name:"本次允许", kind:"allow_once" }],
    };
    const card = page.locator(".bot-inline-approval");
    const decisions = () => hostCalls().filter(p => p.action.kind === "respond_approval");
    const approvalReads = () => hostCalls().filter(p => p.action.kind === "approval");
    let reconnectRead;
    holdBotReply = (_device, action, reply) => {
      if (action.kind === "read" && action.revision === undefined && !reconnectRead) { reconnectRead = reply; return true; }
      return false;
    };
    windowTabs = {...windowTabs, editSession:"brain-pending",revision:4};
    await page.evaluate(() => window.dropBotSocket());
    await wait(() => reconnectRead);
    assert.equal(await card.count(), 0);
    assert.equal(approvalReads().length, 0, "no approval lookup before the fresh Bot snapshot");
    reconnectRead(); holdBotReply = undefined;
    await card.getByText("需要确认 · 测试操作待确认").waitFor();
    assert.equal(await card.count(), 1, "restore exactly one current Host approval");
    assert.deepEqual(approvalReads().map(p => p.session), ["brain-pending"]);
    assert.equal(decisions().length, 0, "reading never answers or replays a permission");

    // Resolve on the desktop while the phone loses its connection again.
    nativeBrainApproval = undefined;
    reconnectRead = undefined;
    holdBotReply = (_device, action, reply) => {
      if (action.kind === "read" && action.revision === undefined && !reconnectRead) { reconnectRead = reply; return true; }
      return false;
    };
    windowTabs = {...windowTabs, editSession:"brain-resolved",revision:5};
    await page.evaluate(() => window.dropBotSocket());
    await wait(() => reconnectRead);
    await card.waitFor({state:"detached"});
    await draft.fill("保留这条草稿");
    assert.equal(await send.isDisabled(), true);
    reconnectRead(); holdBotReply = undefined;
    await page.waitForFunction(() => !document.querySelector('button[aria-label="发送给 Bot"]').disabled);
    assert.equal(await card.count(), 0, "an approval resolved by the Host stays gone after reconnect");
    assert.deepEqual(approvalReads().map(p => p.session), ["brain-pending"]);
    assert.equal(decisions().length, 0);
    assert.equal(await draft.inputValue(), "保留这条草稿");
  } finally {
    holdBotReply = undefined; nativeBrainApproval = undefined;
    delete legacyBots[0].padded; await original.dispose();
  }
  await button("退出 Bot 模式").tap();
  console.log("PASS paired phone Bot on-demand reads, BFCache, socket rotation, stable draft, current approval and no write replay");
}

async function testBotSidebarAndRecovery(page) {
  const [a] = restoredThreads;
  const button = name => page.getByRole("button", { name, exact: true });
  const panes = page.locator(".bot-panel");
  const chat = page.locator(".bot-history");
  const menu = () => button("打开导航").tap();
  const dismissMenu = () => button("收起导航").tap({ position: { x: page.viewportSize().width - 10, y: 100 } });
  const topBotBtn = page.locator(".mobile-bar .mobile-bot-btn");
  const expectTopBotIcon = async (botName, inPanel = true) => {
    const prefix = inPanel ? `切换 Bot（当前：${botName}` : `进入最近 Bot：${botName}`;
    await page.waitForFunction(
      ([expectedGlyph, expectedPrefix]) => {
        const el = document.querySelector(".mobile-bar .mobile-bot-btn");
        return !!el
          && !el.querySelector(".mobile-bot-name")
          && el.innerText.trim() === expectedGlyph
          && (el.getAttribute("aria-label") || "").startsWith(expectedPrefix)
          && el.getAttribute("title") === el.getAttribute("aria-label");
      },
      [Array.from(botName)[0], prefix],
    );
  };
  const switchBotFromTop = async (botName) => {
    await topBotBtn.tap();
    await page.locator(".mobile-bot-sheet .mobile-bot-option").filter({ hasText: botName }).tap();
  };
  const count = calls.length;
  const actions = (kind, session) => calls.slice(count).filter(([cmd, p]) =>
    cmd === "host_bot_request" && p.action.kind === kind && (!session || p.session === session));
  const until = async condition => {
    for (let n = 0; n < 100; n++) {
      if (condition()) return;
      await page.waitForTimeout(30);
    }
    assert.fail("Host did not receive the expected request");
  };
  const previous = windowTabs;
  const previousBots = legacyBots;
  legacyBots = [];
  windowTabs = { ...hostLayout("bot-index", 1, [a], a), editSession: "phone-A", personalBots: 2, personalBotIndex: true, personalBotCreateGrants: true };
  let second, secondRelay;
  try {
    await page.reload();
    await menu();
    await button("个人 Bot").tap();
    await page.getByLabel("Bot 名称", { exact: true }).waitFor();
    assert.equal(actions("read").length, 0, "an empty new host can create without a detail read");
    await button("退出 Bot 模式").tap();
    legacyBots = [
      { id: "host-bot", name: "目标机助手", body: "目标机独有对话" },
      { id: "second-bot", name: "第二台位", body: "第二助手独有对话" },
    ];
    await menu();
    await button("选择 目标机助手").waitFor();
    assert.deepEqual(actions("index")[0][1].action, { kind: "index" });
    assert.equal(actions("read").length, 0, "cold drawer must not pull any conversations");

    let releaseOld;
    holdBotReply = (device, action, reply) => {
      if (device === "A" && action.kind === "read" && action.id === "host-bot" && !releaseOld) {
        releaseOld = reply;
        return true;
      }
      return false;
    };
    await button("选择 目标机助手").tap();
    await until(() => releaseOld);
    await switchBotFromTop("第二台位");
    await chat.getByText("第二助手独有对话", { exact: true }).waitFor();
    await expectTopBotIcon("第二台位", true);
    releaseOld();
    holdBotReply = undefined;
    const afterSwitch = actions("read").length;
    await page.waitForTimeout(4200);
    assert.ok(await chat.getByText("第二助手独有对话", { exact: true }).isVisible());
    assert.equal(await chat.getByText("目标机独有对话", { exact: true }).count(), 0);
    assert.ok(actions("read").length - afterSwitch <= 3, "stable selection must reuse detail, not restart reads");

    // Exiting Bot mode retains the last-used Bot icon at top-left; long-press shows hint without opening, tap re-enters directly.
    await button("退出 Bot 模式").tap();
    await expectTopBotIcon("第二台位", false);
    assert.equal(await page.locator('.mobile-bar button[aria-label="返回上一页"]').count(), 0);
    await topBotBtn.evaluate(el => {
      el.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, pointerType: "touch", clientX: 20, clientY: 20 }));
    });
    await page.locator(".app-toast").filter({ hasText: "进入最近 Bot：第二台位" }).waitFor();
    await topBotBtn.evaluate(el => {
      el.dispatchEvent(new PointerEvent("pointerup", { bubbles: true, pointerType: "touch", clientX: 20, clientY: 20 }));
      el.click();
    });
    assert.equal(await panes.count(), 0, "long-press hint must not navigate into Bot session");
    await topBotBtn.tap();
    await chat.getByText("第二助手独有对话", { exact: true }).waitFor();
    // System / browser Back exits Bot overlay cleanly back to the underlying session without dead-ends.
    await page.waitForFunction(() => history.state?.novaMobile?.layer === true);
    await page.goBack();
    await panes.waitFor({ state: "hidden" });
    await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
    await expectTopBotIcon("第二台位", false);

    // Reloading the page restores the persisted last-used Bot ("第二台位") icon at top-left; 320px keeps >=40x40 hit box, vertical centering and non-squeezed title.
    await page.setViewportSize({ width: 320, height: 780 });
    await page.reload();
    await expectTopBotIcon("第二台位", false);
    const barMetrics = await page.evaluate(() => {
      const bar = document.querySelector(".mobile-bar");
      const botBtn = bar.querySelector(".mobile-bot-btn");
      const avatar = botBtn.querySelector(".mobile-bot-avatar");
      const navBtn = bar.querySelector('button[aria-label="打开导航"]');
      const currentTitle = bar.querySelector(".mobile-current");
      const titleStrong = currentTitle.querySelector("strong");
      const barRect = bar.getBoundingClientRect();
      const btnRect = botBtn.getBoundingClientRect();
      const avatarRect = avatar.getBoundingClientRect();
      const navRect = navBtn.getBoundingClientRect();
      const currentRect = currentTitle.getBoundingClientRect();
      return {
        overflow: document.documentElement.scrollWidth > innerWidth,
        btnWidth: btnRect.width,
        btnHeight: btnRect.height,
        centerDelta: Math.abs((avatarRect.top + avatarRect.height / 2) - (navRect.top + navRect.height / 2)),
        barHeight: barRect.height,
        currentWidth: currentRect.width,
        titleWhiteSpace: getComputedStyle(titleStrong).whiteSpace,
      };
    });
    assert.equal(barMetrics.overflow, false, "320px mobile bar must not overflow");
    assert.ok(barMetrics.btnWidth >= 40 && barMetrics.btnHeight >= 40, `320px Bot hit area must stay >=40x40, got ${barMetrics.btnWidth}x${barMetrics.btnHeight}`);
    assert.ok(barMetrics.centerDelta <= 1, `Bot icon must be vertically centered with mobile bar actions, delta=${barMetrics.centerDelta}`);
    assert.ok(barMetrics.barHeight <= 60, `320px mobile bar must stay single-line without wrapping, height=${barMetrics.barHeight}`);
    assert.ok(barMetrics.currentWidth >= 90, `320px session title must not be squeezed, width=${barMetrics.currentWidth}`);
    assert.equal(barMetrics.titleWhiteSpace, "nowrap");
    await page.setViewportSize({ width: 390, height: 844 });

    const stopped = actions("read").length;
    legacyBots.push({ id: "new-on-host", name: "电脑新 Bot", body: "电脑正文" });
    await menu();
    await button("选择 电脑新 Bot").waitFor();
    assert.equal(actions("read").length, stopped, "closed panel must not poll details");
    await button("选择 电脑新 Bot").tap();
    await chat.getByText("电脑正文", { exact: true }).waitFor();
    await expectTopBotIcon("电脑新 Bot", true);

    rejectedBotRead = "second-bot";
    await switchBotFromTop("第二台位");
    const error = panes.getByRole("alert");
    await error.getByText(/无法读取目标机 Bot/).waitFor();
    assert.equal(await panes.locator(".bot-loading").count(), 0);
    const failed = actions("read").length;
    await page.waitForTimeout(700);
    assert.ok(actions("read").length - failed <= 1, "failure may not spin in a tight loop");
    rejectedBotRead = "";
    await error.getByRole("button", { name: "重试" }).tap();
    await chat.getByText("第二助手独有对话", { exact: true }).waitFor();

    const priorPrepare=actions("prepare_create").length;
    await topBotBtn.tap();
    await page.locator(".mobile-bot-sheet .mobile-bot-option").filter({ hasText: "创建个人 Bot" }).tap();
    await until(()=>actions("prepare_create").length>priorPrepare && mockCreateTickets.size>0);
    await page.getByLabel("Bot 名称", { exact: true }).fill("网页新 Bot");
    const preparedCount=actions("prepare_create").length;
    await panes.getByRole("button", { name: "创建", exact: true }).tap();
    assert.equal(actions("prepare_create").length,preparedCount,"submit must not fetch an additional grant");
    await chat.getByText("网页新建正文", { exact: true }).waitFor();
    await expectTopBotIcon("网页新 Bot", true);
    assert.equal(legacyBots.filter(b => b.name === "网页新 Bot").length, 1);
    await menu();
    await button("选择 网页新 Bot").waitFor();
    await dismissMenu();
    await button("退出 Bot 模式").tap();

    rejectedBotIndex = true;
    await menu();
    await button("重读 Bot 列表").waitFor();
    assert.ok(await button("选择 网页新 Bot").isVisible(), "same-connection failure retains its last known directory");
    rejectedBotIndex = false;
    await button("重读 Bot 列表").tap();
    await button("重读 Bot 列表").waitFor({ state: "detached" });
    await dismissMenu();

    // Drop any response from the previous connection, including a menu
    // update. The new connection owns every row, even for a reused Bot ID.
    let lateIndex;
    holdBotReply = (device, action, reply) => {
      if (device === "A" && action.kind === "index" && !lateIndex) { lateIndex = reply; return true; }
      return false;
    };
    await menu();
    await until(() => lateIndex);
    legacyBots = [{ id: "host-bot", name: "重连后助手", body: "重连后正文" }];
    windowTabs = { ...windowTabs, editSession: "phone-A-reconnected", revision: 2 };
    invalidateWindowTabs();
    await button("选择 重连后助手").waitFor();
    lateIndex();
    holdBotReply = undefined;
    await page.waitForTimeout(200);
    assert.equal(await button("选择 网页新 Bot").count(), 0);
    assert.equal(await button("选择 目标机助手").count(), 0);
    await button("选择 重连后助手").tap();
    await chat.getByText("重连后正文", { exact: true }).waitFor();

    const otherCode = "sl1_" + crypto.randomBytes(16).toString("hex");
    // The development relay intentionally accepts only one device.
    secondRelay = createStarlinkRelayServer({ hostToken: "mobile-test-token" });
    await new Promise(resolve => secondRelay.listen(0, "127.0.0.1", resolve));
    const otherPort = secondRelay.address().port;
    second = await connectHost("B", otherCode, buildVersion, otherPort);
    await page.goto(`http://127.0.0.1:${otherPort}/starlink/#token=${otherCode}`, { waitUntil: "commit" });
    await page.locator('meta[name="test-host"][content="B"]').waitFor({ state: "attached" });
    await menu();
    await button("选择 另一目标机助手").waitFor();
    assert.equal(await button("选择 重连后助手").count(), 0);
    assert.equal(actions("read", "phone-B").length, 0);
    await button("选择 另一目标机助手").tap();
    await chat.getByText("另一目标机正文", { exact: true }).waitFor();
    assert.equal(await chat.getByText("重连后正文", { exact: true }).count(), 0);
    assert.equal(await page.evaluate(async () =>
      (await indexedDB.databases()).some(d => d.name === "nova-personal-bots") ||
      JSON.stringify([localStorage, sessionStorage]).includes("另一目标机助手")), false);
  } finally {
    holdBotReply = undefined;
    rejectedBotRead = "";
    rejectedBotIndex = false;
    legacyBots = previousBots;
    windowTabs = previous;
    try {
      if (second) {
        await page.goto("about:blank");
        await page.goto(baseUrl + "/starlink/#token=" + pairingCode, { waitUntil: "commit" });
        // The initial commit can be the pairing page. Wait for its redirect
        // and for Host A's interface before the next test reloads this page.
        await page.locator('meta[name="test-host"][content="A"]').waitFor({ state: "attached" });
        await button("打开导航").waitFor();
      }
    } finally {
      second?.destroy();
      secondRelay?.closeAllConnections();
      secondRelay?.close();
    }
  }
  console.log("PASS Bot cold index, new on Host/web, selected details, stable reads, errors, reconnect and target switch");
}

async function testMirroredTerminal(page) {
  const [a] = restoredThreads;
  const shell = { ...a, id: "desktop-shell", title: "桌面 Bash", terminalThread: true, terminalConfig: {} };
  listedThreads = [a, shell];
  windowTabs = hostLayout("desktop-pty", 1, listedThreads, a);
  const before = calls.length;
  await page.reload();
  await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
  await page.getByRole("button", { name: "已打开标签", exact: true }).tap();
  await page.locator(".mobile-tab-main").filter({ hasText: shell.title }).tap();
  // Never attach a neighbouring session or launch a second shell on a miss.
  await page.locator(".remote-terminal-notice").filter({ hasText: "目标机终端未运行" }).waitFor();
  assert.equal(await page.locator(".workspace-error").count(), 0);
  assert.equal(await page.getByRole("button", { name: "启动新终端" }).count(), 0);
  assert.equal(calls.slice(before).some(([cmd]) => cmd === "terminal_attach"), false);
  liveTerminals = [
    { id: "other-pty", threadId: a.id, running: true },
    { id: "wrong-kind", threadId: shell.id, cliKind: "codex", running: true },
    { id: "existing-pty", threadId: shell.id, running: false },
  ];
  await page.getByRole("button", { name: "重连终端" }).tap();
  await page.locator(".xterm-rows:visible").filter({ hasText: "HOST PTY" }).waitFor();
  await page.goBack();
  await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
  await page.goForward();
  await page.locator(".xterm-rows:visible").filter({ hasText: "HOST PTY" }).waitFor();
  assert.deepEqual(calls.slice(before).filter(([cmd]) => cmd === "terminal_attach").map(([,args]) => args.id), ["existing-pty"]);
  assert.equal(calls.slice(before).some(([cmd]) => ["terminal_create", "terminal_close", "create_thread"].includes(cmd)), false);
  const cli = { ...shell, id: "agy-history", title: "反重力 CLI", terminalConfig: { mode: "antigravity" } };
  listedThreads = [cli, shell];
  windowTabs = hostLayout("desktop-pty", 2, listedThreads, cli);
  const pty = { id: "agy-live", cliKind: "antigravity", threadId: cli.id, running: false };
  liveTerminals = [pty, { ...pty, id: "duplicate" }];
  await page.reload();
  await page.locator(".remote-terminal-notice").filter({ hasText: "无法确定" }).waitFor();
  await page.locator(".html-turn").filter({ hasText: "保留下来的回答" }).waitFor();
  assert.equal(await page.locator(".terminal-pip-expanded-dialog,.workspace-error").count(), 0);
  assert.ok(!calls.slice(before).some(([cmd,p]) => cmd === "terminal_attach" && p.id !== "existing-pty"));
  liveTerminals = [pty];
  snapshotDelay = 2;
  await page.getByRole("button", { name: "重连终端" }).tap();
  await page.locator('.terminal-pip-icon-btn[aria-label="放大终端"]').tap();
  await page.locator(".xterm-rows:visible").filter({ hasText: "HOST PTY" }).waitFor();
  assert.equal(snapshotDelay, 0);
  await page.waitForFunction(() => history.state?.novaMobile?.layer === true);
  liveTerminals = [];
  exitPty();
  await page.locator(".remote-terminal-notice").filter({ hasText: "未运行" }).waitFor();
  await page.waitForFunction(() => history.state?.novaMobile?.layer === false);
  await page.locator(".html-turn").filter({ hasText: "保留下来的回答" }).waitFor();
  assert.deepEqual(calls.slice(before).filter(([cmd]) => cmd === "terminal_attach").map(([,p]) => p.id), ["existing-pty", pty.id]);
  assert.ok(!calls.slice(before).some(([cmd]) => ["terminal_create", "terminal_write", "terminal_close", "terminal_write_prompt"].includes(cmd)));
  windowTabs = null;
  liveTerminals = [];
  console.log("PASS attach-only shell/CLI, ambiguous PTY, readable history and delayed desktop startup");
}

// Serve the real worker on a shared HTTPS-equivalent (loopback) origin. Two
// synthetic Hosts deliberately serve different bytes for the same theme URL.
async function testThemeCache(browser) {
  let host = "A", requests = 0;
  const server = http.createServer((req, res) => {
    if (req.url === "/starlink/starlink-sw.js") {
      res.setHeader("Content-Type", "text/javascript");
      return res.end(fs.readFileSync(path.join(distDir, "starlink-sw.js")));
    }
    if (req.url === "/starlink/assets/scene-12345678.css") {
      requests++;
      if (!host) return res.writeHead(401, { "Cache-Control": "no-store" }).end();
      res.setHeader("Cache-Control", "private, no-cache");
      res.setHeader("Vary", "Cookie, Authorization");
      res.setHeader("ETag", '"' + host + '"');
      if (req.headers["if-none-match"] === '"' + host + '"') return res.writeHead(304).end();
      return res.end(host);
    }
    res.setHeader("Content-Type", "text/html");
    res.end("<!doctype html><title>Starlink</title>");
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const page = await browser.newPage();
  try {
    await page.goto(`http://127.0.0.1:${server.address().port}/starlink/`);
    await page.evaluate(async () => {
      await navigator.serviceWorker.register("./starlink-sw.js");
      await navigator.serviceWorker.ready;
    });
    await page.waitForFunction(() => !!navigator.serviceWorker.controller);
    const read = () => page.evaluate(async () => {
      const res = await fetch("./assets/scene-12345678.css");
      return [res.status, await res.text()];
    });
    assert.deepEqual(await read(), [200, "A"]);
    assert.deepEqual(await read(), [200, "A"]);
    host = "";
    assert.deepEqual(await read(), [401, ""]);
    host = "B";
    assert.deepEqual(await read(), [200, "B"]);
    assert.equal(requests, 4);
    console.log("PASS private theme cache revalidation, disconnect and Host switch");
  } finally {
    await page.close();
    server.closeAllConnections();
    server.close();
  }
}

async function testMobileFate(browser) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
  const theme = mockSettings.theme;
  const errors = [];
  page.setDefaultTimeout(12000);
  page.on("pageerror", error => errors.push(error.message));
  const input = page.locator(".home-composer textarea.composer-input");
  const back = async selector => {
    await page.locator(selector).waitFor();
    await page.waitForFunction(() => history.state?.novaMobile?.layer);
    await page.goBack();
    await page.locator(selector).waitFor({ state: "hidden" });
    await page.waitForFunction(() => !history.state?.novaMobile?.layer);
  };
  const checkHome = async () => {
    await page.locator(".fate-art").evaluate(img => img.decode());
    assert.equal(await page.locator(".jeanne-menu summary").innerText(), "Ruler/Avenger");
    assert.equal(await page.locator(".jeanne-switch button").count(), 2);
    const layout = await page.locator(".home").evaluate(home => {
      const rect = sel => home.querySelector(sel).getBoundingClientRect();
      const bar = rect(".composer-bar");
      const film = rect(".fate-film");
      const controls = home.querySelectorAll(".jeanne-menu summary,.fate-controls > button,.jeanne-switch button,.composer-actions button");
      return {
        within: home.scrollWidth <= home.clientWidth && home.scrollHeight <= home.clientHeight,
        separate: film.bottom <= rect(".home-composer").top + 1,
        oneRow: bar.height < 60 && rect(".proj-picker").bottom >= rect(".composer-btn.send").top,
        tappable: [...controls].every(el => {
          const r = el.getBoundingClientRect();
          return r.width >= 40 && r.height >= 40 && r.left >= 0 && r.right <= innerWidth &&
            el.contains(document.elementFromPoint(r.x + r.width/2, r.y + r.height/2));
        }),
      };
    });
    assert.deepEqual(layout, { within: true, separate: true, oneRow: true, tappable: true });
  };
  try {
    mockSettings.theme = "fate-jeanne";
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode, { waitUntil: "commit" });
    await page.locator(".mobile-bar").waitFor();
    await page.locator(".jeanne-switch").waitFor();
    await checkHome();
    await page.locator(".jeanne-menu summary").tap();
    const choice = page.locator('.jeanne-menu [data-choice^="fate-jeanne"]');
    assert.equal(await choice.count(), 1);
    assert.equal(await choice.innerText(), "Ruler/Avenger");
    assert.equal(await choice.getAttribute("aria-pressed"), "true");
    await back(".jeanne-menu .home-theme-picker");
    await page.locator(".fate-history").tap();
    await back(".home .recent");
    await page.locator(".fate-expand").tap();
    await back(".fate-gallery");
    await input.fill("切换主题时保留");
    // A cold mobile relay must still play the full-resolution sheet after 1.5 s.
    await page.route(/\/avenger-[^/]+\.webp$/, async route => {
      await new Promise(resolve => setTimeout(resolve, 2100));
      await route.continue();
    }, { times: 1 });
    await page.getByRole("button", { name: "黑贞德 · 暗色", exact: true }).tap();
    await page.locator(".jeanne-page").waitFor();
    const stage = await page.locator(".jeanne-battle").boundingBox();
    assert.equal(stage.height, (await page.locator(".home").boundingBox()).height);
    await checkJeanneBattle(page, "avenger");
    await back(".jeanne-page");
    await page.locator('.fate-home[data-scene="jeanne-alter"]').waitFor();
    for (const [width, height] of [[844, 390], [320, 568]]) {
      await page.setViewportSize({ width, height });
      // The Starlink resize handler applies visualViewport.height on the next frame.
      // Hit-test only once the composer has moved into the new viewport.
      await page.waitForFunction(h => document.documentElement.style.getPropertyValue("--app-height") === h + "px", height);
      await checkHome();
    }
    await page.locator(".jeanne-menu summary").tap();
    assert.equal(await choice.getAttribute("aria-pressed"), "true");
    await choice.tap();
    await page.waitForFunction(() => !history.state?.novaMobile?.layer);
    assert.equal(await page.locator(".jeanne-switch button").last().getAttribute("aria-pressed"), "true");
    assert.ok(await page.locator(".jeanne-battle").isHidden());
    assert.equal(await input.inputValue(), "切换主题时保留");
    const [chooser] = await Promise.all([page.waitForEvent("filechooser"), page.locator(".home-composer .attach").tap()]);
    await chooser.setFiles(Array.from({ length: 6 }, (_, n) => ({
      name: `frame-${n}.png`, mimeType: "image/png", buffer: Buffer.from(DEMO_PNG_BASE64, "base64"),
    })));
    await page.locator(".home-composer .image-chip").nth(5).waitFor();
    const draft = "键盘弹起的多行草稿\n".repeat(9);
    await input.fill(draft);
    // Keep the layout viewport tall, like a phone with an overlay keyboard.
    await page.evaluate(() => {
      Object.defineProperty(visualViewport, "height", { configurable: true, value: 268 });
      visualViewport.dispatchEvent(new Event("resize"));
    });
    await page.waitForFunction(() => document.querySelector(".app").clientHeight === 268);
    const send = await page.locator(".home-composer .send").boundingBox();
    assert.ok(send.y >= 0 && send.y + send.height <= 268);
    assert.equal(await input.inputValue(), draft);
    await page.evaluate(() => {
      delete visualViewport.height;
      visualViewport.dispatchEvent(new Event("resize"));
    });
    await page.locator(".jeanne-switch").waitFor();
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.locator('.fate-home[data-motion="off"]').waitFor();
    await page.locator(".jeanne-switch button").first().tap();
    await page.locator('.fate-home[data-scene="jeanne"]').waitFor();
    assert.equal(await page.locator(".jeanne-battle").isVisible(), false);
    assert.equal(await input.inputValue(), draft);
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("button", { name: "搜索会话", exact: true }).tap();
    await page.locator(".session-manager-row .session-search-recent-main").first().tap();
    await page.locator(".chat .fate-banner").waitFor();
    await page.setViewportSize({ width: 390, height: 395 });
    await page.locator(".chat .fate-banner").waitFor({ state: "hidden" });
    await page.locator(".chat-foot .composer").waitFor();
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator(".chat .fate-banner").waitFor();
    assert.deepEqual(errors, []);
    console.log("PASS Starlink Fate portrait, landscape, Back, duel, reduced motion, keyboard and attachments");
  } finally {
    mockSettings.theme = theme;
    await page.close();
  }
}

async function testThemeReload(browser) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  let release;
  const held = new Promise(resolve => { release = resolve; });
  let styles = 0, images = 0, modules = 0;
  const outage = route => route.fulfill({ status: 503, headers: { "Cache-Control": "no-store" } });
  await page.route(/\/Shinjuku-.*\.css$/, async route => {
    if (++styles === 1) {
      await held;
      return outage(route);
    }
    return route.continue();
  });
  await page.route(/\/playback-.*\.js(\?.*)?$/, route => ++modules === 1 ? outage(route) : route.continue());
  await page.route(/\/whale-.*\.webp(\?.*)?$/, route => ++images === 1 ? outage(route) : route.continue());
  try {
    await page.goto(`http://starlink.test:${relayPort}/starlink/`);
    await page.locator('input[name="token"]').fill(pairingCode);
    await page.locator('form[action="./login"] button').tap();
    const input = page.locator(".home-composer textarea.composer-input").first();
    await input.fill("切换期间保留这份草稿");
    await page.getByRole("button", { name: "打开导航" }).tap();
    await page.getByRole("button", { name: "外观", exact: true }).tap();
    const select = name => page.locator(`.theme-series-card[data-series="${name}"]`).tap();
    const fate = () => page.waitForFunction(() =>
      document.querySelector(".fate-art")?.naturalWidth > 0 && !document.querySelector(".sj-stage"));
    const playing = () => page.waitForFunction(() => {
      const c = document.querySelector(".sj-picture canvas");
      return !document.querySelector(".fate-home") && c && c.width > 300 &&
        c.getContext("2d").getImageData(c.width / 2, c.height / 2, 1, 1).data[3] > 0;
    });
    const started = page.waitForRequest(/\/Shinjuku-.*\.css$/);
    await select("shinjuku");
    await started;
    await select("fate");
    await fate();
    await select("shinjuku");
    release();
    await playing();
    assert.equal(styles, 2, "overlapping mounts share the pending stylesheet and one retry");
    assert.ok(modules >= 2 && images === 2, "retry both the module and the missing poster");
    await select("fate");
    await fate();
    await select("shinjuku");
    await playing();
    assert.equal(styles, 2);
    assert.deepEqual(await page.locator('.settings-modal [role=alert]:visible, dialog[role=alertdialog]:visible').allTextContents(), []);
    await page.locator(".settings-modal .modal-head button").tap();
    assert.equal(await input.inputValue(), "切换期间保留这份草稿");
    assert.deepEqual(errors, []);
    console.log("PASS slow theme A → B → A, recover stylesheet, script and poster, switch again with draft intact");
  } finally {
    release();
    await page.close();
  }
}

async function testPageUpgrade(page) {
  await page.getByRole("button", { name: "新建会话", exact: true }).tap();
  const input = page.locator(".home-composer textarea.composer-input").first();
  const draft = "换版不应刷新或自动发送";
  await input.fill(draft);
  await page.evaluate(() => history.replaceState(null, "", "?test=1#probe"));
  const prior = calls.length;
  hostSocket.destroy();
  hostSocket = await connectHost("A", pairingCode, "9.99.999");
  const notice = page.locator(".app-toast").filter({ hasText: "9.99.999" });
  await notice.waitFor({ timeout: 10000 });
  const action = await notice.locator(".app-toast-action").boundingBox();
  assert.ok(action && action.x >= 0 && action.x + action.width <= page.viewportSize().width);
  assert.equal(await input.inputValue(), draft);
  const [fresh] = await Promise.all([page.waitForEvent("popup"), notice.tap()]);
  try {
    await fresh.locator(".home-composer").first().waitFor();
    assert.equal(fresh.url(), new URL("/starlink/", page.url()).href);
    assert.equal(await fresh.evaluate(() => !!window.opener), false);
    assert.equal(await input.inputValue(), draft);
    assert.ok(!calls.slice(prior).some(([cmd]) => cmd === "send_prompt"));
  } finally {
    await fresh.close();
  }
  console.log("PASS Host version change offers a fresh page without refreshing or submitting the old draft");
}

async function testHttpContent(page) {
  const { default: ExcelJS } = await import("exceljs");
  const workbook = new ExcelJS.Workbook();
  workbook.addWorksheet("测试").getCell("A1").value = "Starlink";
  workbookData = (await workbook.xlsx.writeBuffer()).toString("base64");
  const before = calls.length;
  await page.getByRole("button", { name: "新建会话", exact: true }).tap();
  const input = page.locator(".home-composer textarea.composer-input").first();
  await input.fill("HTTP 新会话");
  await page.locator(".home-composer .composer-btn.send").first().tap();
  for (let i = 0; i < 80 && !calls.slice(before).some(([cmd]) => cmd === "send_prompt"); i++) await page.waitForTimeout(50);
  assert.equal(calls.slice(before).find(([cmd]) => cmd === "send_prompt")?.[1].threadId, "http-new");
  await page.getByRole("button", { name: "打开工作区", exact: true }).tap();
  const workspace = page.locator(".global-right-dock .workspace-panel");
  await workspace.getByRole("button", { name: "文件", exact: true }).tap();
  await workspace.getByRole("treeitem", { name: "fixture.xlsx", exact: true }).tap();
  await workspace.locator(".workspace-sheet-host, .workspace-error").first().waitFor();
  assert.deepEqual(await workspace.locator(".workspace-error").allTextContents(), []);
  await workspace.locator(".workspace-sheet-host canvas").first().waitFor({ state: "attached" });
  assert.equal(await page.evaluate(() => typeof crypto.randomUUID), "undefined");
  await page.getByText("返回会话", { exact: true }).tap();
  console.log("PASS HTTP creates a chat and imports an XLSX without randomUUID");
}

async function testResumeHostTerminal(page) {
  const cli = {
    ...demoThreadMeta, id: "saved-terminal", title: "反重力历史", terminalThread: true,
    terminalConfig: { mode: "antigravity", agyAccountId: "isolated" }, agyConversationId: "saved-conversation",
  };
  const shell = { ...cli, id: "custom-shell", agyConversationId: null, terminalConfig: { mode: "command", initCommand: "never replay" } };
  const before = calls.length;
  listedThreads = [cli, shell];
  windowTabs = { ...hostLayout("resume", 1, listedThreads, cli), editSession: "viewer", canResumeTerminal: true };
  const button = name => page.getByRole("button", { name, exact: true });
  const notice = page.locator(".remote-terminal-notice");
  const resume = button("恢复目标机 CLI");
  const commands = cmd => calls.slice(before).filter(([c]) => c === cmd).map(([, p]) => p);
  await page.reload();
  await resume.waitFor();
  await page.locator(".html-turn").filter({ hasText: "保留下来的回答" }).waitFor();
  await button("重连终端").tap();
  await resume.waitFor();
  await resume.tap();
  await page.locator(".web-dialog-modal .secondary").tap();
  assert.equal(commands("edit_host_window_tab").length, 0);
  // The viewer must never carry an open confirmation across snapshot changes.
  await resume.tap();
  windowTabs = { ...windowTabs, revision: 2, editSession: "new-viewer" };
  const reads = commands("get_host_window_tabs").length;
  invalidateWindowTabs();
  await page.waitForFunction(() => !!document.querySelector(".web-dialog-modal"));
  for (let n = 0; n < 50 && commands("get_host_window_tabs").length === reads; n++) await page.waitForTimeout(25);
  await button("确认启动").tap();
  await notice.filter({ hasText: "已变化" }).waitFor();
  assert.equal(commands("edit_host_window_tab").length, 0);
  await resume.tap();
  await button("确认启动").tap();
  await button("放大终端").tap();
  await page.locator(".xterm-rows:visible").filter({ hasText: "HOST PTY" }).waitFor();
  const [request] = commands("edit_host_window_tab");
  assert.deepEqual(request.action, { kind: "resumeTerminal", mode: "antigravity", binding: cli.agyConversationId });
  assert.equal(request.threadId, cli.id);
  assert.equal(request.session, "new-viewer");
  assert.deepEqual(commands("terminal_attach").map(p => [p.id, p.expectedThreadId, p.expectedMode]),
    [["restored-pty", cli.id, "antigravity"]]);
  liveTerminals = [];
  exitPty();
  await resume.waitFor();
  liveTerminals = [{ id: "late", threadId: cli.id, cliKind: "antigravity", running: false }];
  emitProgress("terminal:available", cli.id);
  await notice.waitFor({ state: "hidden" });
  for (let n = 0; n < 50 && commands("terminal_attach").length < 2; n++) await page.waitForTimeout(30);
  assert.deepEqual(commands("terminal_attach").map(p => p.id), ["restored-pty", "late"]);
  assert.equal(commands("edit_host_window_tab").length, 1);
  windowTabs = { ...windowTabs, current: shell.id, revision: 3 };
  await page.reload();
  await notice.filter({ hasText: "自定义启动命令" }).waitFor();
  assert.equal(await button("启动目标机终端").count(), 0);
  for (const cmd of ["terminal_create", "terminal_close", "terminal_write", "terminal_write_prompt", "create_thread"]) {
    assert.equal(commands(cmd).length, 0, cmd);
  }
  liveTerminals = [];
  windowTabs = null;
  console.log("PASS target CLI resume, stale confirmation, late PTY, custom command and no replay");
}

// Exercise the public selection surfaces, not the explicit recovery button.
async function testSelectHistoryCli(page) {
  const a = { ...demoThreadMeta, id: "select-cli-A", title: "历史 CLI A", terminalThread: true,
    terminalConfig: { mode: "antigravity", agyAccountId: "original-account" }, agyConversationId: "original-A" };
  const b = { ...a, id: "select-cli-B", title: "历史 CLI B", agyConversationId: "original-B" };
  const text = t => page.getByRole("button", {name:t, exact:true});
  const tab = async t => {
    await text("已打开标签").tap();
    await page.locator(".mobile-tab-main").filter({hasText:t.title}).tap();
  };
  const history = async t => {
    await text("搜索会话").tap();
    await page.locator(".session-manager-row").filter({hasText:t.title}).locator(".session-search-recent-main").tap();
  };
  listedThreads = [a, b];
  // B is the restored view; A exists only in history until deliberately selected.
  windowTabs = { ...hostLayout("selection", 1, [b], b), editSession:"bound-viewer", canResumeTerminal:true };
  const start = calls.length;
  const seen = cmd => calls.slice(start).filter(([c]) => c === cmd).map(([,args]) => args);
  const resumes = () => seen("edit_host_window_tab").filter(p => p.action.kind === "resumeTerminal");
  const observed = async (predicate, message) => {
    for (let n=0; n<120 && !predicate(); n++) await page.waitForTimeout(40);
    assert.ok(predicate(), message);
  };
  liveTerminals = [];
  try {
    await page.reload();
    await text("恢复目标机 CLI").waitFor();
    await text("重连终端").tap();
    await text("恢复目标机 CLI").waitFor();
    assert.equal(resumes().length, 0, "passive restore and attach retry must not launch B");

    await history(a);
    await text("放大终端").waitFor();
    await observed(() => seen("terminal_attach").some(p => p.expectedThreadId === a.id && p.id === "restored-pty"), "A attached");
    assert.deepEqual(resumes().map(p => [p.rootId,p.threadId,p.action]),
      [[a.id,a.id,{kind:"resumeTerminal", mode:"antigravity", binding:"original-A"}]]);
    assert.ok(seen("edit_host_window_tab").some(p => p.action.kind === "open" && p.threadId === a.id));
    assert.equal(await page.locator(".web-dialog-modal").count(), 0);
    await page.waitForFunction(() => !window.history.state?.novaMobile?.layer);
    await page.goBack();
    await page.locator(`[data-pane-thread-id="${b.id}"]`).waitFor();
    await text("恢复目标机 CLI").waitFor();
    assert.equal(resumes().length, 1, "Back must not start B");
    await tab(a);
    await page.locator(`[data-pane-thread-id="${a.id}"]`).waitFor();
    await text("放大终端").waitFor();
    assert.equal(resumes().length, 1, "selecting a live A only attaches");

    // The other stopped tab is not touched until it too is explicitly selected.
    rejectResumeFor = b.id;
    await tab(b);
    await page.locator(".app-toast").filter({hasText:"原 CLI 会话存档不可用"}).waitFor();
    await text("恢复目标机 CLI").waitFor();
    await page.locator(".html-turn").filter({hasText:"保留下来的回答"}).waitFor();
    await page.waitForTimeout(900);
    assert.deepEqual(resumes().map(p => p.threadId), [a.id,b.id], "never replay a failed recovery");
    // A second independently paired mobile viewer also starts passively. Model
    // a desktop opening the same B between the browser's snapshot and Host
    // claim. Both viewers must attach the desktop PTY, never launch A again.
    rejectResumeFor = "";
    const other = await browser.newContext({ viewport:{ width:390, height:844 }, hasTouch:true, isMobile:true });
    try {
      const p2 = await other.newPage();
      p2.setDefaultTimeout(12000);
      await p2.goto(baseUrl + "/starlink/#token=" + pairingCode, {waitUntil:"commit"});
      await p2.getByRole("button", {name:"恢复目标机 CLI",exact:true}).waitFor();
      assert.deepEqual(resumes().map(p => p.threadId), [a.id,b.id]);
      const count = mockResumeStarts;
      let desktopStarts = 0;
      beforeHostResume = id => {
        assert.equal(id,b.id);
        beforeHostResume = null;
        desktopStarts++;
        liveTerminals.push({id:"desktop-B",threadId:id,cliKind:"antigravity",running:false});
      };
      const openB = async p => {
        await p.getByRole("button",{name:"已打开标签",exact:true}).tap();
        await p.locator(".mobile-tab-main").filter({hasText:b.title}).tap();
        await p.getByRole("button",{name:"放大终端",exact:true}).waitFor();
      };
      await Promise.all([openB(page), openB(p2)]);
      await observed(() => seen("terminal_attach").filter(p => p.id === "desktop-B" && p.expectedThreadId === b.id).length === 2,
        "both web viewers attached the same desktop PTY");
      assert.equal(desktopStarts,1);
      assert.equal(mockResumeStarts,count);
      assert.equal(seen("terminal_attach").filter(p => p.id === "desktop-B" && p.expectedThreadId === b.id).length,2);
      assert.deepEqual(liveTerminals.map(t => t.threadId),[a.id,b.id]);
    } finally { beforeHostResume = null; await other.close(); }
    for (const cmd of ["terminal_create","terminal_close","terminal_write","terminal_write_prompt","create_thread"]) {
      assert.deepEqual(seen(cmd), [], cmd);
    }
    console.log("PASS explicit history and tab selection restore only the original CLI; passive Back/retry, live attach, missing archive and no replay");
  } finally { beforeHostResume = null; rejectResumeFor = ""; windowTabs = null; liveTerminals = []; }
}

async function testCompactCli(page) {
  const cli = { ...demoThreadMeta, id: "active-cli", title: "反重力 CLI · 工作区 · " + "长会话标题".repeat(6),
    terminalThread: true, terminalConfig: { mode: "antigravity" }, agyConversationId: "fixture", running: true };
  listedThreads = [cli, ...Array.from({ length: 5 }, (_, i) => ({
    ...demoThreadMeta, id: "stage-" + i, title: "阶段 " + "LongTaskTitle".repeat(i + 1), parentThreadId: cli.id,
  }))];
  windowTabs = { ...hostLayout("busy", 1, [cli], cli), editSession: "phone", personalBots: 2, personalBotIndex: true };
  liveTerminals = [{ id: "busy-pty", cliKind: "antigravity", threadId: cli.id, running: true }];
  const before = calls.length;
  const original = { ...mockSettings };
  mockSettings.theme = "fate-assassin";
  mockSettings.antigravityEnabled = true;
  busyCli = true;
  await page.reload();
  const ui = selector => page.locator(selector);
  const draft = ui(".terminal-composer-input");
  const sheet = ui(".mobile-chat-sheet");
  const back = async overlay => {
    await page.waitForFunction(() => history.state?.novaMobile?.layer === true);
    await page.goBack();
    await overlay.waitFor({ state: "hidden" });
  };
  const reachable = async selector => {
    const covered = await ui(selector).evaluateAll(nodes => nodes.filter(el => {
      const r = el.getBoundingClientRect();
      return r.left < -1 || r.right > innerWidth + 1 || r.top < 0 || r.bottom > innerHeight + 1 ||
        !el.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
    }).map(el => el.className));
    assert.deepEqual(covered, []);
  };
  await ui(".mobile-cli-status").filter({ hasText: "协作 2/2" }).waitFor();
  const effects = ui(".fate-banner .fate-motion");
  if (await effects.getAttribute("aria-pressed") === "false") await effects.tap();
  const text = "保留草稿 " + "UnbrokenEnglishPhrase".repeat(7);
  for (const width of [320, 360, 390, 430]) {
    await page.setViewportSize({ width, height: 821 });
    await draft.fill("");
    await page.waitForFunction(w => {
      const body = document.querySelector(".chat-body");
      return body?.clientWidth === w && body.clientHeight > 500;
    }, width);
    await draft.fill(text);
    await page.setViewportSize({ width, height: 440 });
    await page.waitForFunction(() => document.querySelector(".chat-foot")?.getBoundingClientRect().bottom <= innerHeight + 1);
    assert.equal(await ui(".stage-rail,.terminal-pip-card,.terminal-pip-pill").count(), 0);
    assert.equal(await effects.getAttribute("aria-pressed"), "true");
    assert.ok(await ui(".composer-btn.stop").isEnabled());
    assert.ok(await ui(".composer-btn.send").isEnabled());
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 0);
    await reachable(".mobile-bar button,.mobile-cli-status button,.terminal-composer-bar button,.terminal-composer-input");
    await ui(".mobile-stage-trigger").tap();
    await sheet.locator(".stage-rail-item").last().waitFor();
    assert.equal(await sheet.locator(".stage-rail-item").count(), 6);
    await back(sheet);
    await ui('[aria-label="查看任务详情"]').tap();
    await sheet.getByText("Validator", { exact: true }).waitFor();
    assert.ok(await sheet.evaluate(el => {
      const rows = el.querySelectorAll(".terminal-swarm-worker");
      const body = el.querySelector(".mobile-chat-sheet-body");
      return body.scrollWidth <= body.clientWidth && rows[0].getBoundingClientRect().bottom <= rows[1].getBoundingClientRect().top;
    }));
    await back(sheet);
    await page.getByRole("button", { name: "更多", exact: true }).tap();
    await sheet.getByText("仅填入", { exact: true }).waitFor();
    assert.ok(await sheet.locator(".terminal-composer-fill").isEnabled());
    await reachable(".terminal-mobile-options button");
    if (width === 320) {
      for (const [button, panel] of [[".agy-handoff-pill", ".agy-handoff-popover"], [".agy-quota-pill", ".agy-quota-popover"], [".sdb-wrap button", ".sdb-modal"]]) {
        await sheet.locator(button).first().tap();
        await ui(panel).waitFor();
        await back(ui(panel));
        assert.ok(await sheet.isVisible());
      }
    }
    await sheet.getByText("打开终端", { exact: true }).tap();
    await ui(".xterm-rows:visible").filter({ hasText: "HOST PTY" }).waitFor();
    await back(ui(".terminal-pip-expanded-dialog"));
    assert.equal(await sheet.count(), 0);
    assert.equal(await draft.inputValue(), text);
  }
  await draft.fill("");
  for (const width of [960, 1280]) {
    await page.setViewportSize({ width, height: 821 });
    await ui(".stage-rail").waitFor();
    await ui(".terminal-swarm-panel").waitFor();
    assert.equal(await ui(".mobile-cli-status,.mobile-bar,.mobile-chat-sheet").count(), 0);
  }
  const commands = calls.slice(before).map(([cmd]) => cmd);
  assert.equal(commands.filter(cmd => cmd === "terminal_attach").length, 1);
  assert.ok(!commands.some(cmd => ["terminal_create", "terminal_close", "terminal_write", "terminal_write_prompt"].includes(cmd)));
  Object.assign(mockSettings, original);
  windowTabs = null;
  liveTerminals = [];
  busyCli = false;
  console.log("PASS busy mobile CLI, tasks, stage navigation, More, keyboard-sized viewport, draft and desktop layout");
}

async function testMobileCliResumeAutoSendAndImages(page) {
  const cli = {
    ...demoThreadMeta,
    id: "mobile-resume-cli",
    title: "反重力 CLI · 后台恢复",
    terminalThread: true,
    terminalConfig: { mode: "antigravity", bypassPermissions: true },
    agyConversationId: "conv-resume",
    running: true,
  };
  const originalSettings = { ...mockSettings, terminalMenuItems: [...(mockSettings.terminalMenuItems ?? [])] };
  mockSettings.terminalMenuItems = [
    {
      id: "preset-agy",
      name: "反重力 CLI",
      mode: "antigravity",
      command: "",
      shell: "",
      args: [],
      bypassPermissions: true,
      model: "",
    },
  ];
  listedThreads = [cli];
  windowTabs = hostLayout("cli-resume", 1, [cli], cli);
  liveTerminals = [{ id: "resume-pty", cliKind: "antigravity", threadId: cli.id, running: true }];
  customCliState = { phase: "working", coordinatorBusy: true, hasSwarm: false, subagentCount: 0, taskCount: 0 };
  customCliTurns = [
    { index: 1, prompt: "后台切回前第 1 轮", promptTimestamp: 1000, response: null },
  ];

  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  await page.locator(".html-transcript").filter({ hasText: "后台切回前第 1 轮" }).waitFor();
  for (let i = 0; i < 40 && !calls.some(([cmd, p]) => cmd === "terminal_attach" && p.id === "resume-pty"); i++) {
    await page.waitForTimeout(50);
  }

  // 1) 模拟手机切后台（pagehide + visibilityState=hidden），后台期间 Host 完成回复并触发慢速副视图驱逐。
  const beforeBg = calls.length;
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: false }));
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(120);
  assert.equal(
    calls.slice(beforeBg).some(([cmd]) => cmd === "terminal_detach" || cmd === "terminal_close"),
    false,
    "移动端 pagehide 不应销毁远端终端标签",
  );

  // 模拟后台期间任务完成并因输出积压收到 Detached 通知。
  cli.running = false;
  customCliState = { phase: "idle", coordinatorBusy: false, hasSwarm: false, subagentCount: 0, taskCount: 0 };
  customCliTurns = [
    { index: 1, prompt: "后台切回前第 1 轮", promptTimestamp: 1000, response: "后台期间完成的新回答", responseTimestamp: 2000 },
  ];
  detachPty?.();
  await page.waitForTimeout(80);

  // 2) 切回前台（visibilityState=visible + pageshow）：应保留终端、重挂 PTY、探活并刷新最新轮次。
  await page.evaluate(() => {
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "visible" });
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
  });
  await page.locator(".html-transcript").filter({ hasText: "后台期间完成的新回答" }).waitFor();
  for (let i = 0; i < 40 && !calls.slice(beforeBg).some(([cmd]) => cmd === "terminal_attach"); i++) {
    await page.waitForTimeout(50);
  }
  assert.ok(calls.slice(beforeBg).some(([cmd]) => cmd === "starlink_ping"), "前台切回应发送 starlink_ping 保活探针");
  assert.ok(calls.slice(beforeBg).some(([cmd]) => cmd === "terminal_attach"), "后台被驱逐后切回前台应自动重挂 PTY");
  await page.locator(".terminal-composer-input").fill("切回后仍可发送");
  assert.ok(await page.locator(".terminal-composer .composer-btn.send").isEnabled());
  await page.locator(".terminal-composer-input").fill("");

  // 3) 新建 CLI 会话带手机点号名 JPEG 图片（无 MIME）：应自动发送并走原生图片粘贴而非纯文本路径。
  customCliTurns = [];
  customCliState = null;
  await page.locator('.mobile-bar button[aria-label="新建会话"]').tap();
  await page.locator(".home-composer").filter({ hasText: "反重力 CLI" }).waitFor();

  const jpgBytes = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01]);
  const [homeChooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.locator('.home-composer button[aria-label="添加附件"]').tap(),
  ]);
  await homeChooser.setFiles([{ name: "IMG.2026.12.20", mimeType: "", buffer: jpgBytes }]);
  await page.locator(".home-composer .image-chip img").waitFor();

  const beforeNewCli = calls.length;
  await page.locator(".home-composer textarea.composer-input").fill("帮我看看这张图");
  await page.locator(".home-composer .composer-btn.send").tap();

  for (let i = 0; i < 80 && !calls.slice(beforeNewCli).some(([cmd]) => cmd === "terminal_write_prompt"); i++) {
    await page.waitForTimeout(100);
  }
  const newCliCalls = calls.slice(beforeNewCli);
  const saveCall = newCliCalls.find(([cmd]) => cmd === "save_terminal_attachments");
  const pasteCall = newCliCalls.find(([cmd]) => cmd === "terminal_paste_agy_images");
  const writeCall = newCliCalls.find(([cmd]) => cmd === "terminal_write_prompt");
  assert.ok(saveCall, "新建 CLI 会话应自动保存附件并自动发送");
  assert.equal(saveCall[1].attachments[0].name, "IMG.2026.12.20.jpg");
  assert.equal(saveCall[1].attachments[0].mimeType, "image/jpeg");
  assert.equal(saveCall[1].attachments[0].data, jpgBytes.toString("base64"));
  assert.equal(saveCall[1].attachments[0].uri, undefined);
  assert.ok(pasteCall, "图片应通过 terminal_paste_agy_images 原生图片通道发送");
  assert.ok(pasteCall[1].paths[0].endsWith("IMG.2026.12.20.jpg"));
  assert.ok(writeCall, "新建 CLI 会话应自动调用 terminal_write_prompt 提交首轮消息");
  assert.equal(writeCall[1].text, "帮我看看这张图");
  assert.equal(writeCall[1].submit, "enter");

  // 4) 在 CLI 输入框直接点击「附件」按钮选择无扩展名 Android PNG：应内联预览为图片并走原生图片通道。
  const pngBytes = Buffer.from(DEMO_PNG_BASE64, "base64");
  const [cliChooser] = await Promise.all([
    page.waitForEvent("filechooser"),
    page.locator(".terminal-composer .terminal-composer-attach").first().tap(),
  ]);
  await cliChooser.setFiles([{ name: "1000012345", mimeType: "application/octet-stream", buffer: pngBytes }]);
  await page.locator(".terminal-composer .image-chip img").waitFor();
  assert.equal(await page.locator(".terminal-composer .file-chip").count(), 0);

  const beforeCliImg = calls.length;
  await page.locator(".terminal-composer .composer-btn.send").tap();
  for (let i = 0; i < 60 && !calls.slice(beforeCliImg).some(([cmd]) => cmd === "terminal_write_prompt"); i++) {
    await page.waitForTimeout(100);
  }
  const cliImgCalls = calls.slice(beforeCliImg);
  const cliSave = cliImgCalls.find(([cmd]) => cmd === "save_terminal_attachments");
  const cliPaste = cliImgCalls.find(([cmd]) => cmd === "terminal_paste_agy_images");
  const cliWrite = cliImgCalls.find(([cmd]) => cmd === "terminal_write_prompt");
  assert.ok(cliSave, "CLI 附件按钮选择的图片应带 base64 落盘");
  assert.equal(cliSave[1].attachments[0].name, "1000012345.png");
  assert.equal(cliSave[1].attachments[0].mimeType, "image/png");
  assert.equal(cliSave[1].attachments[0].data, DEMO_PNG_BASE64);
  assert.ok(cliPaste && cliPaste[1].paths[0].endsWith("1000012345.png"));
  assert.ok(cliWrite && cliWrite[1].text === "请查看图片" && !cliWrite[1].text.includes("附件文件"));

  Object.assign(mockSettings, originalSettings);
  listedThreads = [demoThreadMeta];
  windowTabs = null;
  liveTerminals = [];
  customCliTurns = null;
  customCliState = null;
  console.log("PASS mobile CLI background resume, new CLI auto-send, and native image paste over Starlink");
}

async function testHttpTerminal(page) {
  // http://localhost 和回环 IP 都是可信来源，无法复现局域网 HTTP 的 Web Crypto 环境。
  const cli = { ...demoThreadMeta, id: "test-agy", title: "反重力 CLI", terminalThread: true, terminalConfig: { mode: "antigravity" } };
  const shell = { ...demoThreadMeta, id: "test-shell", title: "普通终端", terminalThread: true, terminalConfig: {} };
  listedThreads = [cli, shell];
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`http://starlink.test:${relayPort}/starlink/`);
  assert.deepEqual(await page.evaluate(() => [isSecureContext, typeof crypto.randomUUID, typeof crypto.getRandomValues]),
    [false, "undefined", "function"]);
  await page.locator('input[name="token"]').fill(pairingCode);
  await page.locator('form[action="./login"] button').tap();
  const ids = new Set();
  for (const thread of listedThreads) {
    await page.getByRole("button", { name: "搜索会话", exact: true }).tap();
    await page.locator(".session-manager-row").filter({ hasText: thread.title }).locator(".session-search-recent-main").tap();
    await page.locator(".remote-terminal-notice").filter({ hasText: "未运行" }).waitFor();
    assert.ok(!calls.some(([cmd, p]) => cmd === "terminal_create" && p.threadId === thread.id));
    const start = page.getByRole("button", { name: thread === cli ? "恢复 CLI 会话" : "启动新终端", exact: true });
    await start.tap();
    await page.locator(".web-dialog-modal .secondary").tap();
    assert.ok(!calls.some(([cmd, p]) => cmd === "terminal_create" && p.threadId === thread.id));
    await start.tap();
    await page.getByRole("button", { name: "确认启动" }).tap();
    if (thread === cli) await page.locator('.terminal-pip-icon-btn[aria-label="放大终端"]').tap();
    await page.locator(".xterm-rows:visible").filter({ hasText: "PTY READY" }).waitFor();
    const create = calls.find(([cmd, args]) => cmd === "terminal_create" && args.threadId === thread.id);
    assert.ok(create, "应创建目标会话的终端");
    assert.match(create[1].id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    ids.add(create[1].id);
    assert.equal(await page.locator(".workspace-error").count(), 0);
    if (thread === cli) {
      await page.goBack();
      await page.locator('.terminal-pip-icon-btn[aria-label="放大终端"]').tap();
      await page.getByRole("button", { name: "最小化为状态胶囊" }).tap();
      await page.waitForFunction(() => !history.state?.novaMobile?.layer);
      await page.goBack();
      await page.locator(".home-composer").waitFor();
    }
  }
  assert.equal(ids.size, 2);
  assert.equal(await page.evaluate(() => typeof crypto.randomUUID), "undefined");
  console.log("PASS non-secure HTTP CLI and shell create distinct UUID v4 terminal sessions and receive output");
}

let hostSocket = await connectHost();
// 本地测试域只解析到进程内的中转站，避免代理接管该合成站点。
const noProxy = [process.env.no_proxy || process.env.NO_PROXY, "starlink.test"].filter(Boolean).join(",");
const browser = await chromium.launch({
  headless: true,
  args: relayServer ? ["--host-resolver-rules=MAP starlink.test 127.0.0.1", "--no-proxy-server"] : [],
  env: relayServer ? { ...process.env, NO_PROXY: noProxy, no_proxy: noProxy } : undefined,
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

  if (process.argv.includes("--jeanne-only")) {
    mockSettings.theme = "fate-jeanne";
    await testJeanneAtlas(browser, baseUrl + "/starlink/#token=" + pairingCode);
    await testMobileFate(browser);
  } else if (process.argv.includes("--printed-tool-only")) {
    const prefix = "实际结果 A 已核实。😀\n接下来通过终端核实 B：\n";
    const raw = '[Called tool bash with {"command":"cat STARLINK_RAW_FIXTURE","timeout":12}]\n';
    const text = prefix + raw;
    const mark = {version:1,suffixStartUtf16:prefix.length,sourceUtf16Len:text.length,
      sourceSha256:crypto.createHash("sha256").update(text).digest("hex"),recoveryRequested:true};
    // Real Starlink transport sends the same persisted assistant item
    // returned by the simulated host; no extra fake tool or status row.
    demoThreadFull.items[1] = {id:2,type:"assistant",ts:0,text,printedTool:mark};
    demoThreadFull.items[2] = {...demoThreadFull.items[2],id:4};
    demoThreadFull.items.splice(2,0,{id:3,type:"assistant",ts:0,
      text:'用户要求的原文示例：[Called tool read with {"path":"STARLINK_LEGACY_EXAMPLE"}]'});
    windowTabs = hostLayout("printed-tool-display",1,[demoThreadMeta],demoThreadMeta);
    const openWork = async () => {
      await page.locator(".mobile-bar").waitFor({state:"attached"});
      await page.locator(".home-composer:visible, .chat-foot .composer:visible").first().waitFor();
      if (!await page.locator(".chat-foot .composer").isVisible()) {
        await page.getByRole("button",{name:"搜索会话",exact:true}).click();
        await page.locator(".session-manager-row .session-search-recent-main").first().click();
      }
      await page.locator(".chat-foot .composer").waitFor();
    };
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode,{waitUntil:"commit"});
    await openWork();
    const checkFolded = async (width) => {
      const row=page.locator('[data-item-id="2"]').first();
      const card=row.locator(".ht-printed-tool");
      await card.waitFor();
      assert.equal(await page.locator('[data-item-id="2"]').count(),1);
      assert.equal((await row.innerText()).includes("STARLINK_RAW_FIXTURE"),false);
      assert.ok((await page.locator('[data-item-id="3"]').innerText()).includes("STARLINK_LEGACY_EXAMPLE"));
      const toggle=card.getByRole("button");
      if(process.env.TEST_OUTPUT_DIR) {
        fs.mkdirSync(process.env.TEST_OUTPUT_DIR,{recursive:true});
        await page.screenshot({path:path.join(process.env.TEST_OUTPUT_DIR,"starlink-printed-"+width+"-folded.png")});
      }
      await toggle.click();
      assert.equal(await card.locator("pre").textContent(),raw);
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
      if(process.env.TEST_OUTPUT_DIR) {
        fs.mkdirSync(process.env.TEST_OUTPUT_DIR,{recursive:true});
        await page.screenshot({path:path.join(process.env.TEST_OUTPUT_DIR,"starlink-printed-"+width+".png")});
      }
      await toggle.click();
      assert.equal((await row.innerText()).includes("STARLINK_RAW_FIXTURE"),false);
    };
    for(const width of [320,390,1280]) {
      await page.setViewportSize({width,height:844});
      await checkFolded(width);
    }
    await page.setViewportSize({width:390,height:844});
    await page.reload({waitUntil:"commit"});
    await openWork();
    await checkFolded("reload");
    assert.deepEqual(pageErrors.filter(msg=>!msg.startsWith("[console.error]")),[]);
    console.log("PASS actual Starlink relay mobile/desktop, optional same-row source metadata, reload and raw legacy example");
  } else if (process.argv.includes("--printed-tool-stream-only")) {
    const live={...demoThreadMeta,id:"progress",title:"流式原文回归",running:true};
    listedThreads=[live];windowTabs=hostLayout("printed-tool-stream",1,[live],live);
    const items=[{id:1,type:"user",ts:0,text:"继续核实尚未完成的本地任务。"}];
    progressItems=items;
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode,{waitUntil:"commit"});
    await page.locator(".chat-foot .composer").waitFor();
    const row=page.locator('[data-item-id="2"]').first();
    const prefix="真实结果 A 已核实。😀\n接下来还需要通过终端核实 B：\n";
    const raw='[Called tool bash with {"command":"cat STARLINK_STREAM_RAW_FIXTURE","timeout":12}]\n';
    const full=prefix+raw;
    const waitFrames=()=>page.evaluate(async()=>{for(let i=0;i<8;i++)await new Promise(requestAnimationFrame)});
    const upsert=item=>{
      const index=items.findIndex(x=>x.id===item.id);
      if(index<0)items.push(item);else items[index]=item;
      emitProgress("acp:update",{threadId:live.id,op:{t:"upsert",item}});
    };
    const delta=text=>{
      items[1].text+=text;
      emitProgress("acp:update",{threadId:live.id,op:{t:"delta",itemId:2,text}});
    };
    // Runs before the UI is initialized on the in-flight reload as well.
    const installProbe=()=>{
      window.__printedLeaks=[];
      const sample=()=>{
        const text=document.querySelector('[data-item-id="2"]')?.innerText??"";
        if(text.includes("[Called tool")||text.includes("STARLINK_STREAM_RAW_FIXTURE"))window.__printedLeaks.push(text);
      };
      window.__printedObserver=new MutationObserver(sample);
      window.__printedObserver.observe(document,{childList:true,characterData:true,subtree:true});
      window.__printedSampling=setInterval(sample,16);
    };
    await page.evaluate(installProbe);
    await page.addInitScript(installProbe);
    const collectLeaks=()=>page.evaluate(()=>{
      window.__printedObserver.disconnect();clearInterval(window.__printedSampling);
      return window.__printedLeaks;
    });
    upsert({type:"assistant",id:2,ts:0,text:prefix});
    await row.getByText(/真实结果 A 已核实/).waitFor();
    for(const width of [320,390,1280]) {
      await page.setViewportSize({width,height:844});
      // First width carries the actual split provider/relay updates. Later
      // resizes exercise the same still-unconfirmed full snapshot.
      if(width===320) {
        let at=0;
        for(const end of [1,7,12,18,raw.indexOf("FIXTURE")+3,raw.length]) {
          delta(raw.slice(at,end));at=end;
          await waitFrames();await page.waitForTimeout(250);
        }
      }
      await waitFrames();
      await page.waitForTimeout(750);
      assert.ok(!(await row.innerText()).includes("STARLINK_STREAM_RAW_FIXTURE"),"the full unconfirmed raw snapshot must not flash");
      assert.equal(await row.locator(".ht-printed-tool").count(),0);
    }
    assert.equal(items[1].text,full);
    assert.deepEqual(await collectLeaks(),[],"no emitted DOM frame may expose the protocol before confirmation");
    // While still running, reopen the actual view against the unannotated
    // persisted source. The first frame must not flash the raw text either.
    await page.reload({waitUntil:"commit"});
    await row.getByText(/真实结果 A 已核实/).waitFor();
    await waitFrames();await page.waitForTimeout(750);
    assert.equal((await row.innerText()).includes("STARLINK_STREAM_RAW_FIXTURE"),false);
    const mark={version:1,suffixStartUtf16:prefix.length,sourceUtf16Len:full.length,
      sourceSha256:crypto.createHash("sha256").update(full).digest("hex"),recoveryRequested:true};
    upsert({...items[1],printedTool:mark});
    await row.locator(".ht-printed-tool-toggle").waitFor();
    await waitFrames();
    assert.deepEqual(await collectLeaks(),[],"no frame on live reload through authoritative marker may expose the protocol");
    await row.locator(".ht-printed-tool-toggle").click();
    assert.equal(await row.locator("pre").textContent(),raw);
    await row.locator(".ht-printed-tool-toggle").click();
    assert.equal((await row.innerText()).includes("STARLINK_STREAM_RAW_FIXTURE"),false);
    // The exact previously received full raw source is persisted in the
    // simulated host. A real Starlink reload must retrieve it with its marker.
    const realTool={type:"tool",id:3,ts:0,kind:"read",title:"Lyra / read",toolCallId:"actual-read-b",
      status:"completed",locations:[],content:[{type:"content",content:{type:"text",text:"STARLINK_REAL_RECEIPT"}}]};
    upsert(realTool);
    await page.locator(".ht-process-fold").click();
    await page.locator('[data-item-id="3"]').waitFor();
    assert.equal(await page.locator('[data-item-id="3"]').getAttribute("data-status"),"completed");
    upsert({type:"assistant",id:4,ts:0,text:"实际读取完成。"});
    upsert({type:"system",id:5,ts:0,level:"answer-boundary",text:""});
    live.running=false;
    upsert({type:"turn",id:6,ts:0,durationMs:2300,stopReason:"end_turn"});
    emitProgress("acp:turn",{threadId:live.id,running:false});
    await page.reload({waitUntil:"commit"});
    await page.locator(".ht-turn-fold").first().waitFor();
    if(!await row.isVisible())await page.locator(".ht-turn-fold").first().click();
    await row.locator(".ht-printed-tool-toggle").waitFor();
    assert.equal((await row.innerText()).includes("STARLINK_STREAM_RAW_FIXTURE"),false);
    await row.locator(".ht-printed-tool-toggle").click();
    assert.equal(await row.locator("pre").textContent(),raw);
    // In a new unverified/aborted turn the host never supplies the marker.
    // On its actual turnaround, the original text is restored rather than
    // staying hidden (including interrupted snapshots restored by reload).
    for(const reason of ["cancelled","end_turn"]) {
      live.running=true;
      items.splice(1,items.length-1,{type:"assistant",id:2,ts:0,text:full});
      await page.reload({waitUntil:"commit"});
      await row.getByText(/真实结果 A 已核实/).waitFor();
      await waitFrames();
      assert.equal((await row.innerText()).includes("STARLINK_STREAM_RAW_FIXTURE"),false);
      if(reason==="end_turn") upsert({type:"system",id:3,ts:0,level:"answer-boundary",text:""});
      live.running=false;
      upsert({type:"turn",id:4,ts:0,durationMs:2300,stopReason:reason});
      emitProgress("acp:turn",{threadId:live.id,running:false,stopReason:reason});
      await row.getByText(/STARLINK_STREAM_RAW_FIXTURE/).first().waitFor();
      assert.equal(await row.locator(".ht-printed-tool").count(),0);
      await page.reload({waitUntil:"commit"});
      await row.getByText(/STARLINK_STREAM_RAW_FIXTURE/).first().waitFor();
      assert.equal(await row.locator(".ht-printed-tool").count(),0);
    }
    // An overlong possible protocol and a closed root object followed by
    // normal same-line text are not awaited until the entire turn stops.
    // Keep the exact raw snapshot in the simulated host while applying real
    // incremental relay events. This test uses multibyte text at the byte
    // boundary, so counting UTF-16 code units would fail.
    const startPayload='bash with {"command":"STARLINK_CAP_FIXTURE';
    const available=8189-Buffer.byteLength("[Called tool "+startPayload);
    const capPartial='[Called tool '+startPayload+'界'.repeat(Math.floor(available/3))+'x'.repeat(available%3);
    const closed='[Called tool bash with '+JSON.stringify({command:'STARLINK_SUFFIX_FIXTURE } ] " \\ end'})+']';
    for(const [initial,suffix,visible] of [
      [capPartial,'xxxx','STARLINK_CAP_FIXTURE'],
      [closed,' 普通后续结论','普通后续结论'],
    ]) {
      live.running=true;
      items.splice(1,items.length-1,{type:"assistant",id:2,ts:0,text:prefix+initial});
      await page.reload({waitUntil:"commit"});
      await row.getByText(/真实结果 A 已核实/).waitFor();
      await waitFrames();
      assert.equal((await row.innerText()).includes(initial.includes('STARLINK_CAP_FIXTURE')?'STARLINK_CAP_FIXTURE':'STARLINK_SUFFIX_FIXTURE'),false);
      assert.deepEqual(await collectLeaks(),[],"valid bounded in-flight source is hidden");
      delta(suffix);
      await row.getByText(new RegExp(visible)).first().waitFor({timeout:4000});
      assert.equal(await row.locator(".ht-printed-tool-pending").count(),0);
      assert.equal(await row.locator(".ht-printed-tool").count(),0);
    }
    // The bridge emits reasoning separately as Thought items, not as
    // assistant snapshots. Replay a real stream shape matching the user's
    // completed thought and mixed MCP/bash printed records.
    const thoughtPrefix="I should inspect Vega task outputs.\n";
    const thoughtRaw=[
      '[Called tool mcp with {"op":"describe","server":"vega","tool":"list_targets"}]',
      '[Called tool mcp with {"op":"describe","server":"vega","tool":"send_message"}]',
      '[Called tool mcp with {"op":"describe","server":"vega","tool":"read_reply"}]',
      '[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_tasks"}]',
      '[Called tool mcp with {"op":"describe","server":"vega","tool":"nova_result"}]',
      '[Called tool mcp with {"op":"call","server":"vega","tool":"list_targets","arguments":{}}]',
      '[Called tool bash with {"command":"git status; printf STARLINK_THOUGHT_RAW","timeout":60}]',
    ].join("\n")+"\n";
    const thoughtOriginal=thoughtPrefix+thoughtRaw;
    live.running=true;
    items.splice(1,items.length-1,{type:"thought",id:2,ts:0,text:thoughtPrefix});
    await page.setViewportSize({width:390,height:844});
    await page.reload({waitUntil:"commit"});
    const turn=page.locator(".html-turn").last();
    const thoughtFold=turn.locator(".ht-process-fold");
    await thoughtFold.waitFor();
    const startThoughtProbe=()=>page.evaluate(()=>{
      window.__thoughtLeaks=[];
      const sample=()=>{
        const current=[...document.querySelectorAll(".html-turn")].at(-1);
        const visible=current?.innerText??"";
        const titles=[...(current?.querySelectorAll(".ht-live-preview[title]")??[])]
          .map(el=>el.getAttribute("title")??"");
        if(visible.includes("[Called tool")||titles.some(title=>title.includes("[Called tool"))) {
          window.__thoughtLeaks.push({visible:visible.slice(0,2000),titles});
        }
      };
      window.__thoughtObserver=new MutationObserver(sample);
      window.__thoughtObserver.observe(document,{childList:true,characterData:true,attributes:true,attributeFilter:["title"],subtree:true});
      window.__thoughtSampler=setInterval(sample,16);
    });
    const stopThoughtProbe=()=>page.evaluate(()=>{
      window.__thoughtObserver.disconnect();clearInterval(window.__thoughtSampler);
      return window.__thoughtLeaks;
    });
    const thoughtNoLeak=async()=>{
      await waitFrames();await page.waitForTimeout(250);
      assert.ok(!(await turn.innerText()).includes("[Called tool"),"raw printed MCP/bash must not flash in reasoning");
      for(const title of await turn.locator(".ht-live-preview").evaluateAll(els=>els.map(e=>e.getAttribute("title")))) {
        assert.ok(!title?.includes("[Called tool"));
      }
    };
    await startThoughtProbe();
    let at=0;
    for(const end of [1,7,12,18,thoughtRaw.indexOf("send_message")+5,thoughtRaw.length]) {
      delta(thoughtRaw.slice(at,end));at=end;
      await thoughtNoLeak();
    }
    await thoughtFold.click();
    if(!await row.locator(".ht-thought-body").isVisible())await row.locator(".ht-thought-fold").click();
    await row.getByText(/I should inspect Vega task outputs/).waitFor();
    await thoughtNoLeak();
    assert.deepEqual(await stopThoughtProbe(),[],"no painted thought preview, title or DOM mutation may reveal printed text");
    await row.locator(".ht-printed-thought button").click();
    assert.equal(await row.locator(".ht-printed-thought pre").textContent(),thoughtRaw);
    await row.locator(".ht-printed-thought button").click();
    await thoughtNoLeak();
    upsert({type:"tool",id:3,ts:0,kind:"other",title:"Lyra / mcp",toolCallId:"actual-mcp",status:"completed",locations:[],
      content:[{type:"content",content:{type:"text",text:"STARLINK_REAL_MCP_RECEIPT"}}]});
    const actualMcp=page.locator('[data-item-id="3"]');
    await actualMcp.waitFor(); assert.equal(await actualMcp.getAttribute("data-status"),"completed");
    await actualMcp.locator(".ht-tool-line").click();
    await actualMcp.getByText(/STARLINK_REAL_MCP_RECEIPT/).waitFor();
    upsert({type:"assistant",id:4,ts:0,text:"已取得真实工具结果。"});
    upsert({type:"system",id:5,ts:0,level:"answer-boundary",text:""});
    live.running=false;
    upsert({type:"turn",id:6,ts:0,durationMs:2300,stopReason:"end_turn"});
    emitProgress("acp:turn",{threadId:live.id,running:false,stopReason:"end_turn"});
    assert.equal(items[1].text,thoughtOriginal);
    for(const width of [390,1280]) {
      await page.setViewportSize({width,height:844});
      await page.reload({waitUntil:"commit"});
      const turnFold=turn.locator(".ht-turn-fold");
      await turnFold.waitFor();
      if(await turnFold.getAttribute("aria-expanded")==="false")await turnFold.click();
      if(await thoughtFold.getAttribute("aria-expanded")==="false")await thoughtFold.click();
      if(await row.locator(".ht-thought-fold").getAttribute("aria-expanded")==="false")await row.locator(".ht-thought-fold").click();
      await row.getByText(/I should inspect Vega task outputs/).waitFor();
      assert.ok(!(await row.innerText()).includes("[Called tool"),"completed thought replay folds without a new host marker");
      await row.locator(".ht-printed-thought button").click();
      assert.equal(await row.locator(".ht-printed-thought pre").textContent(),thoughtRaw);
      await row.locator(".ht-printed-thought button").click();
    }
    assert.deepEqual(pageErrors.filter(msg=>!msg.startsWith("[console.error]")),[]);
    // New provider-layer envelope is emitted atomically with an exact v2
    // marker. Starlink must never reveal a raw command on live paint/reload.
    const v2raw=[
      '[Called tool read with {"path":"a.txt"}]',
      '[Called tool mcp with {"op":"call","server":"fixture","tool":"lookup","arguments":{}}]',
      '[Called tool bash with {"command":"echo STARLINK_ENVELOPE_FIXTURE"}]',
    ].join("\n");
    const v2mark={version:2,suffixStartUtf16:0,endUtf16:v2raw.length,sourceUtf16Len:v2raw.length,
      sourceSha256:crypto.createHash("sha256").update(v2raw).digest("hex"),recordCount:3,thinking:false,recoveryRequested:false};
    live.running=true;items.splice(1,items.length-1);
    await page.setViewportSize({width:390,height:844});await page.reload({waitUntil:"commit"});
    await page.locator(".chat-foot .composer").waitFor();
    upsert({type:"assistant",id:2,ts:0,text:v2raw,printedTool:v2mark});
    await row.locator(".ht-printed-tool-toggle").waitFor();await waitFrames();await page.waitForTimeout(250);
    assert.deepEqual(await collectLeaks(),[],"atomic provider marker must not flash a raw command");
    upsert({...items[1],printedTool:{...v2mark,recoveryRequested:true}});
    for(const width of [390,1280]){
      await page.setViewportSize({width,height:844});await page.reload({waitUntil:"commit"});
      await row.locator(".ht-printed-tool-toggle").waitFor();await waitFrames();await page.waitForTimeout(250);
      assert.deepEqual(await collectLeaks(),[],"v2 exact replay should never expose raw in any frame");
      assert.equal((await row.innerText()).includes("STARLINK_ENVELOPE_FIXTURE"),false);
      await row.locator(".ht-printed-tool-toggle").click();
      assert.equal(await row.locator("pre").textContent(),v2raw);
      await row.locator(".ht-printed-tool-toggle").click();
    }
    assert.equal(items[1].text,v2raw);
    assert.deepEqual(pageErrors.filter(msg=>!msg.startsWith("[console.error]")),[]);
    console.log("PASS real Starlink relay split stream + running reload with no exposed frame, exact raw retained, marked reload folds and unverified/cancelled history restores; v2 atomic envelope");
  } else if (process.argv.includes("--resume-only")) {
    page.setDefaultTimeout(12000);
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode, { waitUntil: "commit" });
    await page.locator(".mobile-bar").waitFor();
    await testMirroredTerminal(page);
    await testResumeHostTerminal(page);
    await testSelectHistoryCli(page);
    assert.deepEqual(pageErrors.filter(msg => !msg.startsWith("[console.error]")), []);
  } else if (process.argv.includes("--progress-only")) {
    page.setDefaultTimeout(12000);
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode, { waitUntil: "commit" });
    await page.locator(".mobile-bar").waitFor();
    await testMobileProgress(page);
    assert.deepEqual(pageErrors.filter(msg => !msg.startsWith("[console.error]")), []);
  } else if (process.argv.includes("--bot-only")) {
    page.setDefaultTimeout(12000);
    await page.goto(baseUrl + "/starlink/#token=" + pairingCode, { waitUntil: "commit" });
    await page.locator(".mobile-bar").waitFor();
    await testPairedBot(page);
    await testBotSidebarAndRecovery(page);
    assert.deepEqual(pageErrors.filter(msg => !msg.startsWith("[console.error]")), []);
  } else {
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
    if (relayServer) assert.equal(page.url(), baseUrl + "/starlink/");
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
    assert.ok((await context.cookies()).some(c => c.name === "starlink_token" && c.httpOnly));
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
    await page.getByRole("button", { name: "搜索会话", exact: true }).click();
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
      windowTabs = hostLayout("after-restart", 1, [demoThreadMeta], demoThreadMeta);
      await new Promise(resolve => setTimeout(resolve, 300));
      hostSocket = await connectHost();
      await page.waitForFunction(() => !document.body.innerText.includes("正在重连"));
      for (let i = 0; i < 60 && !calls.slice(prior).some(([cmd]) => cmd === "report_activity"); i++) {
        await page.waitForTimeout(100);
      }
      assert.equal(clients.size, 2);
      await page.locator(".mobile-current").filter({ hasText: "1 个标签" }).waitFor();
      assert.ok(calls.slice(prior).some(([cmd]) => cmd === "get_host_window_tabs"));
      windowTabs = null;
      assert.ok(calls.slice(prior).some(([cmd]) => cmd === "report_activity"));
      assert.equal(await input.inputValue(), "保留草稿\n");
      console.log("PASS Host restart with fresh client ID, activity recovery, retained draft");
    }
    await page.getByRole("button", { name: "打开工作区", exact: true }).click();
    await page.locator(".global-right-dock .workspace-panel").waitFor();
    const workspace = page.locator(".global-right-dock .workspace-panel");
    assert.equal(await workspace.getByRole("button", { name: "Flow", exact: true }).count(), 0);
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
    if (relayServer) {
      const openMode = async () => {
        await page.locator(".settings-tab").getByText("浏览器 / 电脑", {exact: true}).click();
        return page.getByRole("combobox", {name: /默认浏览器模式/});
      };
      const reopenSettings = async () => {
        if (!(await page.locator('.rail-btn[aria-label="设置"]').isVisible())) {
          await page.getByRole("button", {name: "打开导航", exact: true}).click();
        }
        await page.locator('.rail-btn[aria-label="设置"]').click();
      };
      assert.equal(await page.getByLabel("无头浏览器（双引擎智能模式）", {exact:true}).count(), 0);
      const previous = mockSettings.headlessBrowserEnabled ? "smart" : "headed";
      const alternate = previous === "smart" ? "headed" : "smart";
      const mode = await openMode();
      assert.equal(await mode.inputValue(), previous);
      await mode.selectOption(alternate);
      await page.locator('.settings-modal .modal-foot').getByRole("button", {name:"取消", exact:true}).click();
      await reopenSettings();
      assert.equal(await (await openMode()).inputValue(), previous);
      await mode.selectOption(alternate);
      await page.locator('.settings-modal .modal-foot').getByRole("button", {name:"保存", exact:true}).click();
      await page.locator(".settings-modal").waitFor({state:"hidden"});
      assert.equal(mockSettings.headlessBrowserEnabled, alternate === "smart");
      await reopenSettings();
      assert.equal(await (await openMode()).inputValue(), alternate);
      await mode.selectOption(previous);
      await page.locator('.settings-modal .modal-foot').getByRole("button", {name:"保存", exact:true}).click();
      await page.locator(".settings-modal").waitFor({state:"hidden"});
      assert.equal(mockSettings.headlessBrowserEnabled, previous === "smart");
      await reopenSettings();
      console.log("PASS host browser mode only in settings, cancel and persist both modes");
      await testTerminalSettings(page);
    }
    await page.locator(".settings-tab").getByText("高级选项", { exact: true }).click();
    const scheduler = page.locator(".settings-group").filter({ hasText: "Lyra 调度" }).locator("select");
    await scheduler.waitFor();
    assert.deepEqual(await scheduler.locator("option").evaluateAll(options => options.map(o => o.value)), ["default", "ctf"]);
    assert.equal(await scheduler.inputValue(), "ctf");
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
    if (relayServer) {
      await testMobileFate(browser);
      await testRestoredTabs(page, snapshot);
      await testHostWindowTabs(page);
      await testMobileProgress(page);
      await testMobileHistory(page);
      await testCloseHostTab(page);
      await testWritableHostTabs(page);
      await testPairedBot(page);
      await testBotSidebarAndRecovery(page);
      await testMirroredTerminal(page);
      await testResumeHostTerminal(page);
      await testSelectHistoryCli(page);
      await testCompactCli(page);
      await testMobileCliResumeAutoSendAndImages(page);
      await testHttpTerminal(page);
      await testHttpContent(page);
      await testThemeReload(browser);
      await testThemeCache(browser);
      await testPageUpgrade(page);
    }
    if (!relayServer) {
      await page.setViewportSize({width: 390, height: 844});
      await page.getByRole("button", {name:"打开导航", exact:true}).click();
      await page.locator('.rail-btn[aria-label="设置"]').click();
      await page.locator(".settings-tab").getByText("Starlink", {exact:true}).click();
      await page.getByRole("button", {name:"断开连接", exact:true}).click();
      await page.locator('form[action="./login"]').waitFor();
      assert.equal((await context.cookies()).some(c => c.name === "starlink_token"), false);
      const after = calls.length;
      await page.waitForTimeout(1500);
      assert.equal(calls.length, after);
      console.log("PASS logout stops calls and clears cookie");
      await testHostIsolation(context);
    }
    assert.deepEqual(pageErrors.filter(msg => !msg.startsWith("[console.error]")), []);
    console.log("PASS Starlink QR / mobile sessions / image / workspace / settings / wide-screen draft");
  } catch (error) {
    await snapshot("failure");
    console.error({ pageErrors, failedUrls, commands: calls.map(([cmd]) => cmd).slice(-40) });
    console.error((await page.locator("body").innerText()).slice(0, 600));
    throw error;
  }
  }
} finally {
  await browser.close();
  hostSocket.destroy();
  relayServer?.closeAllConnections();
  relayServer?.close();
}
