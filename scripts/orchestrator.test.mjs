import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build } from "esbuild";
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
    "@tauri-apps/api/core": `export const invoke = (cmd, args) => window.__mockInvoke(cmd, args ?? {});`,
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
});
