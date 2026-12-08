import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build, transformSync } from "esbuild";
import { chromium } from "playwright-core";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));

/** 将 src/orchestrator.ts（剥离 Tauri 运行时依赖）编译为可在 Node 直接导入的 ESM 模块。 */
async function loadOrchestratorModule() {
  const { outputFiles } = await build({
    entryPoints: [fileURLToPath(new URL("../src/orchestrator.ts", import.meta.url))],
    bundle: true,
    write: false,
    format: "esm",
    platform: "neutral",
    conditions: ["browser"],
    plugins: [
      {
        name: "mock-delegate-unit",
        setup(builder) {
          builder.onResolve({ filter: /^@tauri-apps\/api\/(core|event)$/ }, ({ path }) => ({
            path,
            namespace: "mock",
          }));
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => ({
            loader: "js",
            contents:
              path === "@tauri-apps/api/core"
                ? `export const invoke = async (cmd, args) => {
                     if (globalThis.__unitInvoke) return globalThis.__unitInvoke(cmd, args ?? {});
                     throw new Error('unexpected invoke in unit test: ' + cmd);
                   };`
                : "export const listen = async () => () => {};",
          }));
        },
      },
    ],
  });
  const encoded = Buffer.from(outputFiles[0].text, "utf8").toString("base64");
  return import(`data:text/javascript;base64,${encoded}`);
}

const orchMod = await loadOrchestratorModule();

// ======================== 1. Pure Unit Tests (src/orchestrator.ts) ========================

test("detectPreferredGptModel prefers Codex/GPT-5 coding models and skips image/live/default", () => {
  const { detectPreferredGptModel } = orchMod;
  const choices = [
    { value: "", name: "跟随默认模型）" },
    { value: "openai/gpt-image-1", name: "OpenAI / gpt-image-1" },
    { value: "openai/gpt-4o-mini", name: "OpenAI / GPT-4o Mini" },
    { value: "local-codex/gpt-5.4/variant/high", name: "本地 Codex / GPT-5.4 · high" },
    { value: "anthropic/claude-sonnet-4", name: "Anthropic / Claude Sonnet 4" },
  ];
  assert.equal(detectPreferredGptModel(choices), "local-codex/gpt-5.4/variant/high");
  assert.equal(detectPreferredGptModel([{ value: "anthropic/claude-sonnet-4", name: "Claude" }]), "");
  assert.equal(detectPreferredGptModel([]), "");
});

test("createBuiltInDelegateTemplates exposes 3 crisp GPT templates matching participation-stage presets", () => {
  const { createBuiltInDelegateTemplates } = orchMod;
  const templates = createBuiltInDelegateTemplates([
    { value: "local-codex/gpt-5.4", name: "本地 Codex / GPT-5.4" },
    { value: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4" },
  ]);

  assert.equal(templates.length, 3);
  assert.deepEqual(
    templates.map((t) => t.name),
    ["仅规划提示词 → 交给目标", "规划方案 → 交给目标实现 → 验收", "自由指挥"],
  );

  const promptOnly = templates[0].build();
  assert.equal(promptOnly.targets.length, 1);
  assert.equal(promptOnly.targets[0].mode, "model");
  assert.equal(promptOnly.targets[0].runner, "lyra");
  assert.equal(promptOnly.targets[0].model, "local-codex/gpt-5.4");
  assert.equal(promptOnly.targets[0].reuseSession, true);
  assert.deepEqual(
    promptOnly.stages.map((s) => [s.name, s.owner]),
    [
      ["梳理提示词", "self"],
      ["按提示词执行", "target"],
      ["按结果决定继续", "self"],
    ],
  );

  const planImpl = templates[1].build();
  assert.equal(planImpl.targets.length, 1);
  assert.equal(planImpl.targets[0].alias, "gpt");
  assert.deepEqual(
    planImpl.stages.map((s) => [s.name, s.owner]),
    [
      ["调研并规划方案", "self"],
      ["按方案编码实现", "target"],
      ["验收与续聊迭代", "self"],
    ],
  );

  const free = templates[2].build();
  assert.equal(free.targets.length, 1);
  assert.equal(free.targets[0].reuseSession, true);
  assert.equal(free.stages.length, 0);
});

test("normalizeTargetAlias preserves dots like Rust slugify_alias and trims boundary punctuation", () => {
  const { normalizeTargetAlias } = orchMod;
  assert.equal(normalizeTargetAlias("GPT-5.4"), "gpt-5.4");
  assert.equal(normalizeTargetAlias("..my_worker.1.."), "my_worker.1");
  assert.equal(normalizeTargetAlias("  ---  ", "gpt"), "gpt");
});

test("buildBriefIfPending deduplicates by config revision, re-fetches on revision bump, and supports rollback", async () => {
  const {
    applyDelegateSnapshot,
    buildBriefIfPending,
    clearSessionDelegateConfig,
    getBriefSentRevision,
    resetBriefSentRevision,
    restoreBriefSentRevision,
  } = orchMod;

  resetBriefSentRevision();
  const calls = [];
  globalThis.__unitInvoke = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "delegate_build_brief") {
      return `  [指挥配置] 目标 gpt @ ${args.threadId}  `;
    }
    if (cmd === "delegate_clear_session_config") {
      return undefined;
    }
    throw new Error(`unexpected cmd: ${cmd}`);
  };

  try {
    const target = {
      id: "t1",
      alias: "gpt",
      name: "GPT",
      mode: "model",
      runner: "lyra",
      model: "local-codex/gpt-5.4",
      reasoningEffort: "",
      agyAccountId: "",
      targetThreadId: "",
      roleNote: "",
      reuseSession: true,
      autoConfirm: true,
    };

    // Disabled or missing config returns null without IPC call
    applyDelegateSnapshot({
      sessions: {
        "th-1": { threadId: "th-1", enabled: false, targets: [target], stages: [], revision: 1, updatedAt: 100 },
      },
      presets: [],
      activities: [],
    });
    assert.equal(await buildBriefIfPending("th-1"), null);
    assert.equal(await buildBriefIfPending("th-missing"), null);
    assert.equal(calls.length, 0);

    // Enabled config at revision 1 fetches brief once
    applyDelegateSnapshot({
      sessions: {
        "th-1": { threadId: "th-1", enabled: true, targets: [target], stages: [], revision: 1, updatedAt: 200 },
      },
      presets: [],
      activities: [],
    });
    const first = await buildBriefIfPending("th-1");
    assert.equal(first, "[指挥配置] 目标 gpt @ th-1");
    assert.equal(calls.length, 1);
    assert.equal(getBriefSentRevision("th-1"), 1);

    // Second call with same revision 1 dedups cleanly
    assert.equal(await buildBriefIfPending("th-1"), null);
    assert.equal(calls.length, 1);

    // Rollback (e.g. failed PTY write) re-arms revision 1
    restoreBriefSentRevision("th-1", undefined);
    assert.equal(await buildBriefIfPending("th-1"), "[指挥配置] 目标 gpt @ th-1");
    assert.equal(calls.length, 2);

    // Revision bump to 2 re-fetches updated brief
    applyDelegateSnapshot({
      sessions: {
        "th-1": { threadId: "th-1", enabled: true, targets: [target], stages: [], revision: 2, updatedAt: 300 },
      },
      presets: [],
      activities: [],
    });
    assert.equal(await buildBriefIfPending("th-1"), "[指挥配置] 目标 gpt @ th-1");
    assert.equal(calls.length, 3);
    assert.equal(getBriefSentRevision("th-1"), 2);

    // Clear removes session config and resets sent revision
    await clearSessionDelegateConfig("th-1");
    assert.equal(getBriefSentRevision("th-1"), undefined);
    assert.equal(await buildBriefIfPending("th-1"), null);
  } finally {
    delete globalThis.__unitInvoke;
    resetBriefSentRevision();
  }
});

// ======================== 2. Real SolidJS 2.0 + Playwright UI Smoke Test ========================

async function compileSessionDelegateBundle(dev) {
  const entry = `
    import { render } from "@solidjs/web";
    import { SessionDelegateBar } from "./src/components/SessionDelegateBar";
    import { applyDelegateActivityUpdate, applyDelegateSnapshot } from "./src/orchestrator";

    window.__applyDelegateActivity = applyDelegateActivityUpdate;
    window.__applyDelegateSnapshot = applyDelegateSnapshot;

    render(
      () => (
        <div class="chat-foot" style="padding: 16px; max-width: 760px; margin: 0 auto;">
          <SessionDelegateBar threadId="thread-main" />
          <div class="composer" style="min-height: 84px;">
            <div class="composer-notes active" aria-hidden="true" />
          </div>
        </div>
      ),
      document.getElementById("root"),
    );
  `;

  const mockStore = `
    import { createStore } from "solid-js";
    export const [state, setState] = createStore({
      view: "home",
      currentId: "thread-main",
      theme: "ink-dark",
      threads: [
        { id: "thread-main", title: "当前主会话", cwd: "D:\\\\code\\\\nova", agentKind: "antigravity", model: "gemini-3-pro", createdAt: 100, updatedAt: 500, running: false, starred: false, unreadTurns: 0 },
        { id: "thread-existing-gpt", title: "后端架构老会话", cwd: "D:\\\\code\\\\nova", agentKind: "lyra", model: "local-codex/gpt-5.4", createdAt: 90, updatedAt: 450, running: false, starred: false, unreadTurns: 0 },
        { id: "thread-term-1", title: "终端会话", cwd: "D:\\\\code\\\\nova", agentKind: "lyra", model: "", createdAt: 80, updatedAt: 400, running: false, starred: false, unreadTurns: 0, terminalThread: true },
        { id: "thread-sub-1", title: "分身子会话", cwd: "D:\\\\code\\\\nova", agentKind: "lyra", model: "local-codex/gpt-5.4", createdAt: 70, updatedAt: 350, running: false, starred: false, unreadTurns: 0, subagent: true },
      ],
      projects: [{ path: "D:\\\\code\\\\nova", worktree: null }],
      peers: [],
      modelOptions: {
        lyra: {
          configOptions: [{
            id: "model",
            options: [
              { value: "local-codex/gpt-5.4", name: "本地 Codex / GPT-5.4", description: "" },
              { value: "anthropic/claude-sonnet-4", name: "Anthropic / Claude Sonnet 4", description: "" },
            ],
          }],
          modes: null,
        },
        antigravity: {
          configOptions: [{
            id: "model",
            options: [
              { value: "gemini-3-pro", name: "Gemini 3 Pro", description: "" },
            ],
          }],
          modes: null,
        },
      },
      settings: {
        lyraEnabled: true,
        antigravityEnabled: true,
        simpleMode: false,
      },
      antigravityAccounts: {
        accounts: [
          { id: "acc-1", email: "dev@example.com", label: "主力账号", authMethod: "oauth", appDataDir: "d", addedAt: 1, lastUsedAt: 1 },
          { id: "acc-2", email: "alt@example.com", label: "备用账号", authMethod: "oauth", appDataDir: "d2", addedAt: 2, lastUsedAt: 2 },
        ],
        activeAccountId: "acc-1",
        currentEmail: "dev@example.com",
        currentAuthMethod: "oauth",
        credentialSupported: true,
        canInteractiveLogin: true,
      },
    });
    export const ALL_AGENT_KINDS = ["lyra", "antigravity"];
    export const enabledAgentKinds = () => ["lyra", "antigravity"];
    export const ensureModelOptions = async () => {};
    export const refreshAntigravityAccounts = async () => state.antigravityAccounts;
    export const refreshThreads = async () => { window.__testEvents.refreshedThreads += 1; };
    export const modelChoices = (kind) => state.modelOptions[kind]?.configOptions?.[0]?.options ?? [];
    export const modelFavoriteIds = () => [];
    export const toggleModelFavorite = () => {};
    export const resolveAvailableModel = (kind, current) => current || modelChoices(kind)[0]?.value || "";
    export const lastUsed = {
      agentKind: () => "lyra",
      model: () => "local-codex/gpt-5.4",
      modelName: () => "GPT-5.4",
    };
    export const setView = (v) => {
      setState((s) => { s.view = v; });
      window.__testEvents.views.push(v);
    };
    export const openThread = async (threadId) => {
      window.__testEvents.openedThreads.push(threadId);
    };
    export const showToast = (msg) => {
      window.__testEvents.toasts.push(msg);
    };
  `;

  const mockModules = {
    "@tauri-apps/api/core": `export const invoke = (cmd, args) => window.__mockInvoke(cmd, args ?? {}); export const convertFileSrc = (p) => p;`,
    "@tauri-apps/api/event": `export const listen = async (event, handler) => window.__mockListen(event, handler);`,
    store: mockStore,
    sessionShortcuts: `export const setShortcutCaptureActive = (active) => { window.__testEvents.shortcutCapture.push(active); };`,
  };

  const { outputFiles } = await build({
    stdin: {
      contents: transform(entry, { filename: "sdb-fixture.tsx", dev }).code,
      resolveDir: repoRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", ...(dev ? ["development"] : [])],
    loader: { ".css": "empty" },
    plugins: [
      {
        name: "sdb-ui-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^@tauri-apps\/api\/(core|event)$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onResolve(
            { filter: /^(\.\.\/|\.\/src\/|\.\/)(store|sessionShortcuts)$/ },
            ({ path }) => ({
              path: path.replace(/^(\.\.\/|\.\/src\/|\.\/)/, ""),
              namespace: "mock",
            }),
          );
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => ({
            loader: "js",
            contents: mockModules[path],
            resolveDir: repoRoot,
          }));
          builder.onLoad({ filter: /\.tsx$/ }, ({ path }) => ({
            loader: "ts",
            contents: transform(readFileSync(path, "utf8"), { filename: path, dev }).code,
          }));
        },
      },
    ],
  });
  return outputFiles[0].text;
}

test("SessionDelegateBar works end-to-end across prod & dev bundles and all 3 themes", async () => {
  const executablePath = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    `${process.env.ProgramFiles}/Google/Chrome/Application/chrome.exe`,
    `${process.env["ProgramFiles(x86)"]}/Microsoft/Edge/Application/msedge.exe`,
    "/usr/bin/chromium",
  ].find((p) => p && existsSync(p));
  assert.ok(executablePath, "Set TEST_BROWSER to an installed Chromium or Edge");

  const css = [
    "../src/app.css",
    "../src/components/SessionDelegateBar.css",
  ]
    .map((p) => readFileSync(new URL(p, import.meta.url), "utf8"))
    .join("\n");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    for (const dev of [false, true]) {
      const bundleCode = await compileSessionDelegateBundle(dev);
      const page = await browser.newPage({ viewport: { width: 1200, height: 820 } });
      const pageErrors = [];
      page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));

      const html = `<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><style>${css}</style></head><body><div id="root"></div></body></html>`;
      await page.route("http://delegate.test/", (route) =>
        route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: html }),
      );
      await page.goto("http://delegate.test/", { waitUntil: "domcontentloaded" });

      await page.evaluate(() => {
        const listeners = new Map();
        let revSeq = 1;
        let presetSeq = 1;
        const db = { sessions: {}, presets: [], activities: [], stickyThreads: {} };
        window.__mockDb = db;
        window.__testEvents = {
          ipcCalls: [],
          openedThreads: [],
          views: [],
          toasts: [],
          refreshedThreads: 0,
          shortcutCapture: [],
        };
        window.__mockListen = (event, handler) => {
          if (!listeners.has(event)) listeners.set(event, new Set());
          listeners.get(event).add(handler);
          return () => listeners.get(event)?.delete(handler);
        };
        window.__mockInvoke = async (cmd, args) => {
          window.__testEvents.ipcCalls.push({ cmd, args });
          if (cmd === "delegate_snapshot") return structuredClone(db);
          if (cmd === "delegate_set_session_config") {
            const cfg = args.config;
            const saved = {
              ...cfg,
              revision: revSeq++,
              updatedAt: Date.now(),
            };
            db.sessions[saved.threadId] = saved;
            return structuredClone(saved);
          }
          if (cmd === "delegate_clear_session_config") {
            delete db.sessions[args.threadId];
            const prefix = `${args.threadId}::`;
            for (const key of Object.keys(db.stickyThreads)) {
              if (key.startsWith(prefix)) delete db.stickyThreads[key];
            }
            return null;
          }
          if (cmd === "delegate_save_preset") {
            const p = args.preset;
            const now = Date.now();
            const saved = {
              ...p,
              id: p.id || `preset-${presetSeq++}`,
              createdAt: now,
              updatedAt: now,
            };
            db.presets.unshift(saved);
            return structuredClone(saved);
          }
          if (cmd === "delegate_delete_preset") {
            db.presets = db.presets.filter((x) => x.id !== args.presetId);
            return null;
          }
          if (cmd === "delegate_cancel_activity") {
            const act = db.activities.find((x) => x.id === args.activityId);
            if (act) act.status = "cancelled";
            return null;
          }
          if (cmd === "delegate_reset_target_session") {
            const prefix = `${args.commanderThreadId}::`;
            const alias = args.targetAlias ? String(args.targetAlias).toLowerCase() : "";
            for (const key of Object.keys(db.stickyThreads)) {
              if (!key.startsWith(prefix)) continue;
              if (!alias || key.slice(prefix.length).toLowerCase() === alias) {
                delete db.stickyThreads[key];
              }
            }
            return null;
          }
          return null;
        };
      });

      await page.addScriptTag({ type: "module", content: bundleCode });

      // 1. Starts unconfigured with subtle single pill aligned on the right (clear of left .composer-notes)
      const triggerBtn = page.getByRole("button", { name: "指挥会话" });
      await triggerBtn.waitFor();
      const idleLayout = await page.evaluate(() => {
        const bar = document.querySelector(".sdb-bar").getBoundingClientRect();
        const trigger = document.querySelector(".sdb-trigger").getBoundingClientRect();
        const notes = document.querySelector(".composer-notes").getBoundingClientRect();
        return { bar, trigger, notes };
      });
      assert.ok(
        Math.abs(idleLayout.trigger.right - idleLayout.bar.right) <= 1.5,
        `idle trigger should be right-aligned (trigger.right=${idleLayout.trigger.right}, bar.right=${idleLayout.bar.right})`,
      );
      assert.ok(
        idleLayout.trigger.left >= idleLayout.notes.right,
        `idle trigger must sit right of .composer-notes (trigger.left=${idleLayout.trigger.left}, notes.right=${idleLayout.notes.right})`,
      );
      await triggerBtn.click();
      await page.locator(".sdb-modal").waitFor();

      // Verify prominent continuation segmented toggle defaults to "续聊原会话（推荐）" and switches cleanly
      const continueBtn = page.getByRole("button", { name: "续聊原会话（推荐）" });
      const freshBtn = page.getByRole("button", { name: "每次开新会话" });
      assert.equal(await continueBtn.getAttribute("aria-pressed"), "true");
      await freshBtn.click();
      assert.equal(await freshBtn.getAttribute("aria-pressed"), "true");
      assert.equal(await continueBtn.getAttribute("aria-pressed"), "false");
      await continueBtn.click();
      assert.equal(await continueBtn.getAttribute("aria-pressed"), "true");

      // 2. Apply built-in preset "仅规划提示词 → 交给目标", then "规划方案 → 交给目标实现 → 验收"
      await page.getByRole("button", { name: "仅规划提示词 → 交给目标" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 3);
      assert.equal(await page.locator(".sdb-stage-name").first().inputValue(), "梳理提示词");

      await page.getByRole("button", { name: "规划方案 → 交给目标实现 → 验收" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 3);
      assert.equal(await page.locator(".sdb-stage-name").first().inputValue(), "调研并规划方案");

      // 3. Add a 4th stage, toggle owner pill (当前会话参与 <-> 交给目标会话), then remove it
      await page.getByRole("button", { name: "+ 加一阶段" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 4);
      const fourthOwnerBtn = page.locator(".sdb-stage-row").nth(3).locator(".sdb-owner-pill");
      const beforeOwner = await fourthOwnerBtn.innerText();
      assert.ok(beforeOwner === "当前会话参与" || beforeOwner === "交给目标会话");
      await fourthOwnerBtn.click();
      const afterOwner = await fourthOwnerBtn.innerText();
      assert.notEqual(beforeOwner, afterOwner);
      await page.locator(".sdb-stage-row").nth(3).getByRole("button", { name: "删除阶段" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 3);

      // 4. Save & delete a user preset inline
      await page.getByRole("button", { name: "存为预设" }).click();
      await page.getByLabel("预设名称").fill("我的常用三段");
      await page.locator(".sdb-save-preset-row").getByRole("button", { name: "保存", exact: true }).click();
      await page.locator(".sdb-preset-saved", { hasText: "我的常用三段" }).waitFor();
      await page.getByRole("button", { name: "删除预设 我的常用三段" }).click();
      assert.equal(await page.locator(".sdb-preset-saved").count(), 0);

      // 5. Save & enable -> compact active bar with stage breadcrumb + continuation tag, right-aligned clear of notes
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-modal").waitFor({ state: "detached" });
      await page.locator(".sdb-status-text", { hasText: "指挥: 本地 Codex / GPT-5.4" }).waitFor();
      await page.locator(".sdb-status-mode", { hasText: "续聊原会话" }).waitFor();
      assert.equal(await page.locator(".sdb-stage-pill").count(), 3);
      const activeLayout = await page.evaluate(() => {
        const bar = document.querySelector(".sdb-bar").getBoundingClientRect();
        const strip = document.querySelector(".sdb-active-strip").getBoundingClientRect();
        const notes = document.querySelector(".composer-notes").getBoundingClientRect();
        return { bar, strip, notes };
      });
      assert.ok(
        Math.abs(activeLayout.strip.right - activeLayout.bar.right) <= 1.5,
        `active strip should be right-aligned (strip.right=${activeLayout.strip.right}, bar.right=${activeLayout.bar.right})`,
      );
      assert.ok(
        activeLayout.strip.left >= activeLayout.notes.right,
        `active strip must not overlap left .composer-notes (strip.left=${activeLayout.strip.left}, notes.right=${activeLayout.notes.right})`,
      );

      // 6. Push a live running DelegationActivity (without stickyThreads yet) -> "重开新会话" must stay hidden
      await page.evaluate(() => {
        const act = {
          id: "act-1",
          commanderThreadId: "thread-main",
          targetAlias: "gpt",
          targetName: "GPT",
          agentKind: "lyra",
          model: "local-codex/gpt-5.4",
          threadId: "thread-driven-gpt-1",
          status: "running",
          turns: 2,
          promptPreview: "实现新的会话内指挥条",
          outputPreview: "",
          error: null,
          startedAt: Date.now() - 3000,
          updatedAt: Date.now(),
          finishedAt: null,
        };
        window.__mockDb.activities = [act];
        window.__applyDelegateActivity(act);
      });

      const chip = page.locator(".sdb-activity-chip");
      await chip.waitFor();
      assert.match(await chip.innerText(), /第 2 轮/);
      const chipLayout = await page.evaluate(() => {
        const activities = document.querySelector(".sdb-activities").getBoundingClientRect();
        const chipRect = document.querySelector(".sdb-activity-chip").getBoundingClientRect();
        const notes = document.querySelector(".composer-notes").getBoundingClientRect();
        return { activities, chipRect, notes };
      });
      assert.ok(
        Math.abs(chipLayout.chipRect.right - chipLayout.activities.right) <= 1.5,
        `activity chip should be right-aligned (chip.right=${chipLayout.chipRect.right}, activities.right=${chipLayout.activities.right})`,
      );
      assert.ok(
        chipLayout.chipRect.left >= chipLayout.notes.right,
        `activity chip must sit right of .composer-notes (chip.left=${chipLayout.chipRect.left}, notes.right=${chipLayout.notes.right})`,
      );
      assert.equal(
        await page.getByRole("button", { name: "重开新会话" }).count(),
        0,
        "重开新会话 must stay hidden when only activities exist without stickyThreads",
      );

      // Populate stickyThreads -> "重开新会话" appears, clicking resets and hides it immediately
      await page.evaluate(() => {
        window.__mockDb.stickyThreads["thread-main::gpt"] = "thread-driven-gpt-1";
        window.__applyDelegateSnapshot(structuredClone(window.__mockDb));
      });
      await page.getByRole("button", { name: "重开新会话" }).waitFor();
      await page.getByRole("button", { name: "重开新会话" }).click();
      await page.getByRole("button", { name: "重开新会话" }).waitFor({ state: "detached" });
      const resetCalls = await page.evaluate(() =>
        window.__testEvents.ipcCalls.filter((c) => c.cmd === "delegate_reset_target_session"),
      );
      assert.equal(resetCalls.length, 1);
      assert.equal(resetCalls[0].args.commanderThreadId, "thread-main");

      await chip.getByRole("button", { name: "查看会话 →" }).click();
      await page.waitForFunction(() => window.__testEvents.openedThreads.includes("thread-driven-gpt-1"));
      const navState = await page.evaluate(() => ({
        opened: window.__testEvents.openedThreads,
        refreshed: window.__testEvents.refreshedThreads,
      }));
      assert.deepEqual(navState.opened, ["thread-driven-gpt-1"]);
      assert.ok(navState.refreshed >= 1);

      await chip.getByRole("button", { name: "停止" }).click();
      const cancelCalls = await page.evaluate(() =>
        window.__testEvents.ipcCalls.filter((c) => c.cmd === "delegate_cancel_activity"),
      );
      assert.equal(cancelCalls.length, 1);
      assert.equal(cancelCalls[0].args.activityId, "act-1");

      // Completed update hides "停止" while keeping "查看会话 →"
      await page.evaluate(() => {
        window.__applyDelegateActivity({
          id: "act-1",
          commanderThreadId: "thread-main",
          targetAlias: "gpt",
          targetName: "GPT",
          agentKind: "lyra",
          model: "local-codex/gpt-5.4",
          threadId: "thread-driven-gpt-1",
          status: "completed",
          turns: 2,
          promptPreview: "实现新的会话内指挥条",
          outputPreview: "已完成改动并通过测试",
          error: null,
          startedAt: Date.now() - 5000,
          updatedAt: Date.now(),
          finishedAt: Date.now(),
        });
      });
      assert.equal(await chip.getByRole("button", { name: "停止" }).count(), 0);
      assert.equal(await chip.getByRole("button", { name: "查看会话 →" }).count(), 1);

      // 7. Quick toggle off from compact bar -> returns to subtle pill
      await page.locator(".sdb-bar-btn-off", { hasText: "关闭" }).click();
      await page.getByRole("button", { name: "指挥会话" }).waitFor();

      // 8. Re-open and switch to "指定已有会话" (must exclude current/terminal/subagent threads)
      await page.getByRole("button", { name: "指挥会话" }).click();
      await page.getByRole("button", { name: "指定已有会话" }).click();
      const threadOptions = await page.getByLabel("选择已有会话").locator("option").allInnerTexts();
      assert.ok(threadOptions.some((t) => t.includes("后端架构老会话")), "eligible existing thread listed");
      assert.ok(!threadOptions.some((t) => t.includes("当前主会话")), "current thread excluded");
      assert.ok(!threadOptions.some((t) => t.includes("终端会话")), "terminal thread excluded");
      assert.ok(!threadOptions.some((t) => t.includes("分身子会话")), "subagent thread excluded");

      await page.getByLabel("选择已有会话").selectOption("thread-existing-gpt");
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-modal").waitFor({ state: "detached" });
      await page.locator(".sdb-status-text", { hasText: "指挥: 会话「后端架构老会话」" }).waitFor();

      // 9. Switch across all 3 Nova themes with zero runtime errors
      for (const theme of ["ink-light", "rainbow", "ink-dark"]) {
        await page.evaluate((t) => {
          document.documentElement.dataset.theme = t;
        }, theme);
      }

      assert.deepEqual(pageErrors, [], `zero runtime errors in ${dev ? "dev" : "prod"} bundle`);
      await page.close();
    }
  } finally {
    await browser.close();
  }
});

// ======================== 3. Wiring & Guardrail Assertions ========================

test("legacy orchestrator page removed and in-session delegation wired cleanly", () => {
  for (const removed of [
    "../src/components/OrchestratorView.tsx",
    "../src/components/OrchestratorView.css",
    "../src/components/OrchestratorPlanModal.tsx",
    "../src/components/OrchestratorPlanModal.css",
    "../src/components/OrchestratorRunInspector.tsx",
  ]) {
    assert.equal(existsSync(new URL(removed, import.meta.url)), false, `${removed} should be deleted`);
  }

  const app = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
  const sidebar = readFileSync(new URL("../src/components/Sidebar.tsx", import.meta.url), "utf8");
  const store = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8");
  const terminalSessions = readFileSync(new URL("../src/terminalSessions.ts", import.meta.url), "utf8");
  const chatView = readFileSync(new URL("../src/components/ChatView.tsx", import.meta.url), "utf8");
  const terminalView = readFileSync(new URL("../src/components/TerminalSessionView.tsx", import.meta.url), "utf8");
  const barTsx = readFileSync(new URL("../src/components/SessionDelegateBar.tsx", import.meta.url), "utf8");
  const barCss = readFileSync(new URL("../src/components/SessionDelegateBar.css", import.meta.url), "utf8");

  assert.doesNotMatch(app, /OrchestratorView|"orchestrator"/);
  assert.doesNotMatch(sidebar, /"orchestrator"|任务编排|<IconOrchestrator/);
  assert.match(store, /view:\s*"home" \| "schedule" \| "knowledge" \| "jianpu"/);
  assert.doesNotMatch(store, /onOrchestratorTerminalDispatch|onOrchestratorRunUpdated|dispatchOrchestratorTerminalSend/);
  assert.match(store, /onDelegateChanged\(/);
  assert.match(store, /onDelegateActivity\(/);
  assert.match(store, /applyDelegateActivityUpdate\(/);
  assert.doesNotMatch(terminalSessions, /dispatchOrchestratorTerminalSend/);

  assert.match(chatView, /<SessionDelegateBar\b/);
  assert.match(terminalView, /<SessionDelegateBar\b/);
  assert.match(terminalView, /buildBriefIfPending\(/);

  assert.doesNotMatch(barTsx, /AntigravityAccountPicker/, "must NOT use AntigravityAccountPicker in forms");
  assert.doesNotMatch(barCss, /backdrop-filter/i, "must NOT use backdrop-filter");
  assert.match(barCss, /\.sdb-bar\s*\{[^}]*justify-content:\s*flex-end/, ".sdb-bar must be right-aligned");
  assert.match(barCss, /\.sdb-activities\s*\{[^}]*justify-content:\s*flex-end/, ".sdb-activities must be right-aligned");
  assert.match(barCss, /\.sdb-active-strip\s*\{[^}]*width:\s*fit-content/, ".sdb-active-strip must size to content instead of stretching over left notes");

  // StageRail + CLI /stage wiring checks
  const stageRailTsx = readFileSync(new URL("../src/components/StageRail.tsx", import.meta.url), "utf8");
  const appCss = readFileSync(new URL("../src/app.css", import.meta.url), "utf8");
  assert.match(chatView, /<StageRail\b/);
  assert.match(terminalView, /<StageRail\b/);
  const workspaceCloseIdx = terminalView.indexOf("<StageRail");
  const terminalBodyIdx = terminalView.indexOf('class="terminal-session-body"');
  assert.ok(workspaceCloseIdx > terminalBodyIdx, "TerminalSessionView must mount StageRail after terminal-agy-workspace (far right)");
  assert.match(stageRailTsx, /删除终端会话/);
  assert.match(appCss, /\.stage-rail-item\.running::before/);
  assert.doesNotMatch(appCss.slice(appCss.indexOf(".stage-rail {"), appCss.indexOf(".stage-rail {") + 3200), /backdrop-filter/i);
  assert.match(store, /export\s*\{\s*parseStageInput\s*,\s*startStageThread\s*\}/);
});

// ======================== 4. Terminal CLI StageRail + /stage Interception ========================

async function compileTerminalStageBundle(dev) {
  const entry = `
    import { render } from "@solidjs/web";
    import { createSignal, flush, Show } from "solid-js";
    import TerminalSessionView from "./src/components/TerminalSessionView";
    import { applyDelegateSnapshot } from "./src/orchestrator";
    import { setState, state } from "./src/store";

    const [mounted, setMounted] = createSignal(true);
    window.__setTerminalMounted = (v) => flush(() => setMounted(v));
    window.__setStoreState = (fn) => flush(() => setState(fn));
    window.__getStoreState = () => state;
    window.__applyDelegateSnapshot = applyDelegateSnapshot;

    render(
      () => (
        <div class="app" style="height: 100vh; width: 100vw; display: flex; flex-direction: column;">
          <div class="app-body" style="flex: 1; min-height: 0; display: flex;">
            <Show when={mounted()}>
              <TerminalSessionView threadId="agy-root" />
            </Show>
          </div>
        </div>
      ),
      document.getElementById("root"),
    );
  `;

  const mockStore = `
    import { createStore } from "solid-js";
    export const STAGE_COMMAND_PATTERN = /(^|\\s)\\/stage(\\d*)(?:[ \\t]+|(?=\\r?\\n)|$)/i;
    export function parseStageInput(input) {
      const match = STAGE_COMMAND_PATTERN.exec(input);
      if (!match) return null;
      const commandStart = match.index + match[1].length;
      const stageNumber = match[2] ? Number(match[2]) : 1;
      if (!Number.isSafeInteger(stageNumber) || stageNumber < 1) {
        throw new Error("Stage 编号必须从 1 开始，例如 /stage2 复核当前方案");
      }
      const stagePrompt = input.slice(commandStart + match[0].length - match[1].length).trim();
      if (!stagePrompt) throw new Error("请在 /stage 后输入新会话提示词，例如 /stage 复核当前方案");
      return { currentPrompt: input.slice(0, commandStart).trim(), stagePrompt, stageIndex: stageNumber - 1 };
    }
    export const [state, setState] = createStore({
      view: "home",
      currentId: "agy-root",
      cwd: "D:\\\\code\\\\nova-client-master",
      title: "反重力指挥主会话",
      theme: "ink-dark",
      running: { "gpt-child": true },
      unreadTurns: { "stage-1": 2 },
      titleTyping: {},
      threads: [
        {
          id: "agy-root",
          title: "反重力指挥主会话",
          cwd: "D:\\\\code\\\\nova-client-master",
          agentKind: "lyra",
          model: "",
          createdAt: 100,
          updatedAt: 500,
          running: false,
          starred: false,
          unreadTurns: 0,
          terminalThread: true,
          terminalConfig: {
            mode: "antigravity",
            bypassPermissions: true,
            model: "gemini-3-pro",
            agyAccountId: "acc-1",
            initCommand: "",
            shell: "",
            args: [],
          },
          agyConversationId: "conv-agy-001",
        },
        {
          id: "stage-1",
          title: "复核重构方案",
          cwd: "D:\\\\code\\\\nova-client-master",
          agentKind: "lyra",
          model: "local-codex/gpt-5.4",
          createdAt: 200,
          updatedAt: 600,
          running: false,
          starred: false,
          unreadTurns: 2,
          parentThreadId: "agy-root",
          stageSourceThreadId: "agy-root",
        },
        {
          id: "gpt-child",
          title: "[指挥·GPT-5.4] 实现后端接口",
          cwd: "D:\\\\code\\\\nova-client-master",
          agentKind: "lyra",
          model: "local-codex/gpt-5.4",
          createdAt: 300,
          updatedAt: 700,
          running: true,
          starred: false,
          unreadTurns: 0,
          parentThreadId: "agy-root",
        },
      ],
      modelOptions: {
        lyra: {
          configOptions: [{ id: "model", options: [{ value: "local-codex/gpt-5.4", name: "本地 Codex / GPT-5.4", description: "" }] }],
          modes: null,
        },
        antigravity: {
          configOptions: [{ id: "model", options: [{ value: "gemini-3-pro", name: "Gemini 3 Pro", description: "" }] }],
          modes: null,
        },
      },
      settings: { lyraEnabled: true, antigravityEnabled: true, terminalFontSize: 13 },
      antigravityAccounts: {
        accounts: [{ id: "acc-1", email: "cmd@example.com", label: "指挥主号", authMethod: "oauth", appDataDir: "d", addedAt: 1, lastUsedAt: 1 }],
        activeAccountId: "acc-1",
        currentEmail: "cmd@example.com",
        currentAuthMethod: "oauth",
        credentialSupported: true,
        canInteractiveLogin: true,
      },
    });
    export const ALL_AGENT_KINDS = ["lyra", "antigravity"];
    export const enabledAgentKinds = () => ["lyra", "antigravity"];
    export const ensureModelOptions = async () => {};
    export const refreshAntigravityAccounts = async () => state.antigravityAccounts;
    export const refreshAntigravityQuota = async () => {};
    export const refreshThreads = async () => { window.__stageEvents.refreshedThreads += 1; };
    export const modelChoices = (kind) => state.modelOptions[kind]?.configOptions?.[0]?.options ?? [];
    export const modelFavoriteIds = () => [];
    export const toggleModelFavorite = () => {};
    export const resolveAvailableModel = (kind, current) => current || modelChoices(kind)[0]?.value || "";
    export const lastUsed = {
      agentKind: () => "lyra",
      model: () => "local-codex/gpt-5.4",
      modelName: () => "GPT-5.4",
    };
    export const isSubagentThread = (id = state.currentId) => !!state.threads.find((t) => t.id === id)?.subagent;
    export const markThreadSwitchPointerDown = () => {};
    export const searchReveal = () => null;
    export const setSearchReveal = () => {};
    export const setView = (v) => { setState((s) => { s.view = v; }); };
    export const openThread = async (threadId) => {
      window.__stageEvents.openedThreads.push(threadId);
    };
    export const deleteThread = async (threadId) => {
      window.__stageEvents.deletedThreads.push(threadId);
    };
    export const startStageThread = async (sourceThreadId, prompt) => {
      window.__stageEvents.startedStages.push({ sourceThreadId, prompt });
      if (window.__unmountOnStageStart) {
        window.__unmountOnStageStart = false;
        window.__setTerminalMounted(false);
        await Promise.resolve();
      }
    };
    export const showToast = (msg) => {
      window.__stageEvents.toasts.push(msg);
    };
  `;

  const mockTerminalSessions = `
    import { createSignal } from "solid-js";
    const [tabStatus, setTabStatus] = createSignal("running");
    const mockTab = {
      id: "tab-agy-1",
      cwd: "D:\\\\code\\\\nova-client-master",
      disposed: false,
      status: tabStatus,
      error: () => "",
      setCliReady: () => {},
      terminal: { focus: () => {}, hasSelection: () => false },
      getInputDiagnostics: () => ({
        now: Date.now(), lastOutputAt: 0, lastResizeAt: 0, lastCancelAt: 0, lastControlReplyAt: 0,
        isConpty: true, sendFocusMode: false, bracketedPasteMode: true,
      }),
    };
    window.__setTerminalTabStatus = (status) => setTabStatus(status);
    export const getTerminalGroup = () => ({ tabs: () => [mockTab], activeId: () => mockTab.id });
    export const registerTerminalReclaimGuard = () => () => {};
    export const closeTerminalTab = async () => {};
    export const createTerminalTab = () => mockTab;
    export const sendTerminalCancel = () => true;
    export const sendTerminalSwarmBoardToggle = async () => true;
    export const sendTerminalKeySteps = async () => true;
    export const waitForTerminalIdleSettle = async () => true;
    export const sendTerminalInput = async (_tab, payload, opts) => {
      window.__stageEvents.terminalInputs.push({ payload, submit: opts?.submit });
      return true;
    };
  `;

  const mockWorkspaceTerminal = `
    export default function WorkspaceTerminal(props) {
      return (
        <section class="workspace-terminal" aria-label="交互式终端">
          <div class="workspace-terminal-surface" style="display:flex;flex-direction:column;gap:8px;font-family:var(--mono);font-size:12px;color:#d6dce8;padding:14px;">
            <div style="color:#7dd3fc;">● Antigravity CLI · gemini-3-pro · Bypass</div>
            <div style="color:#94a3b8;">$ agy --resume conv-agy-001</div>
            <div style="color:#e2e8f0;">&gt; 已通过 nova_delegate 派发 GPT-5.4 后台实现接口，同时支持 /stage 开启轻量复核。</div>
            <div style="color:#86efac;">✓ 等待指令或通过右侧 StageRail 切换会话…</div>
          </div>
          <div class="workspace-terminal-status">
            <span>{props.cwd}</span>
            <span class="workspace-terminal-state tone-idle">{props.agentStateLabel || "空闲"}</span>
            <span>{props.statusSummary || "Antigravity CLI"}</span>
          </div>
        </section>
      );
    }
  `;

  const mockModules = {
    "@tauri-apps/api/core": `export const invoke = (cmd, args) => window.__mockInvoke(cmd, args ?? {}); export const convertFileSrc = (p) => p;`,
    "@tauri-apps/api/event": `export const listen = async (event, handler) => window.__mockListen(event, handler);`,
    "@tauri-apps/plugin-dialog": `
      export const confirm = async (msg, opts) => {
        window.__stageEvents.confirms.push({ msg, opts });
        return false;
      };
      export const message = async (msg) => { window.__stageEvents.messages.push(msg); };
      export const open = async () => null;
    `,
    store: mockStore,
    terminalSessions: mockTerminalSessions,
    sessionShortcuts: `export const setShortcutCaptureActive = () => {};`,
    ipc: `
      export const fileUriPath = (p) => p;
      export const api = {
        getTerminalCliState: async () => ({ phase: "idle", taskCount: 0, subagentCount: 0, coordinatorBusy: false, hasSwarm: false, modelLabel: "Gemini 3 Pro" }),
        getAgyTerminalTurns: async () => [
          {
            index: 1,
            prompt: "请先梳理反重力 CLI 指挥 GPT-5.4 实现 StageRail 的方案",
            images: [],
            promptTimestamp: 1700000000000,
            response: "已完成前端架构拆解，并已委派 GPT-5.4 在子会话中实现后端接口，你可以随时用 /stage 开启轻量复核，或在最右侧 StageRail 一键切换。",
            responseTimestamp: 1700000010000,
            model: "gemini-3-pro",
            responses: [
              { stepIndex: 1, text: "已完成前端架构拆解，并已委派 GPT-5.4 在子会话中实现后端接口，你可以随时用 /stage 开启轻量复核，或在最右侧 StageRail 一键切换。", timestamp: 1700000010000, model: "gemini-3-pro" },
            ],
            asks: [],
            backgroundTasks: [],
          },
        ],
        getAgyTerminalSwarm: async () => null,
        getDevinTerminalModels: async () => ({ configOptions: [] }),
        saveTerminalAttachments: async (attachments) => {
          window.__stageEvents.savedAttachments.push(attachments.length);
          return attachments.map((_, i) => "C:/tmp/att-" + i + ".png");
        },
        clipboardFilePaths: async () => [],
        clipboardImage: async () => null,
        renameThread: async () => {},
        setThreadStarred: async () => {},
        openInTerminal: async () => {},
        openInExplorer: async () => {},
      };
    `,
    TitleBar: `export function TitleBarPortal(props) { return <div class="titlebar-view" style="height:44px;flex:none;display:flex;align-items:center;padding:0 12px;border-bottom:1px solid var(--border-light);">{props.children}</div>; }`,
    AntigravityQuotaBadge: `export function AntigravityQuotaBadge() { return null; }`,
    TerminalAgyHandoffPicker: `export function TerminalAgyHandoffPicker() { return null; }`,
    WorkspaceTerminal: mockWorkspaceTerminal,
  };

  const { outputFiles } = await build({
    stdin: {
      contents: transform(entry, { filename: "terminal-stage-fixture.tsx", dev }).code,
      resolveDir: repoRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", ...(dev ? ["development"] : [])],
    loader: { ".css": "empty" },
    plugins: [
      {
        name: "terminal-stage-ui-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^@tauri-apps\/(api\/(core|event)|plugin-dialog)$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onResolve(
            { filter: /^(\.\.\/|\.\/src\/|\.\/)(store|terminalSessions|sessionShortcuts|ipc|TitleBar|AntigravityQuotaBadge|TerminalAgyHandoffPicker|WorkspaceTerminal)$/ },
            ({ path }) => ({
              path: path.replace(/^(\.\.\/|\.\/src\/|\.\/)/, ""),
              namespace: "mock",
            }),
          );
          builder.onLoad({ filter: /.*/, namespace: "mock" }, ({ path }) => {
            const contents = mockModules[path];
            if (path === "WorkspaceTerminal" || path === "TitleBar") {
              return {
                loader: "ts",
                contents: transform(contents, { filename: `${path}.tsx`, dev }).code,
                resolveDir: repoRoot,
              };
            }
            return { loader: "js", contents, resolveDir: repoRoot };
          });
          builder.onLoad({ filter: /\.tsx$/ }, ({ path }) => ({
            loader: "ts",
            contents: transform(readFileSync(path, "utf8"), { filename: path, dev }).code,
          }));
        },
      },
    ],
  });
  return outputFiles[0].text;
}

test("TerminalSessionView renders far-right StageRail and TerminalComposer intercepts /stage without hijacking native CLI commands", async () => {
  const executablePath = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    `${process.env.ProgramFiles}/Google/Chrome/Application/chrome.exe`,
    `${process.env["ProgramFiles(x86)"]}/Microsoft/Edge/Application/msedge.exe`,
    "/usr/bin/chromium",
  ].find((p) => p && existsSync(p));
  assert.ok(executablePath, "Set TEST_BROWSER to an installed Chromium or Edge");

  const css = [
    "../src/app.css",
    "../src/components/WorkspaceTerminal.css",
    "../src/components/SessionDelegateBar.css",
  ]
    .map((p) => readFileSync(new URL(p, import.meta.url), "utf8"))
    .join("\n");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    for (const dev of [false, true]) {
      const bundleCode = await compileTerminalStageBundle(dev);
      const page = await browser.newPage({ viewport: { width: 1360, height: 840 } });
      const pageErrors = [];
      page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));

      const html = `<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><style>${css}</style></head><body><div id="root"></div></body></html>`;
      await page.route("http://terminal-stage.test/", (route) =>
        route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: html }),
      );
      await page.goto("http://terminal-stage.test/", { waitUntil: "domcontentloaded" });

      await page.evaluate(() => {
        const listeners = new Map();
        window.__stageEvents = {
          openedThreads: [],
          deletedThreads: [],
          startedStages: [],
          terminalInputs: [],
          savedAttachments: [],
          toasts: [],
          confirms: [],
          messages: [],
          refreshedThreads: 0,
        };
        window.__mockListen = (event, handler) => {
          if (!listeners.has(event)) listeners.set(event, new Set());
          listeners.get(event).add(handler);
          return () => listeners.get(event)?.delete(handler);
        };
        window.__emitEvent = (event, payload) => {
          for (const handler of listeners.get(event) ?? []) {
            handler({ event, payload });
          }
        };
        window.__mockInvoke = async (cmd) => {
          if (cmd === "delegate_snapshot") {
            return {
              sessions: {
                "agy-root": {
                  threadId: "agy-root",
                  enabled: true,
                  targets: [
                    {
                      id: "t-gpt",
                      alias: "gpt",
                      name: "GPT-5.4",
                      mode: "model",
                      runner: "lyra",
                      model: "local-codex/gpt-5.4",
                      reasoningEffort: "",
                      agyAccountId: "",
                      targetThreadId: "",
                      roleNote: "",
                      reuseSession: true,
                      autoConfirm: true,
                    },
                  ],
                  stages: [
                    { id: "s1", name: "方案规划", owner: "self", targetAlias: "", note: "" },
                    { id: "s2", name: "编码实现", owner: "target", targetAlias: "gpt", note: "" },
                  ],
                  revision: 1,
                  updatedAt: 500,
                },
              },
              presets: [],
              activities: [
                {
                  id: "act-1",
                  commanderThreadId: "agy-root",
                  targetAlias: "gpt",
                  targetName: "GPT-5.4",
                  agentKind: "lyra",
                  model: "local-codex/gpt-5.4",
                  threadId: "gpt-child",
                  status: "running",
                  turns: 1,
                  promptPreview: "实现后端接口与单测",
                  outputPreview: "",
                  startedAt: Date.now() - 12_000,
                  updatedAt: Date.now(),
                },
              ],
              stickyThreads: { "agy-root::gpt": "gpt-child" },
            };
          }
          if (cmd === "delegate_build_brief") return null;
          return null;
        };
      });

      await page.addScriptTag({ type: "module", content: bundleCode });

      // 1. Far-right StageRail placement: direct sibling AFTER .terminal-agy-workspace inside .chat-shell
      const rail = page.locator("aside.stage-rail");
      await rail.waitFor();
      const layoutInfo = await page.evaluate(() => {
        const shell = document.querySelector(".chat-shell");
        const workspace = document.querySelector(".terminal-agy-workspace");
        const termBody = document.querySelector(".terminal-session-body");
        const stageRail = document.querySelector("aside.stage-rail");
        const children = Array.from(shell?.children ?? []).map((el) => el.className);
        return {
          children,
          railInsideWorkspace: !!workspace?.contains(stageRail),
          workspaceRect: workspace?.getBoundingClientRect().toJSON(),
          termRect: termBody?.getBoundingClientRect().toJSON(),
          railRect: stageRail?.getBoundingClientRect().toJSON(),
        };
      });
      assert.equal(layoutInfo.railInsideWorkspace, false, "StageRail must sit outside .terminal-agy-workspace");
      assert.ok(layoutInfo.children.at(-1)?.includes("stage-rail"), "StageRail must be the far-right child of .chat-shell");
      assert.ok(
        layoutInfo.railRect.x >= layoutInfo.termRect.x + layoutInfo.termRect.width - 2,
        "StageRail must be rendered to the right of WorkspaceTerminal",
      );

      // 2. Verify StageRail items, active/unread/running states, and switching
      const items = rail.locator(".stage-rail-item");
      assert.equal(await items.count(), 3);
      assert.equal(await rail.locator(".stage-rail-count").textContent(), "3 个事件");
      assert.equal(await items.nth(0).locator("span").first().textContent(), "反重力指挥主会话");
      assert.ok(await items.nth(0).evaluate((el) => el.classList.contains("active")));
      assert.equal(await items.nth(1).locator("span").first().textContent(), "复核重构方案");
      assert.equal(await items.nth(1).locator(".thread-unread-badge").textContent(), "2");
      assert.equal(await items.nth(2).locator("span").first().textContent(), "[指挥·GPT-5.4] 实现后端接口");
      assert.ok(await items.nth(2).evaluate((el) => el.classList.contains("running")), "running GPT worker must show running class");

      // Optional screenshot capture on prod bundle when requested by env var
      if (!dev && process.env.STAGE_RAIL_SCREENSHOT_PATH) {
        await page.locator(".sdb-activity-chip").waitFor();
        await page.screenshot({ path: process.env.STAGE_RAIL_SCREENSHOT_PATH, fullPage: false });
      }

      // Click delegated GPT child in StageRail -> switches thread
      await items.nth(2).click();
      await page.waitForFunction(() => window.__stageEvents.openedThreads.includes("gpt-child"));

      // Context menu on terminal root shows terminal-aware delete warning including descendants
      await items.nth(0).click({ button: "right" });
      const deleteBtn = page.locator(".repo-time-context-menu button", { hasText: "删除终端会话" });
      await deleteBtn.waitFor();
      await deleteBtn.click();
      const confirmEntry = await page.evaluate(() => window.__stageEvents.confirms.at(-1));
      assert.match(confirmEntry.msg, /删除终端会话「反重力指挥主会话」/);
      assert.match(confirmEntry.msg, /其后的 2 个阶段会话也会一起删除/);

      // 3. TerminalComposer slash autocomplete & /stage interception
      const input = page.locator("textarea.terminal-composer-input");
      await input.waitFor();

      // Native CLI commands (/plan, /swarm) must NOT open /stage menu and must pass to PTY
      await input.fill("/plan 设计架构");
      assert.equal(await page.locator(".slash-menu").count(), 0, "/plan must not trigger /stage popup");
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.terminalInputs.some((x) => x.payload === "/plan 设计架构"));
      assert.equal(await page.evaluate(() => window.__stageEvents.startedStages.length), 0);

      // Pure CLI UI slash command (/swarm board) bypasses queue and passes straight to PTY
      await input.fill("/swarm board");
      assert.equal(await page.locator(".slash-menu").count(), 0, "/swarm must not trigger /stage popup");
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.terminalInputs.some((x) => x.payload === "/swarm board"));
      assert.equal(await page.evaluate(() => window.__stageEvents.startedStages.length), 0);

      // Settle the optimistic /plan turn so CLI returns idle before next prompt turn
      await page.evaluate(() => {
        window.__emitEvent("terminal:agy-turns", {
          threadId: "agy-root",
          conversationId: "conv-agy-001",
          turns: [
            { index: 1, prompt: "t1", images: [], promptTimestamp: 1, response: "r1", responseTimestamp: 2, model: "gemini-3-pro", responses: [], asks: [], backgroundTasks: [] },
            { index: 2, prompt: "/plan 设计架构", images: [], promptTimestamp: 3, response: "ok", responseTimestamp: 4, model: "gemini-3-pro", responses: [], asks: [], backgroundTasks: [] },
          ],
        });
        window.__emitEvent("terminal:agy-state", { threadId: "agy-root", sessionId: "tab-agy-1", state: "idle" });
      });

      // Typing /st opens lightweight /stage-only suggestion menu; Tab inserts "/stage "
      await input.fill("/st");
      const slashMenu = page.locator(".slash-menu");
      await slashMenu.waitFor();
      assert.equal(await slashMenu.locator(".slash-item").count(), 1);
      assert.equal(await slashMenu.locator(".slash-title").textContent(), "/stage");
      await input.press("Tab");
      assert.equal(await input.inputValue(), "/stage ");
      assert.equal(await slashMenu.count(), 0);

      // Bare "/stage" without prompt shows validation toast and preserves draft
      await input.fill("/stage");
      await input.press("Escape"); // dismiss popup
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.toasts.some((m) => m.includes("新会话提示词")));
      assert.equal(await input.inputValue(), "/stage", "invalid /stage must preserve draft");

      // Valid "/stage <prompt>" even while CLI is running launches Stage immediately (never enqueued or sent to PTY)
      await page.evaluate(() => window.__setStoreState((s) => { s.running["agy-root"] = true; }));
      await input.fill("/stage 复核当前接口设计");
      const prevTermCount = await page.evaluate(() => window.__stageEvents.terminalInputs.length);
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.startedStages.length === 1);
      assert.deepEqual(await page.evaluate(() => window.__stageEvents.startedStages[0]), {
        sourceThreadId: "agy-root",
        prompt: "复核当前接口设计",
      });
      assert.equal(await page.evaluate(() => window.__stageEvents.terminalInputs.length), prevTermCount, "/stage must not be sent to PTY");
      assert.equal(await input.inputValue(), "");
      await page.evaluate(() => {
        window.__setStoreState((s) => { s.running["agy-root"] = false; });
        window.__emitEvent("terminal:agy-state", { threadId: "agy-root", sessionId: "tab-agy-1", state: "idle" });
      });

      // Prefix prompt + /stage sends prefix to terminal AND launches Stage
      await input.fill("先继续跑测试\n/stage 写代码审查报告");
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.startedStages.length === 2);
      assert.equal(await page.evaluate(() => window.__stageEvents.terminalInputs.at(-1)?.payload), "先继续跑测试");
      assert.deepEqual(await page.evaluate(() => window.__stageEvents.startedStages[1]), {
        sourceThreadId: "agy-root",
        prompt: "写代码审查报告",
      });

      // Pure "/stage <prompt>" still works even when PTY is exited (offline), while "仅填入" stays disabled
      await page.evaluate(() => window.__setTerminalTabStatus("exited"));
      await input.fill("/stage 离线复核历史轮次");
      assert.equal(await page.locator(".terminal-composer-fill").isDisabled(), true, "fill button stays disabled offline");
      assert.equal(await page.locator(".composer-btn.send").isDisabled(), false, "pure /stage stays enabled offline");
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.startedStages.length === 3);
      assert.deepEqual(await page.evaluate(() => window.__stageEvents.startedStages[2]), {
        sourceThreadId: "agy-root",
        prompt: "离线复核历史轮次",
      });

      // Regression: when startStageThread navigates to the new Stage thread and unmounts TerminalComposer
      // BEFORE onStageSubmit resolves, the submitted /stage draft must be cleared so returning to the CLI
      // thread via StageRail shows a clean empty input box instead of restoring the submitted command.
      await page.evaluate(() => { window.__unmountOnStageStart = true; });
      await input.fill("/stage 切换后不残留草稿");
      await input.press("Enter");
      await page.waitForFunction(() => window.__stageEvents.startedStages.length === 4);
      await page.locator("textarea.terminal-composer-input").waitFor({ state: "detached" });
      await page.evaluate(() => window.__setTerminalMounted(true));
      const remountedInput = page.locator("textarea.terminal-composer-input");
      await remountedInput.waitFor();
      assert.equal(await remountedInput.inputValue(), "", "returning to CLI thread after /stage unmount must not restore submitted /stage draft");

      // Switch across all 3 themes with zero runtime errors
      for (const theme of ["ink-light", "rainbow", "ink-dark"]) {
        await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
      }

      assert.deepEqual(pageErrors, [], `zero runtime errors in ${dev ? "dev" : "prod"} TerminalSessionView+StageRail`);
      await page.close();
    }
  } finally {
    await browser.close();
  }
});

test("Sidebar terminal descendant count warns on cascade delete and store deleteThread closes deleted active descendants", async () => {
  const sidebarSrc = readFileSync(new URL("../src/components/Sidebar.tsx", import.meta.url), "utf8");
  const removeSlice = sidebarSrc.slice(
    sidebarSrc.indexOf("  const descendantCount ="),
    sidebarSrc.indexOf("  const [deletingGroup,"),
  );
  const confirmCalls = [];
  const deletedIds = [];
  const sidebarThreads = [
    { id: "agy-root", title: "反重力指挥主会话", terminalThread: true },
    { id: "stage-1", title: "复核重构方案", parentThreadId: "agy-root" },
    { id: "gpt-child", title: "[指挥·GPT-5.4] 实现后端接口", parentThreadId: "agy-root" },
  ];
  const remove = new Function("deps", `
    const { state, threadOf, confirm, deleteThread } = deps;
    ${transformSync(removeSlice, { loader: "ts" }).code}
    return { descendantCount, remove };
  `)({
    state: { threads: sidebarThreads },
    threadOf: (id) => sidebarThreads.find((t) => t.id === id),
    confirm: async (msg, opts) => {
      confirmCalls.push({ msg, opts });
      return true;
    },
    deleteThread: async (id) => {
      deletedIds.push(id);
    },
  });

  assert.equal(remove.descendantCount("agy-root"), 2);
  await remove.remove("agy-root", "反重力指挥主会话");
  assert.equal(confirmCalls.length, 1);
  assert.equal(confirmCalls[0].opts.title, "删除终端会话");
  assert.match(confirmCalls[0].msg, /该任务下的 2 个阶段会话也会一起删除/);
  assert.deepEqual(deletedIds, ["agy-root"]);

  // Verify store.ts deleteThread cascade-closes active descendant and cleans up terminal groups/snapshots
  const storeSrc = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8");
  const deleteSlice = storeSrc.slice(
    storeSrc.indexOf("export async function deleteThread("),
    storeSrc.indexOf("/** 批量删除会话"),
  );
  const closedGroups = [];
  const snapshots = new Map([
    ["agy-root", {}],
    ["stage-1", {}],
    ["term-nested", {}],
    ["unrelated", {}],
  ]);
  let closedCurrent = 0;
  const mockState = {
    currentId: "stage-1",
    threads: [
      { id: "agy-root", terminalThread: true },
      { id: "stage-1", parentThreadId: "agy-root" },
      { id: "term-nested", parentThreadId: "stage-1", terminalThread: true },
      { id: "unrelated" },
    ],
  };
  const deleteThreadFn = new Function("deps", `
    const { state, api, closeTerminalGroup, threadSnapshots, closeThread, refreshThreads } = deps;
    ${transformSync(deleteSlice.replace("export ", ""), { loader: "ts" }).code}
    return deleteThread;
  `)({
    state: mockState,
    api: { deleteThread: async () => {} },
    closeTerminalGroup: async (group) => { closedGroups.push(group); },
    threadSnapshots: snapshots,
    closeThread: () => {
      closedCurrent += 1;
      mockState.currentId = null;
    },
    refreshThreads: async () => {
      mockState.threads = mockState.threads.filter((t) => t.id === "unrelated");
    },
  });

  await deleteThreadFn("agy-root");
  assert.deepEqual(closedGroups.sort(), ["thread:agy-root", "thread:stage-1", "thread:term-nested"]);
  assert.deepEqual([...snapshots.keys()], ["unrelated"]);
  assert.equal(closedCurrent, 1, "active descendant thread must be closed when ancestor is deleted");
  assert.equal(mockState.currentId, null);
});
