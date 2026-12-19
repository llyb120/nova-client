import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build } from "esbuild";
import { chromium } from "playwright-core";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));
const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const storeSource = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const appToastStart = appSource.indexOf("export function AppToast()");
const appToastEnd = appSource.indexOf("\nexport default function App()", appToastStart);
assert.ok(appToastStart >= 0 && appToastEnd > appToastStart, "AppToast source located in src/App.tsx");
const appToastSnippet = appSource.slice(appToastStart, appToastEnd);

/** 将 src/schedule.ts（剥离 Tauri 运行时依赖）编译为可在 Node 直接导入的 ESM 模块，用于纯函数单元测试。 */
async function loadScheduleModule() {
  const { outputFiles } = await build({
    entryPoints: [fileURLToPath(new URL("../src/schedule.ts", import.meta.url))],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
    plugins: [
      {
        name: "mock-tauri-unit",
        setup(builder) {
          builder.onResolve({ filter: /^@tauri-apps\/api\/(core|event)$/ }, ({ path }) => ({
            path,
            namespace: "mock",
          }));
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => ({
            loader: "js",
            contents:
              path === "@tauri-apps/api/core"
                ? "export const invoke = async () => { throw new Error('unexpected invoke in unit test'); };"
                : "export const listen = async () => () => {};",
          }));
        },
      },
    ],
  });
  const encoded = Buffer.from(outputFiles[0].text, "utf8").toString("base64");
  return import(`data:text/javascript;base64,${encoded}`);
}

const scheduleMod = await loadScheduleModule();

// ======================== 1. Pure Unit Tests (src/schedule.ts) ========================

test("formatScheduleRuleSummary formats all 6 rule kinds accurately", () => {
  const { formatScheduleRuleSummary } = scheduleMod;
  const fixedTs = new Date(2026, 11, 8, 9, 5, 0, 0).getTime();
  assert.equal(formatScheduleRuleSummary({ kind: "once", runAt: fixedTs }), "单次 · 12-08 09:05");

  assert.equal(formatScheduleRuleSummary({ kind: "interval", everyMinutes: 30 }), "每 30 分钟");
  assert.equal(formatScheduleRuleSummary({ kind: "interval", everyMinutes: 60 }), "每 1 小时");
  assert.equal(formatScheduleRuleSummary({ kind: "interval", everyMinutes: 90 }), "每 1 小时 30 分钟");

  assert.equal(formatScheduleRuleSummary({ kind: "daily", hour: 9, minute: 0 }), "每天 09:00");
  assert.equal(
    formatScheduleRuleSummary({ kind: "daily", hour: 8, minute: 30, weekdaysOnly: true }),
    "工作日 08:30",
  );

  assert.equal(
    formatScheduleRuleSummary({ kind: "weekly", daysOfWeek: [5, 1, 3, 1], hour: 14, minute: 30 }),
    "每周一、三、五 14:30",
  );
  assert.equal(
    formatScheduleRuleSummary({ kind: "weekly", daysOfWeek: [1, 2, 3, 4, 5], hour: 9, minute: 0 }),
    "工作日 09:00",
  );
  assert.equal(
    formatScheduleRuleSummary({ kind: "weekly", daysOfWeek: [6, 7], hour: 10, minute: 15 }),
    "周末 10:15",
  );
  assert.equal(
    formatScheduleRuleSummary({ kind: "weekly", daysOfWeek: [1, 2, 3, 4, 5, 6, 7], hour: 7, minute: 0 }),
    "每天 07:00",
  );

  assert.equal(
    formatScheduleRuleSummary({ kind: "monthly", dayOfMonth: 15, hour: 9, minute: 0 }),
    "每月15日 09:00",
  );
  assert.equal(
    formatScheduleRuleSummary({ kind: "monthly", dayOfMonth: "last", hour: 23, minute: 30 }),
    "每月最后一天 23:30",
  );

  assert.equal(
    formatScheduleRuleSummary({ kind: "cron", expression: "0 9 * * 1-5" }),
    "Cron · 0 9 * * 1-5",
  );
});

test("isFrequentTask classifies high-frequency intervals and crons", () => {
  const { isFrequentTask } = scheduleMod;
  assert.equal(isFrequentTask({ kind: "interval", everyMinutes: 15 }), true);
  assert.equal(isFrequentTask({ kind: "interval", everyMinutes: 60 }), true);
  assert.equal(isFrequentTask({ kind: "interval", everyMinutes: 179 }), true);
  assert.equal(isFrequentTask({ kind: "interval", everyMinutes: 180 }), false);

  assert.equal(isFrequentTask({ kind: "cron", expression: "*/15 * * * *" }), true);
  assert.equal(isFrequentTask({ kind: "cron", expression: "0 * * * *" }), true);
  assert.equal(isFrequentTask({ kind: "cron", expression: "0 9,18 * * 1-5" }), false);
  assert.equal(isFrequentTask({ kind: "cron", expression: "0 9 * * *" }), false);

  assert.equal(isFrequentTask({ kind: "daily", hour: 9, minute: 0 }), false);
  assert.equal(isFrequentTask({ kind: "weekly", daysOfWeek: [1], hour: 9, minute: 0 }), false);
  assert.equal(isFrequentTask({ kind: "monthly", dayOfMonth: 1, hour: 9, minute: 0 }), false);
  assert.equal(isFrequentTask({ kind: "once", runAt: Date.now() }), false);
});

test("getWeekBounds always returns Monday-to-Sunday bounds for any weekday", () => {
  const { getWeekBounds } = scheduleMod;
  // 2026-12-07 is Monday, 2026-12-09 is Wednesday, 2026-12-13 is Sunday
  for (const day of [7, 9, 13]) {
    const anchor = new Date(2026, 11, day, 15, 22, 0, 0).getTime();
    const bounds = getWeekBounds(anchor);
    assert.equal(bounds.days.length, 7);
    const mon = new Date(bounds.days[0]);
    const sun = new Date(bounds.days[6]);
    const nextMon = new Date(bounds.toMs);
    assert.equal(mon.getFullYear(), 2026);
    assert.equal(mon.getMonth(), 11);
    assert.equal(mon.getDate(), 7);
    assert.equal(mon.getDay(), 1, "starts on Monday");
    assert.equal(sun.getDate(), 13);
    assert.equal(sun.getDay(), 0, "ends on Sunday");
    assert.equal(bounds.fromMs, bounds.days[0]);
    assert.equal(nextMon.getDate(), 14);
  }
});

test("getMonthGridBounds builds 42-cell 6x7 Monday-aligned month matrix", () => {
  const { getMonthGridBounds } = scheduleMod;
  // Dec 2026 starts on Tuesday (1 leading day: Nov 30)
  const anchor = new Date(2026, 11, 10).getTime();
  const now = new Date(2026, 11, 7, 10, 0).getTime();
  const grid = getMonthGridBounds(anchor, now);
  assert.equal(grid.year, 2026);
  assert.equal(grid.month, 11);
  assert.equal(grid.cells.length, 42);
  assert.equal(new Date(grid.cells[0].dayStart).getDay(), 1, "first cell is Monday");
  assert.equal(grid.cells[0].dateNum, 30);
  assert.equal(grid.cells[0].inMonth, false);
  assert.equal(grid.cells[1].dateNum, 1);
  assert.equal(grid.cells[1].inMonth, true);
  assert.equal(grid.cells.filter((c) => c.inMonth).length, 31);
  const todayCells = grid.cells.filter((c) => c.isToday);
  assert.equal(todayCells.length, 1);
  assert.equal(todayCells[0].dateNum, 7);
});

test("assignOccurrenceLanes assigns up to 3 parallel lanes and clusters overflow", () => {
  const { assignOccurrenceLanes } = scheduleMod;
  const dayStart = new Date(2026, 11, 7, 0, 0, 0, 0).getTime();
  const at = (h, m) => dayStart + (h * 60 + m) * 60_000;

  // 5 overlapping events around 09:00..09:20 -> 3 visible lanes + 2 hidden overflow;
  // plus 1 isolated event at 14:00 -> lane 0, laneCount 1
  const items = [
    { id: "a", at: at(9, 0) },
    { id: "b", at: at(9, 5) },
    { id: "c", at: at(9, 10) },
    { id: "d", at: at(9, 15) },
    { id: "e", at: at(9, 20) },
    { id: "f", at: at(14, 0) },
  ];

  const layout = assignOccurrenceLanes(items, dayStart, 45, 3);
  assert.equal(layout.visible.length, 4);
  const morning = layout.visible.filter((v) => v.item.id !== "f");
  assert.equal(morning.length, 3);
  assert.deepEqual(
    morning.map((v) => v.lane),
    [0, 1, 2],
  );
  assert.ok(morning.every((v) => v.laneCount === 3));

  assert.equal(layout.overflows.length, 1);
  assert.equal(layout.overflows[0].startMinutes, 540);
  assert.deepEqual(
    layout.overflows[0].hidden.map((h) => h.id),
    ["d", "e"],
  );

  const afternoon = layout.visible.find((v) => v.item.id === "f");
  assert.ok(afternoon);
  assert.equal(afternoon.lane, 0);
  assert.equal(afternoon.laneCount, 1);
});

test("dirBasename handles Windows, POSIX, trailing slashes, and empty paths", () => {
  const { dirBasename } = scheduleMod;
  assert.equal(dirBasename("D:\\code\\nova-client-master"), "nova-client-master");
  assert.equal(dirBasename("D:\\code\\nova-client-master\\"), "nova-client-master");
  assert.equal(dirBasename("/home/dev/workspace/"), "workspace");
  assert.equal(dirBasename(""), "未选择目录");
});

test("store.ts wires clickable schedule toasts and resets view on acp:notify-open", () => {
  assert.match(storeSource, /listen<\{ threadId: string \}>\("acp:notify-open"[\s\S]*?setView\("home"\);[\s\S]*?openThread\(e\.payload\.threadId, \{ viewOnly: true \}\)/);
  assert.match(storeSource, /onScheduleRunUpdated\(\(run\) => \{[\s\S]*?label:\s*"查看会话 →"[\s\S]*?setView\("home"\);[\s\S]*?openThread\(run\.threadId!\)/);
});

// ======================== 2. Real SolidJS 2.0 + Playwright UI Tests ========================

async function compileScheduleBundle() {
  const entry = `
    import { onSettled, Show } from "solid-js";
    import { render } from "@solidjs/web";
    import { TitleBar } from "./src/components/TitleBar";
    import ScheduleView from "./src/components/ScheduleView";
    import { dismissToast, toastPayloadSignal, type ToastPayload } from "./src/store";
    ${appToastSnippet}
    render(
      () => (
        <div class="app">
          <TitleBar />
          <div class="app-body">
            <ScheduleView />
          </div>
          <AppToast />
        </div>
      ),
      document.getElementById("root"),
    );
  `;

  const mockStore = `
    import { createSignal, createStore } from "solid-js";
    import { onScheduleRunUpdated } from "./src/schedule";
    export const [state, setState] = createStore({
      view: "schedule",
      currentId: null,
      theme: "ink-dark",
      projects: [
        { path: "D:\\\\code\\\\nova-client", worktree: null },
        { path: "D:\\\\code\\\\docs-site", worktree: null },
      ],
      peers: [],
      modelOptions: {
        lyra: {
          models: [
            { value: "claude-sonnet", name: "Anthropic / Claude Sonnet", description: "" },
          ],
          configOptions: [],
        },
        antigravity: null,
      },
      settings: { lyraEnabled: true, antigravityEnabled: false, simpleMode: false },
    });
    export const ALL_AGENT_KINDS = ["lyra", "antigravity"];
    export const enabledAgentKinds = () => ["lyra"];
    export const ensureModelOptions = async () => {};
    export const modelChoices = (kind) => state.modelOptions[kind]?.models ?? [];
    export const modelFavoriteIds = () => [];
    export const toggleModelFavorite = () => {};
    export const resolveAvailableModel = (_kind, current) => current || "claude-sonnet";
    export const lastUsed = {
      agentKind: () => "lyra",
      model: () => "claude-sonnet",
      modelName: () => "Claude Sonnet",
    };
    export const roamingPeers = () => [];
    export const refreshProjects = async () => {};
    export const setView = (v) => {
      setState(s => { s.view = v; });
      window.__testEvents.views.push(v);
    };
    export const openThread = async (threadId) => {
      window.__testEvents.openedThreads.push(threadId);
    };
    const [toastPayload, setToastPayload] = createSignal(null);
    let toastTimer;
    let toastSeq = 0;
    export const toastPayloadSignal = () => toastPayload();
    export const toastMessageSignal = () => toastPayload()?.text ?? null;
    export const dismissToast = () => {
      clearTimeout(toastTimer);
      setToastPayload(null);
    };
    export const showToast = (msg, ms = 3600, action) => {
      window.__testEvents.toasts.push({ text: msg, hasAction: Boolean(action) });
      setToastPayload({ id: ++toastSeq, text: msg, action });
      clearTimeout(toastTimer);
      toastTimer = setTimeout(() => setToastPayload(null), ms);
    };
    void onScheduleRunUpdated((run) => {
      if (run.trigger === "manual") return;
      const label = run.taskName?.trim() || "定时任务";
      const action = run.threadId
        ? {
            label: "查看会话 →",
            onClick: () => {
              setView("home");
              void openThread(run.threadId);
            },
          }
        : undefined;
      if (run.status === "running") {
        showToast(\`定时任务「\${label}」已启动\`, 5500, action);
      } else if (run.status === "failed") {
        showToast(\`定时任务「\${label}」执行失败\`, 6500, action);
      }
    });
  `;

  const mockIpc = `
    import { invoke } from "@tauri-apps/api/core";
    export const api = {
      directoryExists: (path) => invoke("directory_exists", { path }),
      isGitRepo: (path) => invoke("is_git_repo", { path }),
      listBranches: (path) => invoke("list_branches", { path }),
      openInExplorer: (path) => invoke("open_in_explorer", { path }),
      removeProject: async () => {},
      scratchDir: async () => "C:\\\\Temp\\\\scratch",
    };
  `;

  const mockTauriCore = `
    export const invoke = (cmd, args) => window.__mockInvoke(cmd, args ?? {});
  `;

  const mockTauriEvent = `
    export const listen = async (event, handler) => window.__mockListen(event, handler);
  `;

  const mockTauriWindow = `
    export const getCurrentWindow = () => ({
      isMaximized: async () => false,
      onResized: async () => () => {},
      toggleMaximize: async () => {},
      startDragging: async () => {},
      minimize: async () => {},
      close: async () => {},
    });
  `;

  const mockTauriDialog = `
    export const confirm = async (msg) => {
      window.__testEvents.confirms.push(msg);
      return true;
    };
    export const open = async (opts) => {
      window.__testEvents.dialogs.push(opts);
      return window.__nextDialogDir ?? "D:\\\\code\\\\nova-client";
    };
  `;

  const mockSidebarLayout = `
    export const isSidebarCollapsed = () => false;
  `;

  const mockModules = {
    "@tauri-apps/api/core": mockTauriCore,
    "@tauri-apps/api/event": mockTauriEvent,
    "@tauri-apps/api/window": mockTauriWindow,
    "@tauri-apps/plugin-dialog": mockTauriDialog,
    store: mockStore,
    ipc: mockIpc,
    sidebarLayout: mockSidebarLayout,
  };

  const { outputFiles } = await build({
    stdin: {
      contents: transform(entry, { filename: "schedule-fixture.tsx", dev: true }).code,
      resolveDir: repoRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", "development"],
    loader: { ".css": "empty" },
    plugins: [
      {
        name: "schedule-ui-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^@tauri-apps\/(api\/(core|event|window)|plugin-dialog)$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onResolve({ filter: /^(\.\.\/|\.\/src\/)(store|ipc|sidebarLayout)$/ }, ({ path }) => ({
            path: path.replace(/^(\.\.\/|\.\/src\/)/, ""),
            namespace: "mock",
          }));
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => ({
            loader: "js",
            contents: mockModules[path],
            resolveDir: repoRoot,
          }));
          builder.onLoad({ filter: /\.tsx$/ }, async ({ path }) => ({
            loader: "ts",
            contents: transform(readFileSync(path, "utf8"), { filename: path, dev: true }).code,
          }));
        },
      },
    ],
  });
  return outputFiles[0].text;
}

test("ScheduleView + ScheduleInspector + ScheduleTaskModal render and interact cleanly across all views and themes", async () => {
  const bundleCode = await compileScheduleBundle();
  const executablePath = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    `${process.env["ProgramFiles(x86)"]}/Microsoft/Edge/Application/msedge.exe`,
    "/usr/bin/chromium",
  ].find((p) => p && existsSync(p));
  assert.ok(executablePath, "Set TEST_BROWSER to an installed Chromium or Edge");

  const css = [
    "../src/app.css",
    "../src/components/ScheduleView.css",
    "../src/components/ScheduleTaskModal.css",
  ]
    .map((p) => readFileSync(new URL(p, import.meta.url), "utf8"))
    .join("\n");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 820 } });
    const pageErrors = [];
    const consoleErrors = [];
    page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));
    page.on("console", (msg) => {
      if (msg.type() === "error") consoleErrors.push(msg.text());
    });

    const html = `<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><style>${css}
      .titlebar-staging{display:none}
      </style></head><body><div id="root"></div></body></html>`;
    await page.route("http://schedule.test/", (route) =>
      route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: html }),
    );
    await page.goto("http://schedule.test/", { waitUntil: "domcontentloaded" });

    // Stateful in-page Tauri IPC mock covering all 9 schedule commands + directory/git APIs
    await page.evaluate(() => {
      const now = new Date();
      const todayAt = (h, m) =>
        new Date(now.getFullYear(), now.getMonth(), now.getDate(), h, m, 0, 0).getTime();

      let nextId = 100;
      const listeners = new Map();
      const emit = (event, payload) => {
        for (const fn of listeners.get(event) ?? []) {
          fn({ event, payload });
        }
      };

      const validDirs = new Set([
        "D:\\code\\nova-client",
        "D:\\code\\docs-site",
      ]);

      const state = {
        tasks: [
          {
            id: "task-morning",
            name: "每日代码晨检",
            color: "accent",
            enabled: true,
            cwd: "D:\\code\\nova-client",
            prompt: "检查昨日提交与未解决 TODO，生成简明开发晨报。",
            schedule: { kind: "daily", hour: 9, minute: 0, weekdaysOnly: false },
            session: {
              autoMode: false,
              agentKind: "lyra",
              model: "claude-sonnet",
              mode: "build",
              reasoningEffort: null,
              worktree: false,
              worktreeBase: null,
              ephemeral: false,
            },
            misfirePolicy: "skip",
            concurrencyPolicy: "skip",
            createdAt: Date.now() - 86_400_000 * 3,
            updatedAt: Date.now() - 3_600_000,
            nextRunAt: todayAt(9, 0) > Date.now() ? todayAt(9, 0) : todayAt(9, 0) + 86_400_000,
            lastRunAt: todayAt(9, 0) - 86_400_000,
            lastRunStatus: "succeeded",
            lastThreadId: "thread-morning-1",
            dirValid: true,
          },
          {
            id: "task-overlap-2",
            name: "并发窄卡测试二",
            color: "green",
            enabled: true,
            cwd: "D:\\code\\nova-client",
            prompt: "检查依赖安全公告。",
            schedule: { kind: "daily", hour: 9, minute: 5, weekdaysOnly: false },
            session: {
              autoMode: false,
              agentKind: "lyra",
              model: "claude-sonnet",
              mode: "build",
              reasoningEffort: null,
              worktree: false,
              worktreeBase: null,
              ephemeral: false,
            },
            misfirePolicy: "skip",
            concurrencyPolicy: "skip",
            createdAt: Date.now() - 86_400_000 * 3,
            updatedAt: Date.now() - 3_600_000,
            nextRunAt: todayAt(9, 5) > Date.now() ? todayAt(9, 5) : todayAt(9, 5) + 86_400_000,
            lastRunAt: null,
            lastRunStatus: null,
            lastThreadId: null,
            dirValid: true,
          },
          {
            id: "task-overlap-3",
            name: "并发窄卡测试三",
            color: "violet",
            enabled: true,
            cwd: "D:\\code\\nova-client",
            prompt: "检查构建产物大小变化。",
            schedule: { kind: "daily", hour: 9, minute: 10, weekdaysOnly: false },
            session: {
              autoMode: false,
              agentKind: "lyra",
              model: "claude-sonnet",
              mode: "build",
              reasoningEffort: null,
              worktree: false,
              worktreeBase: null,
              ephemeral: false,
            },
            misfirePolicy: "skip",
            concurrencyPolicy: "skip",
            createdAt: Date.now() - 86_400_000 * 3,
            updatedAt: Date.now() - 3_600_000,
            nextRunAt: todayAt(9, 10) > Date.now() ? todayAt(9, 10) : todayAt(9, 10) + 86_400_000,
            lastRunAt: null,
            lastRunStatus: null,
            lastThreadId: null,
            dirValid: true,
          },
          {
            id: "task-freq",
            name: "高频健康巡检",
            color: "cyan",
            enabled: true,
            cwd: "D:\\code\\nova-client",
            prompt: "每 30 分钟快速检查构建与错误日志。",
            schedule: { kind: "interval", everyMinutes: 30, anchorAt: null },
            session: {
              autoMode: true,
              agentKind: "lyra",
              model: null,
              mode: "build",
              reasoningEffort: null,
              worktree: false,
              worktreeBase: null,
              ephemeral: false,
            },
            misfirePolicy: "skip",
            concurrencyPolicy: "skip",
            createdAt: Date.now() - 86_400_000 * 2,
            updatedAt: Date.now() - 1_800_000,
            nextRunAt: Date.now() + 18 * 60_000,
            lastRunAt: Date.now() - 12 * 60_000,
            lastRunStatus: "succeeded",
            lastThreadId: "thread-freq-1",
            dirValid: true,
          },
          {
            id: "task-paused",
            name: "文档链接巡检",
            color: "amber",
            enabled: false,
            cwd: "D:\\code\\docs-site",
            prompt: "检查文档站点失效外链并生成修复列表。",
            schedule: { kind: "daily", hour: 14, minute: 30, weekdaysOnly: false },
            session: {
              autoMode: false,
              agentKind: "lyra",
              model: null,
              mode: "plan",
              reasoningEffort: null,
              worktree: true,
              worktreeBase: "main",
              ephemeral: false,
            },
            misfirePolicy: "catch_up_once",
            concurrencyPolicy: "skip",
            createdAt: Date.now() - 86_400_000,
            updatedAt: Date.now() - 7_200_000,
            nextRunAt: null,
            lastRunAt: null,
            lastRunStatus: null,
            lastThreadId: null,
            dirValid: true,
          },
        ],
        runs: [
          {
            id: "run-1",
            taskId: "task-morning",
            taskName: "每日代码晨检",
            scheduledFor: todayAt(9, 0),
            startedAt: todayAt(9, 0),
            finishedAt: todayAt(9, 2),
            trigger: "scheduled",
            status: "succeeded",
            threadId: "thread-morning-1",
            error: null,
            skipReason: null,
          },
          {
            id: "run-2",
            taskId: "task-freq",
            taskName: "高频健康巡检",
            scheduledFor: Date.now() - 12 * 60_000,
            startedAt: Date.now() - 12 * 60_000,
            finishedAt: Date.now() - 11 * 60_000,
            trigger: "scheduled",
            status: "failed",
            threadId: "thread-freq-1",
            error: "模拟检测失败：端口未响应",
            skipReason: null,
          },
        ],
      };

      const computeOccurrences = (fromMs, toMs) => {
        const result = [];
        for (const task of state.tasks) {
          if (task.schedule.kind === "interval" && task.schedule.everyMinutes < 180) {
            continue;
          }
          const d = new Date(fromMs);
          d.setHours(0, 0, 0, 0);
          let cursor = d.getTime();
          let guard = 0;
          while (cursor < toMs && guard < 45) {
            guard += 1;
            const cur = new Date(cursor);
            let atMs = null;
            if (task.schedule.kind === "once") {
              if (task.schedule.runAt >= cursor && task.schedule.runAt < cursor + 86_400_000) {
                atMs = task.schedule.runAt;
              }
            } else if (task.schedule.kind === "daily") {
              const dow = (cur.getDay() + 6) % 7 + 1;
              if (!task.schedule.weekdaysOnly || dow <= 5) {
                atMs = new Date(
                  cur.getFullYear(),
                  cur.getMonth(),
                  cur.getDate(),
                  task.schedule.hour,
                  task.schedule.minute,
                ).getTime();
              }
            } else if (task.schedule.kind === "weekly") {
              const dow = (cur.getDay() + 6) % 7 + 1;
              if (task.schedule.daysOfWeek.includes(dow)) {
                atMs = new Date(
                  cur.getFullYear(),
                  cur.getMonth(),
                  cur.getDate(),
                  task.schedule.hour,
                  task.schedule.minute,
                ).getTime();
              }
            } else if (task.schedule.kind === "monthly") {
              const dom = task.schedule.dayOfMonth === "last"
                ? new Date(cur.getFullYear(), cur.getMonth() + 1, 0).getDate()
                : task.schedule.dayOfMonth;
              if (cur.getDate() === dom) {
                atMs = new Date(
                  cur.getFullYear(),
                  cur.getMonth(),
                  cur.getDate(),
                  task.schedule.hour,
                  task.schedule.minute,
                ).getTime();
              }
            } else if (task.schedule.kind === "cron") {
              atMs = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate(), 9, 0).getTime();
            }
            if (atMs !== null && atMs >= fromMs && atMs < toMs) {
              const run =
                state.runs.find(
                  (r) => r.taskId === task.id && Math.abs(r.scheduledFor - atMs) < 30 * 60_000,
                ) ?? null;
              result.push({ taskId: task.id, at: atMs, run });
            }
            cursor = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate() + 1).getTime();
          }
        }
        return result;
      };

      window.__testEvents = {
        ipcCalls: [],
        openedThreads: [],
        views: [],
        toasts: [],
        confirms: [],
        dialogs: [],
      };
      window.__mockState = state;
      window.__mockEmit = emit;

      window.__mockListen = (event, handler) => {
        if (!listeners.has(event)) listeners.set(event, new Set());
        listeners.get(event).add(handler);
        return () => listeners.get(event)?.delete(handler);
      };

      window.__mockInvoke = async (cmd, args) => {
        window.__testEvents.ipcCalls.push({ cmd, args });
        switch (cmd) {
          case "schedule_list":
            return structuredClone(state.tasks);
          case "schedule_occurrences":
            return structuredClone(computeOccurrences(args.fromMs, args.toMs));
          case "schedule_list_runs": {
            const list = args.taskId
              ? state.runs.filter((r) => r.taskId === args.taskId)
              : state.runs;
            return structuredClone(list.slice(0, args.limit ?? 50));
          }
          case "schedule_preview_next": {
            const rule = args.schedule;
            if (rule.kind === "cron") {
              const parts = String(rule.expression || "").trim().split(/\s+/);
              if (parts.length !== 5 || /[^0-9*,/-]/.test(parts.join(""))) {
                return {
                  ok: false,
                  nextRuns: [],
                  humanText: "",
                  error: "无效的 5 段 Cron 表达式",
                };
              }
            }
            const count = args.count ?? 3;
            const base = Date.now() + 3_600_000;
            return {
              ok: true,
              nextRuns: Array.from({ length: count }, (_, i) => base + i * 86_400_000),
              humanText: rule.kind === "cron" ? `Cron · ${rule.expression}` : "按计划定时运行",
              error: null,
            };
          }
          case "schedule_create": {
            const input = args.input;
            const created = {
              ...input,
              id: `task-${++nextId}`,
              createdAt: Date.now(),
              updatedAt: Date.now(),
              nextRunAt: input.enabled ? Date.now() + 3_600_000 : null,
              lastRunAt: null,
              lastRunStatus: null,
              lastThreadId: null,
              dirValid: validDirs.has(input.cwd),
            };
            state.tasks.push(created);
            emit("schedule:changed", {});
            return structuredClone(created);
          }
          case "schedule_update": {
            const idx = state.tasks.findIndex((t) => t.id === args.id);
            if (idx < 0) throw new Error("task not found");
            const updated = {
              ...state.tasks[idx],
              ...args.input,
              updatedAt: Date.now(),
              dirValid: validDirs.has(args.input.cwd),
            };
            state.tasks[idx] = updated;
            emit("schedule:changed", {});
            return structuredClone(updated);
          }
          case "schedule_delete": {
            // 与后端 delete_task_in_file 行为一致：删除任务配置，保留历史执行记录
            state.tasks = state.tasks.filter((t) => t.id !== args.id);
            emit("schedule:changed", {});
            return null;
          }
          case "schedule_toggle": {
            const target = state.tasks.find((t) => t.id === args.id);
            if (!target) throw new Error("task not found");
            target.enabled = args.enabled;
            target.nextRunAt = args.enabled ? Date.now() + 3_600_000 : null;
            emit("schedule:changed", {});
            return structuredClone(target);
          }
          case "schedule_run_now": {
            const target = state.tasks.find((t) => t.id === args.id);
            const run = {
              id: `run-${++nextId}`,
              taskId: args.id,
              taskName: target?.name ?? "任务",
              scheduledFor: Date.now(),
              startedAt: Date.now(),
              finishedAt: null,
              trigger: "manual",
              status: "running",
              threadId: `thread-manual-${nextId}`,
              error: null,
              skipReason: null,
            };
            state.runs.unshift(run);
            emit("schedule:run_updated", structuredClone(run));
            emit("schedule:changed", {});
            return structuredClone(run);
          }
          case "directory_exists":
            return validDirs.has(args.path);
          case "is_git_repo":
            return validDirs.has(args.path);
          case "list_branches":
            return { current: "main", branches: ["main", "develop"] };
          case "open_in_explorer":
            return null;
          default:
            return null;
        }
      };
    });

    await page.addScriptTag({ type: "module", content: bundleCode });

    // --- A. Week view (default) ---
    await page.locator(".schedule-header h1", { hasText: "日程表" }).waitFor();
    await page.locator(".sched-freq-strip").waitFor();
    assert.equal(
      await page.locator(".sched-freq-pill .sched-freq-name", { hasText: "高频健康巡检" }).count(),
      1,
      "Frequent Strip renders high-frequency interval task",
    );
    assert.equal(await page.locator(".sched-week-grid .sched-hour-label").count(), 24);
    assert.equal(await page.locator(".sched-now-line").count(), 1, "current time line rendered");
    await page.locator(".sched-event-card .sched-event-name", { hasText: "每日代码晨检" }).first().waitFor();

    // --- B. Click narrow 3-lane occurrence card -> opens ScheduleInspector (NOT Edit Modal) ---
    const morningCard = page.locator(".sched-event-card", { hasText: "每日代码晨检" }).first();
    await morningCard.hover();
    await morningCard.click();
    assert.equal(
      await page.locator(".stm-modal").count(),
      0,
      "clicking a narrow multi-lane Week card must not trigger Edit Modal",
    );
    const inspector = page.locator(".sched-inspector");
    await inspector.waitFor();
    assert.match(await inspector.textContent(), /D:\\code\\nova-client/);
    assert.match(await inspector.textContent(), /每天 09:00|按计划定时运行/);
    await inspector.locator(".sched-next-run-pill").first().waitFor();
    assert.equal(await inspector.locator(".sched-next-run-pill").count(), 3, "next 3 runs preview rendered");
    await inspector.getByRole("button", { name: "打开会话 →" }).click();
    assert.deepEqual(await page.evaluate(() => window.__testEvents.openedThreads), ["thread-morning-1"]);
    assert.equal(
      await page.evaluate(() => window.__testEvents.views.at(-1)),
      "home",
      "clicking 打开会话 switches back to home view",
    );
    await inspector.getByRole("button", { name: "关闭详情" }).click();
    await inspector.waitFor({ state: "detached" });

    // --- B2. Clickable in-app toast on background scheduled run ---
    await page.evaluate(() => {
      window.__mockEmit("schedule:run_updated", {
        id: "run-bg-toast",
        taskId: "task-morning",
        taskName: "每日代码晨检",
        scheduledFor: Date.now(),
        startedAt: Date.now(),
        finishedAt: null,
        trigger: "scheduled",
        status: "running",
        threadId: "thread-bg-toast-99",
        error: null,
        skipReason: null,
      });
    });
    const clickableToast = page.locator(".app-toast.clickable");
    await clickableToast.waitFor();
    assert.equal(
      await clickableToast.evaluate((el) => getComputedStyle(el).pointerEvents),
      "auto",
      "clickable schedule toast accepts pointer events",
    );
    assert.match(await clickableToast.textContent(), /定时任务「每日代码晨检」已启动/);
    assert.match(await clickableToast.textContent(), /查看会话 →/);
    await clickableToast.click();
    await clickableToast.waitFor({ state: "detached" });
    assert.equal(
      await page.evaluate(() => window.__testEvents.openedThreads.at(-1)),
      "thread-bg-toast-99",
      "clicking schedule toast opens the launched session",
    );

    // --- C. View switching: Day / Month / List (全部任务 & 执行记录) ---
    const viewTab = (name) => page.locator(".sched-view-seg").getByRole("tab", { name, exact: true });

    await viewTab("日").click();
    await page.locator(".sched-day-view").waitFor();
    assert.equal(await page.locator(".sched-day-grid .sched-hour-label").count(), 24);

    await viewTab("月").click();
    await page.locator(".sched-month-grid").waitFor();
    assert.equal(await page.locator(".sched-month-cell").count(), 42);

    await viewTab("列表").click();
    await page.locator(".sched-list-wrap").waitFor();
    assert.match(await page.locator(".sched-list-wrap").textContent(), /每日代码晨检/);
    assert.match(await page.locator(".sched-list-wrap").textContent(), /文档链接巡检/);

    await page.locator(".sched-list-wrap").getByRole("tab", { name: /执行记录/ }).click();
    await page.locator(".sched-runs-log-list").waitFor();
    assert.match(await page.locator(".sched-runs-log-list").textContent(), /模拟检测失败/);
    await page.locator(".sched-runs-log-list").getByRole("button", { name: "打开会话 →" }).first().click();
    assert.equal(await page.evaluate(() => window.__testEvents.openedThreads.length), 3);

    await viewTab("周").click();
    await page.locator(".sched-week-grid").waitFor();

    // --- D. Search filter, Directory filter, and 显示已暂停 toggle ---
    const pausedBtn = page.getByRole("button", { name: /显示已暂停/ });
    assert.equal(await pausedBtn.getAttribute("aria-pressed"), "true");
    assert.ok(
      (await page.locator(".sched-event-card", { hasText: "文档链接巡检" }).count()) > 0,
      "paused task visible when 显示已暂停 is active",
    );
    await pausedBtn.click();
    assert.equal(await pausedBtn.getAttribute("aria-pressed"), "false");
    assert.equal(
      await page.locator(".sched-event-card", { hasText: "文档链接巡检" }).count(),
      0,
      "paused task hidden when 显示已暂停 is turned off",
    );
    await pausedBtn.click();
    assert.equal(await pausedBtn.getAttribute("aria-pressed"), "true");

    const dirSelect = page.getByLabel("按目录筛选");
    await dirSelect.selectOption("D:\\code\\docs-site");
    assert.equal(await page.locator(".sched-event-card", { hasText: "每日代码晨检" }).count(), 0);
    assert.ok((await page.locator(".sched-event-card", { hasText: "文档链接巡检" }).count()) > 0);
    await dirSelect.selectOption("");

    const searchInput = page.getByLabel("搜索定时任务");
    await searchInput.fill("高频健康");
    assert.equal(await page.locator(".sched-freq-pill", { hasText: "高频健康巡检" }).count(), 1);
    assert.equal(await page.locator(".sched-event-card", { hasText: "每日代码晨检" }).count(), 0);
    await searchInput.fill("");

    // --- E. Open ScheduleTaskModal, exercise all 6 rule tabs, preview validation & submit ---
    await page.locator(".sched-header-new").click();
    const modal = page.locator(".stm-modal");
    await modal.waitFor();
    assert.equal(await modal.locator("#stm-modal-title").textContent(), "新建定时任务");

    const ruleTab = (label) => modal.locator(".stm-rule-seg").getByRole("tab", { name: label, exact: true });
    for (const label of ["单次", "间隔", "每天", "每周", "每月", "Cron"]) {
      await ruleTab(label).click();
      assert.equal(await ruleTab(label).getAttribute("aria-selected"), "true");
    }

    // Invalid cron -> immediately disables submit during 200ms debounce, then shows preview error
    await modal.locator("#stm-name").fill("晚间构建验证");
    await modal.locator("#stm-prompt").fill("运行类型检查与测试套件，输出失败摘要。");
    const cronInput = modal.getByLabel("5 段 Cron 表达式");
    await cronInput.fill("invalid-cron");
    assert.equal(
      await modal.getByRole("button", { name: "创建任务" }).isDisabled(),
      true,
      "submit is disabled immediately during 200ms preview debounce",
    );
    await modal.locator(".stm-preview-err", { hasText: "无效的 5 段 Cron 表达式" }).waitFor();
    assert.equal(await modal.getByRole("button", { name: "创建任务" }).isDisabled(), true);

    // Valid cron preset -> 3 next-run chips appear
    await modal.locator(".stm-chip-btn", { hasText: "工作日 09:00" }).click();
    await modal.locator(".stm-run-chip").first().waitFor();
    assert.equal(await modal.locator(".stm-run-chip").count(), 3);

    // Expand advanced options: verify no Plan/Build or 自动模式 controls, select model directly & toggle Worktree
    const advSummaryBefore = await modal.locator(".stm-advanced-summary").textContent();
    assert.match(advSummaryBefore ?? "", /Lyra · 默认模型/);
    assert.doesNotMatch(advSummaryBefore ?? "", /Build|Plan|自动模式/);
    await modal.locator(".stm-advanced-toggle").click();
    const advBody = modal.locator(".stm-advanced-body");
    await advBody.waitFor();
    assert.equal(await advBody.getByRole("button", { name: "Plan", exact: true }).count(), 0);
    assert.equal(await advBody.getByRole("button", { name: "Build", exact: true }).count(), 0);
    assert.equal(await advBody.getByRole("button", { name: /自动模式/ }).count(), 0);
    await advBody.locator(".sel .pill").click();
    const selPop = page.locator(".sel-pop");
    await selPop.waitFor();
    await selPop.locator(".sel-group-row", { hasText: /Claude Sonnet/ }).first().click();
    await selPop.locator(".sel-item", { hasText: /Claude Sonnet/ }).first().click();
    await selPop.waitFor({ state: "detached" });
    assert.match(
      (await modal.locator(".stm-advanced-summary").textContent()) ?? "",
      /Lyra · claude-sonnet/,
    );
    await modal.getByText("在独立 Git Worktree 中运行").click();
    await modal.getByRole("button", { name: "创建任务" }).click();
    await modal.waitFor({ state: "detached" });

    const createCall = await page.evaluate(() =>
      window.__testEvents.ipcCalls.find((c) => c.cmd === "schedule_create"),
    );
    assert.ok(createCall, "schedule_create IPC invoked");
    assert.equal(createCall.args.input.name, "晚间构建验证");
    assert.equal(createCall.args.input.cwd, "D:\\code\\nova-client");
    assert.deepEqual(createCall.args.input.schedule, { kind: "cron", expression: "0 9 * * 1-5" });
    assert.equal(createCall.args.input.session.autoMode, false);
    assert.equal(createCall.args.input.session.mode, "build");
    assert.equal(createCall.args.input.session.agentKind, "lyra");
    assert.equal(createCall.args.input.session.model, "claude-sonnet");
    assert.equal(createCall.args.input.session.worktree, true);

    // Clicking an empty slot on the Week grid opens ScheduleTaskModal pre-filled as 单次
    await page.locator(".sched-hour-slot").nth(10).click({ position: { x: 20, y: 12 } });
    await modal.waitFor();
    assert.equal(await ruleTab("单次").getAttribute("aria-selected"), "true");
    await modal.getByRole("button", { name: "取消" }).click();
    await modal.waitFor({ state: "detached" });

    // --- F. Verify all 3 themes (ink-dark, ink-light, rainbow): no overflow & no backdrop-filter blur ---
    const bgByTheme = {};
    for (const theme of ["ink-dark", "ink-light", "rainbow"]) {
      await page.evaluate((t) => {
        document.documentElement.dataset.theme = t;
      }, theme);
      await page.waitForTimeout(30);
      const metrics = await page.evaluate(() => {
        const rootStyle = getComputedStyle(document.documentElement);
        const pageEl = document.querySelector(".sched-page");
        const pageStyle = pageEl ? getComputedStyle(pageEl) : null;
        return {
          overflowX: document.documentElement.scrollWidth - window.innerWidth,
          bgToken: rootStyle.getPropertyValue("--bg").trim(),
          textToken: rootStyle.getPropertyValue("--text").trim(),
          accentToken: rootStyle.getPropertyValue("--accent").trim(),
          backdropFilter: pageStyle?.backdropFilter ?? "none",
        };
      });
      bgByTheme[theme] = metrics.bgToken;
      assert.ok(metrics.overflowX <= 1, `${theme} theme should not overflow horizontally (${metrics.overflowX}px)`);
      assert.ok(metrics.bgToken && metrics.textToken && metrics.accentToken, `${theme} resolves theme tokens`);
      assert.equal(metrics.backdropFilter, "none", `${theme} avoids backdrop-filter blur`);
    }
    assert.notEqual(bgByTheme["ink-dark"], bgByTheme["ink-light"], "dark and light themes have distinct backgrounds");
    assert.notEqual(bgByTheme["ink-light"], bgByTheme["rainbow"], "light and rainbow themes have distinct backgrounds");

    // Also inspect Task Modal backdrop-filter rule across theme
    await page.locator(".sched-header-new").click();
    await modal.waitFor();
    const modalCheck = await page.evaluate(() => {
      const m = document.querySelector(".stm-modal");
      const r = m.getBoundingClientRect();
      return {
        backdropFilter: getComputedStyle(m).backdropFilter,
        fitsViewport: r.right <= window.innerWidth + 1 && r.bottom <= window.innerHeight + 1,
      };
    });
    assert.equal(modalCheck.backdropFilter, "none", "ScheduleTaskModal avoids backdrop-filter blur");
    assert.equal(modalCheck.fitsViewport, true, "ScheduleTaskModal fits inside viewport");
    await modal.getByRole("button", { name: "取消" }).click();
    await modal.waitFor({ state: "detached" });

    // --- G. Empty state & quick-start preset creation ---
    await page.evaluate(() => {
      window.__mockState.tasks = [];
      window.__mockState.runs = [];
      window.__mockEmit("schedule:changed", {});
    });
    await page.locator(".sched-empty-stage").waitFor();
    assert.equal(await page.locator(".sched-preset-card").count(), 3, "renders 3 preset templates");
    await page.locator(".sched-preset-card", { hasText: "每日代码晨检" }).click();
    await page.locator(".sched-week-grid").waitFor();
    assert.equal(
      await page.evaluate(() => window.__mockState.tasks.length),
      1,
      "clicking preset template creates task after picking folder",
    );

    assert.deepEqual(pageErrors, [], `unexpected page errors: ${pageErrors.join("\n")}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join("\n")}`);
  } finally {
    await browser.close();
  }
});
