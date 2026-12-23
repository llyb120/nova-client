import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { transform } from "@solidjs/compiler";
import { build, transformSync } from "esbuild";
import { chromium } from "playwright-core";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));

/** 将 src/orchestrator.ts（剥离 Tauri 运行时依赖）编译为可在 Node 直接导入的 ESM 模块。 */
async function loadOrchestratorModule(cacheTag = "default") {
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
  const encoded = Buffer.from(`// ${cacheTag}\n${outputFiles[0].text}`, "utf8").toString("base64");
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

test("createBuiltInDelegateTemplates keeps existing presets and supports main-model implementation", () => {
  const { createBuiltInDelegateTemplates } = orchMod;
  const templates = createBuiltInDelegateTemplates([
    { value: "local-codex/gpt-5.4", name: "本地 Codex / GPT-5.4" },
    { value: "anthropic/claude-sonnet-4", name: "Claude Sonnet 4" },
  ]);

  assert.equal(templates.length, 4);
  assert.deepEqual(
    templates.map((t) => t.name),
    ["仅规划提示词 → 交给目标", "规划方案 → 交给目标实现 → 验收", "自由指挥", "规划器 → 主模型实现 → 验证器"],
  );

  const promptOnly = templates[0].build();
  assert.equal(promptOnly.targets.length, 1);
  assert.equal(promptOnly.targets[0].mode, "model");
  assert.equal(promptOnly.targets[0].runner, "lyra");
  assert.equal(promptOnly.targets[0].model, "local-codex/gpt-5.4");
  assert.equal(promptOnly.targets[0].reuseSession, true);
  assert.equal(
    promptOnly.targets[0].roleNote,
    "接收主模型整理好的提示词后自主规划并完成执行，返回明确结果与改动摘要。",
  );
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
  assert.equal(
    planImpl.targets[0].roleNote,
    "严格按主模型给出的方案与步骤落地编码实现，不要擅自另起炉灶或重新规划。",
  );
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
  assert.equal(
    free.targets[0].roleNote,
    "按当前会话的指令完成工作并返回清晰摘要，支持多轮续聊继续完善。",
  );
  assert.equal(free.stages.length, 0);
});

test("advisor picks keep implementation local and restore either optional role", () => {
  const { advisorSlots, advisorStages, shareAdvisorSession, createBuiltInDelegateTemplates } = orchMod;
  const model = "local-codex/gpt-5.4";
  const { targets, stages } = createBuiltInDelegateTemplates([{ value: model, name: "GPT 5.4" }])
    .find((t) => t.id === "advisors").build();
  assert.deepEqual(targets.map((t) => t.advisorRole), ["planner", "verifier"]);
  assert.ok(targets.every((t) => t.model === model && t.reuseSession && t.autoConfirm));
  assert.deepEqual(stages.map((s) => [s.owner, s.targetAlias]), [
    ["target", "planner"], ["self", ""], ["target", "verifier"],
  ]);
  assert.equal(shareAdvisorSession(targets), true);
  targets[1].model += "/variant/high";
  assert.equal(shareAdvisorSession(targets), true);
  targets[1].model = "another/gpt-5.4";
  assert.equal(shareAdvisorSession(targets), false);
  const [planner, verifier] = targets;
  assert.deepEqual(advisorStages([planner]).map((s) => s.owner), ["target", "self", "self"]);
  assert.deepEqual(advisorStages([verifier]).map((s) => s.owner), ["self", "self", "target"]);
  const reopened = advisorSlots([verifier]);
  assert.equal(reopened[0].model, "");
  assert.deepEqual(reopened[1], verifier);
  assert.equal(shareAdvisorSession(reopened), false);
});

test("terminal advisors share by CLI, model and account, including the CLI default model", () => {
  const { advisorSlots, advisorStages, shareAdvisorSession, terminalAdvisorPick } = orchMod;
  const menu = { id: "c", name: "My CLI", mode: "codex", codexAccountId: "A", command: "ignored" };
  assert.equal(terminalAdvisorPick({ ...menu, mode: "command" }), undefined);
  assert.equal(terminalAdvisorPick({ ...menu, mode: undefined }), undefined);
  const targets = advisorSlots([]).map((t, i) => ({ ...t, ...terminalAdvisorPick({ ...menu, id: "c" + i }) }));
  assert.equal(targets[0].command, undefined);
  assert.equal(shareAdvisorSession(targets), true);
  assert.deepEqual(advisorStages(targets).map(s => s.owner), ["target", "self", "target"]);
  for (const change of [{ model: "other" }, { codexAccountId: "B" }, { mode: "devin" }]) {
    Object.assign(targets[1], terminalAdvisorPick({ ...menu, ...change }));
    assert.equal(shareAdvisorSession(targets), false);
  }
});

test("ACP advisors only fold native strength suffixes confirmed by the picker", () => {
  const { advisorSlots, shareAdvisorSession } = orchMod;
  const targets = advisorSlots([], "strong").map((t) => ({ ...t, runner: "antigravity_acp" }));
  targets[0].model = "strong-high";
  assert.equal(shareAdvisorSession(targets), false);
  targets[0].reasoningEffort = "high";
  assert.equal(shareAdvisorSession(targets), true);
  targets[1].model = "strong:xhigh";
  assert.equal(shareAdvisorSession(targets), true);
  targets[1].agyAccountId = "account-2";
  assert.equal(shareAdvisorSession(targets), false);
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
  let backendConfig = null;
  globalThis.__unitInvoke = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "delegate_build_brief") {
      if (backendConfig?.enabled) {
        if (args.lastSentRevision === backendConfig.revision) return null;
        return {
          revision: backendConfig.revision,
          enabled: true,
          brief: `  [指挥配置 rev=${backendConfig.revision}] 目标 gpt @ ${args.threadId}  `,
        };
      }
      if (args.lastSentRevision != null && args.lastSentRevision > 0) {
        return {
          revision: 0,
          enabled: false,
          brief: "[会话内指挥模式已关闭] 停止跨会话委派",
        };
      }
      return null;
    }
    if (cmd === "delegate_clear_session_config") {
      backendConfig = null;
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

    // Disabled or missing config returns null without IPC call when never briefed
    backendConfig = { threadId: "th-1", enabled: false, targets: [target], stages: [], revision: 1, updatedAt: 100 };
    applyDelegateSnapshot({
      sessions: { "th-1": backendConfig },
      presets: [],
      activities: [],
    });
    assert.equal(await buildBriefIfPending("th-1"), null);
    assert.equal(await buildBriefIfPending("th-missing"), null);
    assert.equal(calls.length, 0);

    // Enabled config at revision 1 fetches brief once
    backendConfig = { threadId: "th-1", enabled: true, targets: [target], stages: [], revision: 1, updatedAt: 200 };
    applyDelegateSnapshot({
      sessions: { "th-1": backendConfig },
      presets: [],
      activities: [],
    });
    const first = await buildBriefIfPending("th-1");
    assert.equal(first, "[指挥配置 rev=1] 目标 gpt @ th-1");
    assert.equal(calls.length, 1);
    assert.equal(calls[0].args.lastSentRevision, null);
    assert.equal(getBriefSentRevision("th-1"), 1);

    // Second call with same revision 1 dedups cleanly
    assert.equal(await buildBriefIfPending("th-1"), null);
    assert.equal(calls.length, 1);

    // Rollback (e.g. failed PTY write) re-arms revision 1
    restoreBriefSentRevision("th-1", undefined);
    assert.equal(await buildBriefIfPending("th-1"), "[指挥配置 rev=1] 目标 gpt @ th-1");
    assert.equal(calls.length, 2);

    // Revision bump to 2 re-fetches updated brief with lastSentRevision=1
    backendConfig = { threadId: "th-1", enabled: true, targets: [target], stages: [], revision: 2, updatedAt: 300 };
    applyDelegateSnapshot({
      sessions: { "th-1": backendConfig },
      presets: [],
      activities: [],
    });
    assert.equal(await buildBriefIfPending("th-1"), "[指挥配置 rev=2] 目标 gpt @ th-1");
    assert.equal(calls.length, 3);
    assert.equal(calls[2].args.lastSentRevision, 1);
    assert.equal(getBriefSentRevision("th-1"), 2);

    // Clear removes session config, emits one-shot revocation notice on next prompt, then stops
    await clearSessionDelegateConfig("th-1");
    assert.equal(getBriefSentRevision("th-1"), undefined);
    assert.equal(await buildBriefIfPending("th-1"), "[会话内指挥模式已关闭] 停止跨会话委派");
    assert.equal(getBriefSentRevision("th-1"), undefined);
    assert.equal(await buildBriefIfPending("th-1"), null);
  } finally {
    delete globalThis.__unitInvoke;
    resetBriefSentRevision();
  }
});

test("inheritSessionDelegateDraft copies enabled planner/verifier config and clears stale drafts", () => {
  const {
    applyDelegateSnapshot,
    delegateState,
    getNewSessionDelegateDraft,
    inheritSessionDelegateDraft,
    setSessionDelegateConfig,
  } = orchMod;
  const planner = {
    id: "planner",
    alias: "planner",
    name: "规划器",
    mode: "model",
    runner: "lyra",
    model: "local-codex/gpt-5.4",
    reasoningEffort: "high",
    agyAccountId: "",
    targetThreadId: "",
    roleNote: "plan",
    reuseSession: true,
    autoConfirm: false,
    advisorRole: "planner",
  };
  const verifier = { ...planner, id: "verifier", alias: "verifier", name: "验证器", model: "anthropic/claude-sonnet-4", roleNote: "verify", advisorRole: "verifier" };
  const stages = [
    { id: "s1", name: "规划", owner: "target", targetAlias: "planner", note: "" },
    { id: "s2", name: "实现与测试", owner: "self", targetAlias: "", note: "" },
    { id: "s3", name: "验证", owner: "target", targetAlias: "verifier", note: "" },
  ];
  applyDelegateSnapshot({
    sessions: {
      "th-advisors": {
        threadId: "th-advisors",
        enabled: true,
        targets: [planner, verifier],
        stages,
        revision: 1,
        updatedAt: 1,
      },
    },
    presets: [],
    activities: [],
  });

  inheritSessionDelegateDraft("th-advisors");
  const draft = getNewSessionDelegateDraft();
  assert.equal(draft.enabled, true);
  assert.deepEqual(draft.targets, [planner, verifier]);
  assert.deepEqual(draft.stages, stages);
  // Editing the draft must not mutate the source conversation config.
  draft.targets[0].model = "changed/model";
  draft.stages[0].name = "changed";
  assert.equal(delegateState.sessions["th-advisors"].targets[0].model, "local-codex/gpt-5.4");
  assert.equal(delegateState.sessions["th-advisors"].stages[0].name, "规划");

  // A conversation with planner mode disabled clears the stale draft.
  inheritSessionDelegateDraft("th-none");
  assert.equal(getNewSessionDelegateDraft(), null);
  delegateState.sessions["th-off"] = { ...delegateState.sessions["th-advisors"], threadId: "th-off", enabled: false };
  inheritSessionDelegateDraft("th-off");
  assert.equal(getNewSessionDelegateDraft(), null);
});

test("inheritSessionDelegateDraft waits for a late-arriving snapshot without overwriting user edits", async () => {
  const planner = {
    id: "planner", alias: "planner", name: "规划器", mode: "model", runner: "lyra",
    model: "local-codex/gpt-5.4", reasoningEffort: "high", agyAccountId: "", targetThreadId: "",
    roleNote: "plan", reuseSession: true, autoConfirm: false, advisorRole: "planner",
  };
  const lateSnapshot = () => new Promise((resolve) => setTimeout(() => resolve({
    sessions: {
      "th-src": { threadId: "th-src", enabled: true, targets: [planner], stages: [], revision: 1, updatedAt: 1 },
    },
    presets: [],
    activities: [],
  }), 20));
  try {
    const fresh = await loadOrchestratorModule(`inherit-late-${Date.now()}`);
    globalThis.__unitInvoke = async (cmd) => {
      if (cmd !== "delegate_snapshot") throw new Error(`unexpected cmd: ${cmd}`);
      return lateSnapshot();
    };
    assert.equal(fresh.delegateState.loaded, false);
    fresh.inheritSessionDelegateDraft("th-src");
    assert.equal(fresh.getNewSessionDelegateDraft(), null);
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(fresh.delegateState.loaded, true);
    assert.deepEqual(fresh.getNewSessionDelegateDraft()?.targets.map((t) => t.model), ["local-codex/gpt-5.4"]);

    // If the user already edited the draft while the snapshot was in flight, the late result must not overwrite it.
    const fresh2 = await loadOrchestratorModule(`inherit-late-edit-${Date.now()}`);
    fresh2.inheritSessionDelegateDraft("th-src");
    fresh2.setNewSessionDelegateDraft({ enabled: true, targets: [{ ...planner, model: "user/edited" }], stages: [] });
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(fresh2.getNewSessionDelegateDraft()?.targets.map((t) => t.model), ["user/edited"]);

    // Concurrent first loads (HomeView / SessionDelegateBar / inherit) share one in-flight snapshot:
    // two independent requests with different latencies would let the stale one resolve first and
    // write null after the newer one already populated sessions.
    const fresh3 = await loadOrchestratorModule(`inherit-late-race-${Date.now()}`);
    let calls = 0;
    globalThis.__unitInvoke = async (cmd) => {
      if (cmd !== "delegate_snapshot") throw new Error(`unexpected cmd: ${cmd}`);
      calls += 1;
      // First request resolves later than the second would have; with coalescing there is only one.
      return new Promise((resolve) => setTimeout(() => resolve({
        sessions: { "th-src": { threadId: "th-src", enabled: true, targets: [planner], stages: [], revision: 1, updatedAt: 1 } },
        presets: [], activities: [],
      }), 20));
    };
    fresh3.inheritSessionDelegateDraft("th-src");
    void fresh3.ensureDelegateSnapshot();
    void fresh3.ensureDelegateSnapshot();
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(calls, 1, "concurrent first loads must share a single snapshot request");
    assert.deepEqual(fresh3.getNewSessionDelegateDraft()?.targets.map((t) => t.model), ["local-codex/gpt-5.4"]);
  } finally {
    delete globalThis.__unitInvoke;
  }
});

test("snapshotSeq race: stale refreshDelegateSnapshot cannot overwrite newer setSessionDelegateConfig revision", async () => {
  const {
    delegateState,
    refreshDelegateSnapshot,
    setSessionDelegateConfig,
    clearSessionDelegateConfig,
    resetBriefSentRevision,
  } = orchMod;

  resetBriefSentRevision();
  let releaseStaleSnapshot;
  const staleSnapshotPromise = new Promise((resolve) => {
    releaseStaleSnapshot = resolve;
  });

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

  globalThis.__unitInvoke = async (cmd, args) => {
    if (cmd === "delegate_snapshot") {
      return staleSnapshotPromise;
    }
    if (cmd === "delegate_set_session_config") {
      return {
        ...args.config,
        revision: 2,
        updatedAt: 2000,
      };
    }
    if (cmd === "delegate_clear_session_config") {
      return undefined;
    }
    throw new Error(`unexpected cmd: ${cmd}`);
  };

  try {
    // 1. Start a slow refreshDelegateSnapshot() that will resolve with stale revision 1.
    const inFlightRefresh = refreshDelegateSnapshot();

    // 2. Meanwhile user saves updated config (revision 2).
    const saved = await setSessionDelegateConfig({
      threadId: "th-race",
      enabled: true,
      targets: [target],
      stages: [
        { id: "s1", name: "调研并规划方案", owner: "self", targetAlias: "", note: "" },
        { id: "s2", name: "按方案编码实现", owner: "target", targetAlias: "gpt", note: "" },
      ],
    });
    assert.equal(saved.revision, 2);
    assert.equal(delegateState.sessions["th-race"]?.revision, 2);

    // 3. Now the stale snapshot (revision 1) resolves -> MUST NOT overwrite revision 2!
    releaseStaleSnapshot({
      sessions: {
        "th-race": {
          threadId: "th-race",
          enabled: true,
          targets: [target],
          stages: [{ id: "old", name: "按提示词执行", owner: "target", targetAlias: "gpt", note: "" }],
          revision: 1,
          updatedAt: 1000,
        },
      },
      presets: [],
      activities: [],
    });
    await inFlightRefresh;

    assert.equal(delegateState.sessions["th-race"]?.revision, 2);
    assert.equal(delegateState.sessions["th-race"]?.stages[0]?.owner, "self");

    // 4. Clean up
    await clearSessionDelegateConfig("th-race");
    assert.equal(delegateState.sessions["th-race"], undefined);
  } finally {
    delete globalThis.__unitInvoke;
    resetBriefSentRevision();
  }
});

test("prepareTerminalPromptWithDelegateBrief covers unloaded store, dedup, revision update, /plan preservation, revocation, rollback, and snapshot pruning", async () => {
  // Load a fresh isolated orchestrator instance so delegateState.loaded starts false!
  const freshMod = await loadOrchestratorModule(`unloaded-${Date.now()}`);
  const {
    applyDelegateSnapshot,
    clearSessionDelegateConfig,
    delegateState,
    getBriefSentRevision,
    prepareTerminalPromptWithDelegateBrief,
    resetBriefSentRevision,
    restoreBriefSentRevision,
  } = freshMod;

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

  const calls = [];
  let backendCfg = {
    threadId: "th-prep",
    enabled: true,
    targets: [target],
    stages: [{ id: "s1", name: "调研并规划方案", owner: "self", targetAlias: "", note: "" }],
    revision: 1,
    updatedAt: 100,
  };

  globalThis.__unitInvoke = async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "delegate_build_brief") {
      if (backendCfg && backendCfg.threadId === args.threadId && backendCfg.enabled) {
        if (args.lastSentRevision === backendCfg.revision) return null;
        const isUpdate = args.lastSentRevision != null || backendCfg.revision > 1;
        return {
          revision: backendCfg.revision,
          enabled: true,
          brief: isUpdate
            ? `[会话内指挥配置已更新 · 第 ${backendCfg.revision} 版]`
            : `[会话内指挥协作者 · 第 ${backendCfg.revision} 版]`,
        };
      }
      if (args.lastSentRevision != null && args.lastSentRevision > 0) {
        return {
          revision: 0,
          enabled: false,
          brief: "[会话内指挥模式已关闭] 停止跨会话委派",
        };
      }
      return null;
    }
    if (cmd === "delegate_clear_session_config") {
      backendCfg = null;
      return undefined;
    }
    throw new Error(`unexpected cmd: ${cmd}`);
  };

  try {
    // 1. Even when !delegateState.loaded, calls backend directly and injects initial brief!
    assert.equal(delegateState.loaded, false);
    const unloaded = await prepareTerminalPromptWithDelegateBrief("th-prep", "实现新功能");
    assert.equal(unloaded.injected, true);
    assert.equal(unloaded.payload, "[会话内指挥协作者 · 第 1 版]\n\n实现新功能");
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].args, { threadId: "th-prep", lastSentRevision: null });
    assert.equal(getBriefSentRevision("th-prep"), 1);

    // Rollback on send failure restores previous state (undefined)
    unloaded.rollback();
    assert.equal(getBriefSentRevision("th-prep"), undefined);

    // Now load snapshot into store
    applyDelegateSnapshot({
      sessions: { "th-prep": backendCfg },
      presets: [],
      activities: [],
    });
    assert.equal(delegateState.loaded, true);

    // 2. Initial brief on loaded store + dedup on same revision
    const first = await prepareTerminalPromptWithDelegateBrief("th-prep", "实现登录");
    assert.equal(first.injected, true);
    assert.equal(first.payload, "[会话内指挥协作者 · 第 1 版]\n\n实现登录");
    first.commit();
    assert.equal(getBriefSentRevision("th-prep"), 1);

    const dedup = await prepareTerminalPromptWithDelegateBrief("th-prep", "第二轮追问");
    assert.equal(dedup.injected, false);
    assert.equal(dedup.payload, "第二轮追问");
    assert.equal(calls.length, 2);

    // 3. Revision bump to 2 + slash command `/plan ...` keeps `/plan ` at index 0!
    backendCfg = { ...backendCfg, revision: 2, updatedAt: 200 };
    applyDelegateSnapshot({
      sessions: { "th-prep": backendCfg },
      presets: [],
      activities: [],
    });

    // Bare UI slash commands must skip brief injection completely
    const uiSlash = await prepareTerminalPromptWithDelegateBrief("th-prep", "/clear");
    assert.equal(uiSlash.injected, false);
    assert.equal(uiSlash.payload, "/clear");
    assert.equal(calls.length, 2);

    const planPrompt = await prepareTerminalPromptWithDelegateBrief("th-prep", "/plan 做一个功能");
    assert.equal(planPrompt.injected, true);
    assert.ok(planPrompt.payload.startsWith("/plan 做一个功能"), "leading /plan must stay at index 0");
    assert.equal(planPrompt.payload, "/plan 做一个功能\n\n[会话内指挥配置已更新 · 第 2 版]");
    assert.deepEqual(calls[2].args, { threadId: "th-prep", lastSentRevision: 1 });
    assert.equal(getBriefSentRevision("th-prep"), 2);

    // 4. Disable config -> one-shot revocation notice (and rollback re-arms it if write fails!)
    backendCfg = { ...backendCfg, enabled: false, revision: 3, updatedAt: 300 };
    applyDelegateSnapshot({
      sessions: { "th-prep": backendCfg },
      presets: [],
      activities: [],
    });
    assert.equal(getBriefSentRevision("th-prep"), 2, "must preserve lastSentRevision until revocation sends");

    const revAttempt = await prepareTerminalPromptWithDelegateBrief("th-prep", "自己继续改代码");
    assert.equal(revAttempt.injected, true);
    assert.equal(revAttempt.payload, "[会话内指挥模式已关闭] 停止跨会话委派\n\n自己继续改代码");
    assert.equal(getBriefSentRevision("th-prep"), undefined);

    // Simulate PTY write failure -> rollback re-arms revocation!
    revAttempt.rollback();
    assert.equal(getBriefSentRevision("th-prep"), 2);

    const revRetry = await prepareTerminalPromptWithDelegateBrief("th-prep", "自己继续改代码");
    assert.equal(revRetry.injected, true);
    assert.equal(revRetry.payload, "[会话内指挥模式已关闭] 停止跨会话委派\n\n自己继续改代码");
    revRetry.commit();
    assert.equal(getBriefSentRevision("th-prep"), undefined);

    // Subsequent prompt after revocation sends zero IPC and returns raw payload
    const countAfterRev = calls.length;
    const afterRev = await prepareTerminalPromptWithDelegateBrief("th-prep", "下一条普通消息");
    assert.equal(afterRev.injected, false);
    assert.equal(afterRev.payload, "下一条普通消息");
    assert.equal(calls.length, countAfterRev);

    // 5. Clear + recreate at revision 1 before sending a prompt still delivers updated brief
    backendCfg = { ...backendCfg, enabled: true, revision: 1, updatedAt: 400 };
    applyDelegateSnapshot({ sessions: { "th-prep": backendCfg }, presets: [], activities: [] });
    const reEnabled = await prepareTerminalPromptWithDelegateBrief("th-prep", "重新启用");
    assert.equal(reEnabled.injected, true);
    assert.equal(getBriefSentRevision("th-prep"), 1);

    await clearSessionDelegateConfig("th-prep");
    backendCfg = {
      threadId: "th-prep",
      enabled: true,
      targets: [target],
      stages: [],
      revision: 1,
      updatedAt: 500,
    };
    applyDelegateSnapshot({ sessions: { "th-prep": backendCfg }, presets: [], activities: [] });
    const recreated = await prepareTerminalPromptWithDelegateBrief("th-prep", "重建 rev1");
    assert.equal(recreated.injected, true);
    assert.match(recreated.payload, /\[会话内指挥配置已更新 · 第 1 版\]/);

    // 6. Stale lastSentRevision pruning: orphaned thread & revision regression
    restoreBriefSentRevision("th-orphan", 4);
    backendCfg = { ...backendCfg, revision: 3 };
    restoreBriefSentRevision("th-prep", 5);
    applyDelegateSnapshot({ sessions: { "th-prep": backendCfg }, presets: [], activities: [] });
    assert.equal(getBriefSentRevision("th-orphan"), undefined, "orphaned thread must be pruned");
    assert.equal(getBriefSentRevision("th-prep"), undefined, "regressed revision must be cleared");
  } finally {
    delete globalThis.__unitInvoke;
    resetBriefSentRevision();
  }
});

test("prepareTerminalPromptWithDelegateBrief guards concurrent/interleaved commit & rollback with per-thread epoch and supports enabled empty targets", async () => {
  const mod = await loadOrchestratorModule(`epoch-cas-${Date.now()}`);
  const {
    applyDelegateSnapshot,
    getBriefSentRevision,
    prepareTerminalPromptWithDelegateBrief,
    resetBriefSentRevision,
  } = mod;

  let cfg = {
    threadId: "th-cas",
    enabled: true,
    targets: [],
    stages: [{ id: "s1", name: "调研并规划方案", owner: "self", targetAlias: "", note: "" }],
    revision: 1,
    updatedAt: 100,
  };
  let deferredCalls = [];

  globalThis.__unitInvoke = async (cmd, args) => {
    if (cmd !== "delegate_build_brief") throw new Error(`unexpected cmd: ${cmd}`);
    if (deferredCalls.length > 0) {
      const gate = deferredCalls.shift();
      return gate(args);
    }
    if (cfg.enabled) {
      if (args.lastSentRevision === cfg.revision) return null;
      return {
        revision: cfg.revision,
        enabled: true,
        brief: `[指挥配置 rev=${cfg.revision}]`,
      };
    }
    if (args.lastSentRevision != null && args.lastSentRevision > 0) {
      return {
        revision: 0,
        enabled: false,
        brief: "[会话内指挥模式已关闭]",
      };
    }
    return null;
  };

  try {
    // 1. enabled: true with targets: [] must still inject brief (contract #109 parity)
    applyDelegateSnapshot({ sessions: { "th-cas": cfg }, presets: [], activities: [] });
    const emptyTargetsRes = await prepareTerminalPromptWithDelegateBrief("th-cas", "先规划方案");
    assert.equal(emptyTargetsRes.injected, true);
    assert.equal(emptyTargetsRes.payload, "[指挥配置 rev=1]\n\n先规划方案");
    assert.equal(getBriefSentRevision("th-cas"), 1);

    // 2. Race (a): resetBriefSentRevision (e.g. /clear or tab restart) during in-flight send -> commit() must NOT resurrect stale rev 1!
    resetBriefSentRevision("th-cas");
    assert.equal(getBriefSentRevision("th-cas"), undefined);
    emptyTargetsRes.commit();
    assert.equal(getBriefSentRevision("th-cas"), undefined, "commit after reset must not resurrect stale revision");
    emptyTargetsRes.rollback();
    assert.equal(getBriefSentRevision("th-cas"), undefined, "rollback after reset must be a no-op");

    // 3. Race (b1): Send 1 prepares rev 1, Send 2 prepares rev 2 -> Send 1 rollback must NOT clobber rev 2!
    const send1 = await prepareTerminalPromptWithDelegateBrief("th-cas", "first");
    assert.equal(send1.injected, true);
    assert.equal(getBriefSentRevision("th-cas"), 1);

    cfg = { ...cfg, revision: 2, updatedAt: 200 };
    applyDelegateSnapshot({ sessions: { "th-cas": cfg }, presets: [], activities: [] });
    const send2 = await prepareTerminalPromptWithDelegateBrief("th-cas", "second");
    assert.equal(send2.injected, true);
    assert.equal(getBriefSentRevision("th-cas"), 2);

    send1.rollback();
    assert.equal(getBriefSentRevision("th-cas"), 2, "stale Send 1 rollback must not clobber Send 2 rev 2");
    send2.commit();
    assert.equal(getBriefSentRevision("th-cas"), 2);

    // 4. Race (b2): Send 1 prepares revocation, config re-enables at rev 3 & Send 2 commits rev 3 -> Send 1 commit/rollback must NOT wipe rev 3!
    cfg = { ...cfg, enabled: false, revision: 2, updatedAt: 250 };
    applyDelegateSnapshot({ sessions: { "th-cas": cfg }, presets: [], activities: [] });
    const revSend = await prepareTerminalPromptWithDelegateBrief("th-cas", "revoking");
    assert.equal(revSend.injected, true);
    assert.equal(getBriefSentRevision("th-cas"), undefined);

    cfg = { ...cfg, enabled: true, revision: 3, updatedAt: 300 };
    applyDelegateSnapshot({ sessions: { "th-cas": cfg }, presets: [], activities: [] });
    const reEnableSend = await prepareTerminalPromptWithDelegateBrief("th-cas", "re-enabled");
    assert.equal(reEnableSend.injected, true);
    assert.equal(getBriefSentRevision("th-cas"), 3);

    revSend.commit();
    assert.equal(getBriefSentRevision("th-cas"), 3, "stale revocation commit must not wipe newer rev 3");
    revSend.rollback();
    assert.equal(getBriefSentRevision("th-cas"), 3, "stale revocation rollback must not clobber newer rev 3");
    reEnableSend.commit();

    // 5. Race (c): two concurrent prepare calls awaiting delegateBuildBrief -> only first injects, second dedups; rollback of first cleanly re-arms!
    resetBriefSentRevision("th-cas");
    let releaseFirst;
    let releaseSecond;
    deferredCalls = [
      () => new Promise((resolve) => { releaseFirst = resolve; }),
      () => new Promise((resolve) => { releaseSecond = resolve; }),
    ];
    const p1 = prepareTerminalPromptWithDelegateBrief("th-cas", "concurrent-1");
    const p2 = prepareTerminalPromptWithDelegateBrief("th-cas", "concurrent-2");
    await Promise.resolve();

    releaseFirst({ revision: 3, enabled: true, brief: "[指挥配置 rev=3]" });
    const r1 = await p1;
    releaseSecond({ revision: 3, enabled: true, brief: "[指挥配置 rev=3]" });
    const r2 = await p2;

    assert.equal(r1.injected, true);
    assert.equal(r2.injected, false, "second concurrent call must deduplicate once first committed rev 3");
    assert.equal(r2.payload, "concurrent-2");
    assert.equal(getBriefSentRevision("th-cas"), 3);

    // First fails and rolls back -> cleanly restores undefined so next prompt re-injects rev 3!
    r1.rollback();
    assert.equal(getBriefSentRevision("th-cas"), undefined);
    const retry = await prepareTerminalPromptWithDelegateBrief("th-cas", "retry-after-rollback");
    assert.equal(retry.injected, true);
    assert.equal(getBriefSentRevision("th-cas"), 3);
    retry.commit();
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
        terminalMenuItems: [
          { id: "c", name: "Codex CLI", mode: "codex", codexAccountId: "test-account", model: "gpt-5.4" },
          { id: "a", name: "反重力 CLI", mode: "antigravity", agyAccountId: "acc-1" },
          { id: "a-ask", name: "逐条审批", mode: "antigravity", agyAccountId: "acc-1", bypassPermissions: false },
          { id: "d", name: "Devin CLI", mode: "devin" },
          { id: "s", name: "PowerShell", mode: "command" },
        ],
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

      // 2. Apply built-in preset "仅规划提示词 → 交给目标" -> preserves chosen target model & updates roleNote
      //    Verify switching target model (e.g. Claude Sonnet 4) is preserved across built-in template switches!
      await page.locator(".sdb-model-picker-wrap .pill").click();
      await page.locator(".sel-group-row", { hasText: "Claude Sonnet 4" }).click();
      await page.locator(".sel-item", { hasText: "Anthropic / Claude Sonnet 4" }).click();
      assert.match(await page.locator(".sdb-model-picker-wrap .pill").innerText(), /Anthropic \/ Claude Sonnet 4/);

      await page.getByRole("button", { name: "仅规划提示词 → 交给目标" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 3);
      assert.equal(await page.locator(".sdb-stage-name").first().inputValue(), "梳理提示词");
      assert.match(
        await page.locator(".sdb-model-picker-wrap .pill").innerText(),
        /Anthropic \/ Claude Sonnet 4/,
        "switching built-in template must preserve user's chosen model",
      );
      assert.equal(
        await page.locator(".sdb-role-input").inputValue(),
        "接收主模型整理好的提示词后自主规划并完成执行，返回明确结果与改动摘要。",
      );

      // Toggling a planning stage (stage 2 note mentions 规划) to "self" neutralizes "自主规划" in roleNote!
      const secondOwnerBtn = page.locator(".sdb-stage-row").nth(1).locator(".sdb-owner-pill");
      assert.equal(await secondOwnerBtn.innerText(), "交给目标执行");
      await secondOwnerBtn.click();
      assert.equal(await secondOwnerBtn.innerText(), "主模型亲自负责");
      assert.equal(
        await page.locator(".sdb-role-input").inputValue(),
        "严格按主模型给出的方案与要求落地执行，不要擅自重新规划。",
      );

      // Switch model back to GPT-5.4, then apply Template 2 -> preserves GPT-5.4 & updates roleNote!
      await page.locator(".sdb-model-picker-wrap .pill").click();
      await page.locator(".sel-group-row", { hasText: "GPT 5.4" }).click();
      await page.locator(".sel-item", { hasText: "本地 Codex / GPT-5.4" }).click();
      await page.getByRole("button", { name: "规划方案 → 交给目标实现 → 验收" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 3);
      assert.equal(await page.locator(".sdb-stage-name").first().inputValue(), "调研并规划方案");
      assert.match(
        await page.locator(".sdb-model-picker-wrap .pill").innerText(),
        /本地 Codex \/ GPT-5\.4/,
      );
      assert.equal(
        await page.locator(".sdb-role-input").inputValue(),
        "严格按主模型给出的方案与步骤落地编码实现，不要擅自另起炉灶或重新规划。",
      );

      // Solid 2 <For> stability regression: typing in stage name, stage note, and roleNote keeps exact DOM node focused!
      await page.evaluate(() => {
        window.__inputRefs = {
          stageName: document.querySelector(".sdb-stage-name"),
          stageNote: document.querySelector(".sdb-stage-note"),
          roleNote: document.querySelector(".sdb-role-input"),
        };
      });
      const firstStageName = page.locator(".sdb-stage-name").first();
      await firstStageName.click();
      await page.keyboard.press("End");
      await page.keyboard.type("V2");
      const stageNameFocusCheck = await page.evaluate(() => ({
        sameNode: document.querySelector(".sdb-stage-name") === window.__inputRefs.stageName,
        stillFocused: document.activeElement === window.__inputRefs.stageName,
        value: document.querySelector(".sdb-stage-name")?.value,
      }));
      assert.equal(stageNameFocusCheck.sameNode, true, "typing stage name must NOT remount input DOM");
      assert.equal(stageNameFocusCheck.stillFocused, true, "typing stage name must keep input focused");
      assert.equal(stageNameFocusCheck.value, "调研并规划方案V2");

      const firstStageNote = page.locator(".sdb-stage-note").first();
      await firstStageNote.click();
      await page.keyboard.type("!");
      const stageNoteFocusCheck = await page.evaluate(() => ({
        sameNode: document.querySelector(".sdb-stage-note") === window.__inputRefs.stageNote,
        stillFocused: document.activeElement === window.__inputRefs.stageNote,
      }));
      assert.equal(stageNoteFocusCheck.sameNode, true, "typing stage note must NOT remount input DOM");
      assert.equal(stageNoteFocusCheck.stillFocused, true, "typing stage note must keep input focused");

      const roleInput = page.locator(".sdb-role-input").first();
      await roleInput.click();
      await page.keyboard.type("。");
      const roleNoteFocusCheck = await page.evaluate(() => ({
        sameNode: document.querySelector(".sdb-role-input") === window.__inputRefs.roleNote,
        stillFocused: document.activeElement === window.__inputRefs.roleNote,
      }));
      assert.equal(roleNoteFocusCheck.sameNode, true, "typing roleNote must NOT remount input DOM");
      assert.equal(roleNoteFocusCheck.stillFocused, true, "typing roleNote must keep input focused");

      // Restore clean Template 2 values for remaining assertions
      await page.getByRole("button", { name: "规划方案 → 交给目标实现 → 验收" }).click();

      // 3. Add a 4th stage, toggle owner pill (主模型亲自负责 <-> 交给目标执行), then remove it
      await page.getByRole("button", { name: "+ 加一阶段" }).click();
      assert.equal(await page.locator(".sdb-stage-row").count(), 4);
      const fourthOwnerBtn = page.locator(".sdb-stage-row").nth(3).locator(".sdb-owner-pill");
      const beforeOwner = await fourthOwnerBtn.innerText();
      assert.ok(beforeOwner === "主模型亲自负责" || beforeOwner === "交给目标执行");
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
      await page.locator(".sdb-status-text", { hasText: "指挥: 本地 Codex / GPT-5.4" }).waitFor();
      assert.equal(await page.locator(".sdb-activities").count(), 0, ".sdb-activities 已被移除（由 StageRail 承接）");
      assert.equal(await chip.count(), 0, ".sdb-activity-chip 已被移除（由 StageRail 承接）");
      assert.equal(
        await page.getByRole("button", { name: "查看会话 →" }).count(),
        0,
        "查看会话 → 入口必须已从指挥条移除",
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

      // Completed update must still not render any driven-session chip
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
      assert.equal(await page.locator(".sdb-activities").count(), 0);
      assert.equal(await chip.count(), 0);
      assert.equal(await page.getByRole("button", { name: "查看会话 →" }).count(), 0);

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

      // The new template replaces the old worker, keeps the main model responsible
      // for code, and never offers a fresh session for either advisor.
      await page.locator(".sdb-status-pill").click();
      await page.getByRole("button", { name: "规划器 → 主模型实现 → 验证器" }).click();
      await page.getByText(/所选角色会收到本轮随消息上传的图片/).waitFor();
      const picks = page.locator(".sdb-model-picker-wrap .pill");
      assert.equal(await picks.count(), 2);
      assert.equal(await freshBtn.count(), 0);
      assert.equal(await page.locator(".sdb-stage-row").count(), 0);
      await page.getByText(/规划和验证共用一段会话/).waitFor();
      await picks.last().click();
      await page.locator(".sel-group-row", { hasText: "Claude Sonnet 4" }).click();
      await page.locator(".sel-item", { hasText: "Anthropic / Claude Sonnet 4" }).click();
      await page.getByText(/两个角色各自续聊/).waitFor();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-modal").waitFor({ state: "detached" });
      const savedAdvisors = () => page.evaluate(() => window.__mockDb.sessions["thread-main"]);
      const split = await savedAdvisors();
      assert.deepEqual(split.targets.map((t) => [t.advisorRole, t.model]), [
        ["planner", "local-codex/gpt-5.4"], ["verifier", "anthropic/claude-sonnet-4"],
      ]);
      assert.deepEqual(split.stages.map((s) => s.owner), ["target", "self", "target"]);
      await page.locator(".sdb-status-pill").click();
      await page.getByRole("button", { name: "使用规划器模型" }).click();
      await page.getByText(/规划和验证共用一段会话/).waitFor();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-status-text", { hasText: "规划与验证" }).waitFor();
      const shared = await savedAdvisors();
      assert.equal(shared.targets[0].model, shared.targets[1].model);
      const selectCli = async (picker, name) => {
        await picker.click();
        await page.locator(".sel-group-row", { hasText: "终端" }).click();
        assert.equal(await page.locator(".sel-item", { hasText: "PowerShell" }).count(), 0);
        await page.locator(".sel-item", { hasText: new RegExp("^" + name) }).click();
      };
      await page.locator(".sdb-status-pill").click();
      await selectCli(picks.first(), "Codex CLI");
      await page.getByText(/两个角色各自续聊/).waitFor();
      await page.getByRole("button", { name: "使用规划器模型" }).click();
      await page.getByText(/规划和验证共用一段会话/).waitFor();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-status-text", { hasText: "终端 · Codex CLI" }).waitFor();
      assert.deepEqual((await savedAdvisors()).targets.map(t => [t.runner, t.terminalMenuId, t.terminalAccountId]),
        [["codex_cli", "c", "test-account"], ["codex_cli", "c", "test-account"]]);
      await page.locator(".sdb-status-pill").click();
      assert.match(await picks.last().innerText(), /Codex CLI/);
      await selectCli(picks.first(), "反重力 CLI");
      await page.getByRole("button", { name: "使用规划器模型" }).click();
      await page.getByText(/规划和验证共用一段会话/).waitFor();
      assert.equal(await page.getByText(/CLI 需要授权时/).count(), 0);
      await selectCli(picks.last(), "Devin CLI");
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-modal").waitFor({ state: "detached" });
      assert.deepEqual((await savedAdvisors()).targets.map(t => t.runner), ["antigravity_cli", "devin_cli"]);
      await page.locator(".sdb-status-pill").click();
      await picks.first().click();
      await page.locator(".sel-item", { hasText: "由主模型负责" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-modal").waitFor({ state: "detached" });
      assert.deepEqual((await savedAdvisors()).targets.map((t) => t.advisorRole), ["verifier"]);
      await page.locator(".sdb-status-pill").click();
      assert.equal(await picks.count(), 2);
      await picks.last().click();
      await page.locator(".sel-item", { hasText: "由主模型负责" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.getByRole("alert").filter({ hasText: "请至少为规划器或验证器选择一个模型" }).waitFor();
      await page.getByRole("button", { name: "自由指挥" }).click();
      assert.equal(await picks.count(), 1);
      assert.equal(await freshBtn.count(), 1);
      await page.getByRole("button", { name: "取消", exact: true }).click();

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
  const homeView = readFileSync(new URL("../src/components/HomeView.tsx", import.meta.url), "utf8");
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
  assert.match(store, /applyDelegateDraftToThread\(/);
  assert.match(store, /setPendingThreadDelegateDraft\(/);
  assert.match(store, /restoreNewSessionDelegateDraftIfEmpty\(/);
  assert.doesNotMatch(terminalSessions, /dispatchOrchestratorTerminalSend/);

  assert.match(chatView, /<SessionDelegateBar\b/);
  assert.match(homeView, /<SessionDelegateBar\b[^>]*draftMode\b/);
  assert.match(homeView, /takeNewSessionDelegateDraft\(/);
  assert.match(terminalView, /<SessionDelegateBar\b/);
  assert.match(terminalView, /prepareTerminalPromptWithDelegateBrief\(/);
  assert.match(terminalView, /resetBriefSentRevision\(/);

  const terminalPromptQueue = readFileSync(new URL("../src/terminalPromptQueue.ts", import.meta.url), "utf8");
  assert.match(terminalPromptQueue, /prepareTerminalPromptWithDelegateBrief\(/);
  assert.match(terminalSessions, /prepareTerminalPromptWithDelegateBrief\(/);
  assert.match(terminalSessions, /resetBriefSentRevision\(/);

  assert.doesNotMatch(barTsx, /AntigravityAccountPicker/, "must NOT use AntigravityAccountPicker in forms");
  assert.doesNotMatch(barCss, /backdrop-filter/i, "must NOT use backdrop-filter");
  assert.match(barCss, /\.sdb-bar\s*\{[^}]*justify-content:\s*flex-end/, ".sdb-bar must be right-aligned");
  assert.doesNotMatch(barTsx, /sdb-activities|sdb-activity-chip|查看会话 →/, "会话胶囊列表已移除，改由 StageRail 承接");
  assert.doesNotMatch(barCss, /\.sdb-activities|\.sdb-activity-chip/, "不得保留已移除的会话胶囊死样式");
  assert.match(barCss, /\.sdb-active-strip\s*\{[^}]*width:\s*fit-content/, ".sdb-active-strip must size to content instead of stretching over left notes");

  // StageRail + CLI /stage wiring checks
  const stageRailTsx = readFileSync(new URL("../src/components/StageRail.tsx", import.meta.url), "utf8");
  const appCss = readFileSync(new URL("../src/app.css", import.meta.url), "utf8");
  const paneHost = readFileSync(new URL("../src/components/PaneColumnsHost.tsx", import.meta.url), "utf8");
  for (const view of ["ChatView", "TerminalSessionView"]) {
    const viewIndex = paneHost.indexOf("<" + view);
    assert.ok(viewIndex >= 0 && paneHost.indexOf("<StageRail") > viewIndex, "The pane hosts StageRail after " + view);
  }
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
    import { StageRail } from "./src/components/StageRail";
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
              <div class="pane-body">
                <TerminalSessionView threadId="agy-root" focused />
                <StageRail threadId="agy-root" />
              </div>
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
    export const refreshCodexQuota = async () => {};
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
    export const optimisticHandoffs = new Map();
    export const isExpanded = () => false;
    export const toggleExpanded = () => {};
    export const editUserMessage = async () => {};
    export const traceThreadSwitchLayoutDone = () => {};
    export const setTheme = () => {};
    export const selectThemeSeries = () => {};
    export const selectJeanneDuel = () => {};
    export const toggleSteinsGate = () => {};
    export const searchReveal = () => null;
    export const setSearchReveal = () => {};
    export const setView = (v) => { setState((s) => { s.view = v; }); };
    export const openThread = async (threadId) => {
      window.__stageEvents.openedThreads.push(threadId);
    };
    export const deleteThread = async (threadId) => {
      window.__stageEvents.deletedThreads.push(threadId);
    };
    export const closeThread = () => {};
    export const sendPrompt = async () => {};
    export const sendPromptTo = async () => {};
    export const setPromptQueuedThreads = () => {};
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
      mirrorState: () => undefined,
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
    export const ensureTerminalTabStarted = async () => {};
    export const ensureThreadTerminalStarted = async () => mockTab;
    export const retryMirroredTerminal = () => {};
    export const noteNewRemoteTerminal = () => {};
    export const sendTerminalCancel = () => true;
    export const closeTerminalGroup = async () => {};
    export const dispatchRemoteTerminalAsk = async () => {};
    export const dispatchRemoteTerminalSend = async () => {};
    export const dispatchRemoteTerminalCancel = async () => true;
    export const sendTerminalSwarmBoardToggle = async () => true;
    export const sendTerminalKeySteps = async () => true;
    export const waitForTerminalIdleSettle = async () => true;
    export const sendTerminalInput = async (_tab, payload, opts) => {
      window.__stageEvents.terminalInputs.push({ payload, submit: opts?.submit });
      return true;
    };
  `;

  const mockWorkspaceTerminal = `
    export const confirmRemoteStart = async () => false;
    export function RemoteTerminalNotice() { return null; }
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
    sessionTabsStore: `
      export const activateTab = async () => {};
      export const registerCurrentSessionActions = () => {};
      export const unregisterCurrentSessionActions = () => {};
      export const reportThreadCliLive = () => {};
    `,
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
        getCodexTerminalModels: async () => ({ configOptions: [] }),
        submitCodexTerminalAsk: async () => {},
        skipCodexTerminalAsk: async () => {},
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
    CodexQuotaBadge: `export function CodexQuotaBadge() { return null; }`,
    TerminalAgyHandoffPicker: `export function TerminalAgyHandoffPicker() { return null; }`,
    TerminalCodexHandoffPicker: `export function TerminalCodexHandoffPicker() { return null; }`,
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
    loader: { ".css": "empty", ".webp": "empty", ".svg": "empty" },
    plugins: [
      {
        name: "terminal-stage-ui-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^@tauri-apps\/(api\/(core|event)|plugin-dialog)$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onResolve(
            { filter: /^(\.\.\/|\.\/src\/|\.\/)(store|sessionTabsStore|terminalSessions|sessionShortcuts|ipc|TitleBar|AntigravityQuotaBadge|CodexQuotaBadge|TerminalAgyHandoffPicker|TerminalCodexHandoffPicker|WorkspaceTerminal)$/ },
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

      // 1. Far-right StageRail placement: mounted after the terminal in PaneColumnsHost
      const rail = page.locator("aside.stage-rail");
      await rail.waitFor();
      const layoutInfo = await page.evaluate(() => {
        const shell = document.querySelector(".pane-body");
        const workspace = document.querySelector(".cli-chat-view");
        const termBody = document.querySelector(".chat-primary");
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
      assert.equal(layoutInfo.railInsideWorkspace, false, "StageRail must sit outside .cli-chat-view");
      assert.ok(layoutInfo.children.at(-1)?.includes("stage-rail"), "StageRail must be the far-right child of .pane-body");
      assert.ok(
        layoutInfo.railRect.x >= layoutInfo.termRect.x + layoutInfo.termRect.width - 2,
        "StageRail must be rendered to the right of the CLI conversation",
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
        assert.equal(
          await page.locator(".sdb-activity-chip").count(),
          0,
          "被驱动会话胶囊已移除，协作子会话由 StageRail 呈现",
        );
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

test("Session tabs warn on cascade delete and store deleteThread closes deleted active descendants", async () => {
  const tabsSrc = readFileSync(new URL("../src/components/SessionTabs.tsx", import.meta.url), "utf8");
  const graphSrc = readFileSync(new URL("../src/sessionTabsStore.ts", import.meta.url), "utf8");
  const removeSlice = tabsSrc.slice(tabsSrc.indexOf("  const confirmDeleteSession ="), tabsSrc.indexOf("  const openContextMenu ="));
  const chainSlice = graphSrc.slice(graphSrc.indexOf("export function chainMembersOf("), graphSrc.indexOf("export function projectKeyForThread("));
  const confirmCalls = [];
  const deletedIds = [];
  const sidebarThreads = [
    { id: "agy-root", title: "反重力指挥主会话", terminalThread: true },
    { id: "stage-1", title: "复核重构方案", parentThreadId: "agy-root" },
    { id: "gpt-child", title: "[指挥·GPT-5.4] 实现后端接口", parentThreadId: "agy-root" },
  ];
  const remove = new Function("deps", `
    const { visibleThreads, confirm, deleteThread } = deps;
    const state = {}, threadGraph = () => ({}), setCtxMenu = () => {};
    ${transformSync(chainSlice.replace("export ", ""), { loader: "ts" }).code}
    ${transformSync(removeSlice, { loader: "ts" }).code}
    return { chainMembersOf, confirmDeleteSession };
  `)({
    visibleThreads: () => sidebarThreads,
    confirm: async (msg, opts) => {
      confirmCalls.push({ msg, opts });
      return true;
    },
    deleteThread: async (id) => {
      deletedIds.push(id);
    },
  });

  assert.equal(remove.chainMembersOf(sidebarThreads, "agy-root").length - 1, 2);
  await remove.confirmDeleteSession(sidebarThreads[0]);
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
    const visiblePaneThreadIds = new Set(), paneLoadRequests = new Map(), paneThreads = {}, paneExpanded = {};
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

// ======================== 5. New-Session (HomeView) Delegation Draft & Handoff ========================

test("new-session delegate draft lifecycle, pending mirror, rollback restore, and thread binding", async () => {
  const freshMod = await loadOrchestratorModule("new-session-draft-unit");
  const {
    applyDelegateDraftToThread,
    clearNewSessionDelegateDraft,
    clearPendingThreadDelegateDraft,
    createBlankStage,
    createBlankTarget,
    delegateState,
    getNewSessionDelegateDraft,
    getSessionDelegateConfig,
    isPendingDelegateThreadId,
    restoreNewSessionDelegateDraftIfEmpty,
    setNewSessionDelegateDraft,
    setPendingThreadDelegateDraft,
    takeNewSessionDelegateDraft,
  } = freshMod;

  const ipcCalls = [];
  globalThis.__unitInvoke = async (cmd, args) => {
    ipcCalls.push({ cmd, args });
    if (cmd === "delegate_set_session_config") {
      return {
        ...args.config,
        revision: 1,
        updatedAt: Date.now(),
      };
    }
    throw new Error(`unexpected cmd: ${cmd}`);
  };

  try {
    assert.equal(isPendingDelegateThreadId("__pending__abc"), true);
    assert.equal(isPendingDelegateThreadId("thread-real"), false);
    assert.equal(isPendingDelegateThreadId(null), false);

    assert.equal(getNewSessionDelegateDraft(), null);

    const target = createBlankTarget(1, {
      alias: "gpt",
      name: "GPT-5.4",
      model: "local-codex/gpt-5.4",
    });
    const stage = createBlankStage(1, { name: "规划方案", owner: "self" });

    // 1. Save enabled draft and verify deep-clone isolation
    setNewSessionDelegateDraft({ enabled: true, targets: [target], stages: [stage] });
    target.name = "MUTATED";
    assert.equal(getNewSessionDelegateDraft()?.targets[0]?.name, "GPT-5.4");
    assert.equal(getNewSessionDelegateDraft()?.enabled, true);

    // 2. Quick-disabled draft is cleared on take and returns null (strict opt-in)
    setNewSessionDelegateDraft({
      enabled: false,
      targets: [createBlankTarget(1, { model: "local-codex/gpt-5.4" })],
      stages: [stage],
    });
    assert.equal(takeNewSessionDelegateDraft(), null);
    assert.equal(getNewSessionDelegateDraft(), null);

    // 3. Enabled draft is consumed once on takeNewSessionDelegateDraft
    setNewSessionDelegateDraft({
      enabled: true,
      targets: [createBlankTarget(1, { alias: "gpt", name: "GPT-5.4", model: "local-codex/gpt-5.4" })],
      stages: [stage],
    });
    const taken = takeNewSessionDelegateDraft();
    assert.ok(taken);
    assert.equal(taken.enabled, true);
    assert.equal(taken.targets[0].model, "local-codex/gpt-5.4");
    assert.equal(getNewSessionDelegateDraft(), null, "draft must clear after take so next new session is clean");

    // 4. Restore on creation failure; never overwrite an already-updated draft
    restoreNewSessionDelegateDraftIfEmpty(taken);
    assert.equal(getNewSessionDelegateDraft()?.targets[0]?.model, "local-codex/gpt-5.4");
    const newerDraft = {
      enabled: true,
      targets: [createBlankTarget(1, { alias: "claude", name: "Claude", model: "anthropic/claude-sonnet-4" })],
      stages: [],
    };
    setNewSessionDelegateDraft(newerDraft);
    restoreNewSessionDelegateDraftIfEmpty(taken);
    assert.equal(
      getNewSessionDelegateDraft()?.targets[0]?.model,
      "anthropic/claude-sonnet-4",
      "restore must not clobber a newer user draft",
    );
    clearNewSessionDelegateDraft();
    assert.equal(getNewSessionDelegateDraft(), null);

    // 5. Optimistic pending thread mirror -> real thread persistence -> cleanup
    const pendingId = "__pending__test-1";
    setPendingThreadDelegateDraft(pendingId, taken);
    const pendingCfg = getSessionDelegateConfig(pendingId);
    assert.ok(pendingCfg);
    assert.equal(pendingCfg.enabled, true);
    assert.equal(pendingCfg.targets[0].model, "local-codex/gpt-5.4");

    const saved = await applyDelegateDraftToThread("thread-created-1", taken);
    assert.ok(saved);
    assert.equal(saved.threadId, "thread-created-1");
    assert.equal(saved.enabled, true);
    assert.equal(ipcCalls.length, 1);
    assert.equal(ipcCalls[0].cmd, "delegate_set_session_config");
    assert.equal(ipcCalls[0].args.config.threadId, "thread-created-1");
    assert.equal(delegateState.sessions["thread-created-1"]?.enabled, true);

    clearPendingThreadDelegateDraft(pendingId);
    assert.equal(getSessionDelegateConfig(pendingId), null);
    assert.equal(await applyDelegateDraftToThread("thread-noop", null), null);
    assert.equal(ipcCalls.length, 1);
  } finally {
    delete globalThis.__unitInvoke;
  }
});

async function compileHomeDelegateBundle(dev) {
  const entry = `
    import { render } from "@solidjs/web";
    import { createSignal, flush, Show } from "solid-js";
    import { HomeView } from "./src/components/HomeView";
    import { SessionDelegateBar } from "./src/components/SessionDelegateBar";
    import {
      applyDelegateDraftToThread,
      clearNewSessionDelegateDraft,
      clearPendingThreadDelegateDraft,
      getNewSessionDelegateDraft,
      setPendingThreadDelegateDraft,
    } from "./src/orchestrator";
    import { setState, state } from "./src/store";

    const [activeMode, setActiveMode] = createSignal("home");
    const [chatThreadId, setChatThreadId] = createSignal(null);

    window.__setActiveMode = (mode, tid = null) => flush(() => {
      setActiveMode(mode);
      setChatThreadId(tid);
    });
    window.__setStoreState = (fn) => flush(() => setState(fn));
    window.__getNewSessionDraft = () => getNewSessionDelegateDraft();
    window.__clearNewSessionDraft = () => clearNewSessionDelegateDraft();
    window.__setPendingMirror = (pid, draft) => setPendingThreadDelegateDraft(pid, draft);
    window.__clearPendingMirror = (pid) => clearPendingThreadDelegateDraft(pid);
    window.__applyDraftToThread = (tid, draft) => applyDelegateDraftToThread(tid, draft);

    render(
      () => (
        <div class="app" style="height: 100vh; width: 100vw; display: flex; flex-direction: column;">
          <div class="window-titlebar" />
          <div class="app-body" style="flex: 1; min-height: 0; display: flex;">
            <Show
              when={activeMode() === "home"}
              fallback={
                <div class="chat-foot" style="padding: 16px; max-width: 760px; margin: auto;">
                  <SessionDelegateBar threadId={chatThreadId()} />
                  <div class="composer" style="min-height: 84px;" />
                </div>
              }
            >
              <HomeView />
            </Show>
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
      currentId: null,
      theme: "ink-dark",
      homeComposerFocusAt: 0,
      threads: [
        { id: "thread-existing-gpt", title: "后端架构老会话", cwd: "D:\\\\code\\\\nova", agentKind: "lyra", model: "local-codex/gpt-5.4", createdAt: 90, updatedAt: 450, running: false, starred: false, unreadTurns: 0 },
        { id: "thread-term-1", title: "终端会话", cwd: "D:\\\\code\\\\nova", agentKind: "lyra", model: "", createdAt: 80, updatedAt: 400, running: false, starred: false, unreadTurns: 0, terminalThread: true },
      ],
      projects: [{ path: "D:\\\\code\\\\nova", worktree: null }],
      peers: [
        { token: "peer-1", name: "Alice", online: true, folders: [{ path: "/repo/shared", name: "shared" }] },
      ],
      peerModels: {
        "peer-1": {
          backends: ["lyra"],
          options: {
            lyra: {
              configOptions: [{ id: "model", currentValue: "local-codex/gpt-5.4", options: [{ value: "local-codex/gpt-5.4", name: "GPT-5.4", description: "" }] }],
              modes: null,
            },
          },
        },
      },
      peerBranches: {},
      slashCommands: { lyra: [], antigravity: [] },
      running: {},
      unreadTurns: {},
      titleTyping: {},
      modelOptions: {
        lyra: {
          configOptions: [{
            id: "model",
            options: [
              { value: "deepseek/deepseek-chat", name: "DeepSeek / DeepSeek Chat", description: "" },
              { value: "local-codex/gpt-5.4", name: "本地 Codex / GPT-5.4", description: "" },
              { value: "anthropic/claude-sonnet-4", name: "Anthropic / Claude Sonnet 4", description: "" },
            ],
          }],
          modes: null,
          serverSceneModels: {
            lightweight: "local-codex/gpt-5.4",
            coding: "local-codex/gpt-5.4",
            computer: "local-codex/gpt-5.4",
          },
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
        headlessBrowserEnabled: false,
        terminalMenuItems: [
          { id: "term-agy", name: "反重力 CLI", mode: "antigravity", model: "gemini-3-pro", command: "", shell: "", args: [] },
          { id: "term-codex", name: "Codex CLI", mode: "codex", model: "gpt-5.4", command: "", shell: "", args: [] },
          { id: "term-devin", name: "Devin CLI", mode: "devin", model: "", command: "", shell: "", args: [] },
          { id: "term-cmd", name: "PowerShell", mode: "command", command: "", shell: "powershell", args: [] },
        ],
      },
      antigravityAccounts: {
        accounts: [
          { id: "acc-1", email: "dev@example.com", label: "主力账号", authMethod: "oauth", appDataDir: "d", addedAt: 1, lastUsedAt: 1 },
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
    export const ensurePeerBranches = () => {};
    export const ensurePeerModels = () => {};
    export const peerBranchKey = (t, f) => t + ":" + f;
    export const refreshAntigravityAccounts = async () => state.antigravityAccounts;
    export const refreshProjects = async () => {};
    export const toggleSteinsGate = () => {};
    export const selectThemeSeries = () => {};
    export const selectJeanneDuel = () => {};
    export const setTheme = () => {};
    export const refreshSlashCommands = async () => {};
    export const refreshThreads = async () => {};
    export const roamingPeers = () => state.peers;
    export const modelChoices = (kind, src) => (src ?? state.modelOptions[kind])?.configOptions?.[0]?.options ?? [];
    export const modelFavoriteIds = () => [];
    export const toggleModelFavorite = () => {};
    export const resolveAvailableModel = (kind, current, src) => current || modelChoices(kind, src)[0]?.value || "";
    export const sceneModel = () => ({ agentKind: "lyra", model: "local-codex/gpt-5.4" });
    export const lastUsed = {
      agentKind: () => "lyra",
      model: () => "local-codex/gpt-5.4",
      modelName: () => "GPT-5.4",
      setModel: () => {},
    };
    export const setHeadlessBrowserEnabled = (v) => setState((s) => { s.settings.headlessBrowserEnabled = v; });
    export const sendPromptTo = async () => {};
    export const setPromptQueuedThreads = () => {};
    export const setAutoMode = (v) => setState((s) => { s.settings.autoMode = v; });
    export const setView = (v) => setState((s) => { s.view = v; });
    export const openThread = async (threadId) => { window.__homeEvents.openedThreads.push(threadId); };
    export const showToast = (msg) => { window.__homeEvents.toasts.push(msg); };
    export const takePendingNewSessionSeed = () => null;
    export const assertBuiltinPrompt = () => {};
    export const sendPrompt = async (text, images) => { window.__homeEvents.sentPrompts.push({ text, images }); };
    export const createThreadOptimistic = (cwd, agentKind, model, mode, effort, text, images, ephemeral, autoScene = "", delegateDraft = null) => {
      window.__homeEvents.optimisticCalls.push({ cwd, agentKind, model, text, autoScene, delegateDraft });
    };
    export const createThread = async (cwd, agentKind, model, mode, effort, ephemeral, worktree, branch, base, worktreePrompt, delegateDraft = null) => {
      window.__homeEvents.createThreadCalls.push({ cwd, agentKind, model, worktree, branch, base, worktreePrompt, delegateDraft });
      return "wt-thread-1";
    };
    export const createTerminalThread = async (cwd, preset, draft, delegateDraft = null) => {
      window.__homeEvents.terminalCalls.push({ cwd, preset, draft, delegateDraft });
      return "term-thread-1";
    };
    export const createRoamingThread = async (peer, folder, agentKind, model, mode, prompt) => {
      window.__homeEvents.roamingCalls.push({ peer: peer.token, folder, agentKind, model, prompt });
      return "roam-thread-1";
    };
  `;

  const mockIpc = `
    export const fileUriPath = (uri) => uri;
    export const api = {
      scratchDir: async () => "D:\\\\code\\\\nova\\\\.scratch",
      directoryExists: async () => true,
      isGitRepo: async () => true,
      listBranches: async () => ({ current: "main", branches: ["main"] }),
      warmAntigravityDraft: async () => {},
      clipboardFilePaths: async () => [],
      clipboardImage: async () => null,
    };
  `;

  const mockModules = {
    "@tauri-apps/api/core": `export class Channel {} export const invoke = (cmd, args) => window.__mockInvoke(cmd, args ?? {}); export const convertFileSrc = (p) => p;`,
    "@tauri-apps/api/event": `export const listen = async (event, handler) => window.__mockListen(event, handler);`,
    "@tauri-apps/plugin-dialog": `export const confirm = async () => false; export const message = async (msg) => { window.__homeEvents.dialogs.push(String(msg)); }; export const open = async () => null;`,
    store: mockStore,
    ipc: mockIpc,
    sessionShortcuts: `
      export const mountSessionShortcuts = () => {};
      export const setShortcutCaptureActive = (active) => { window.__homeEvents.shortcutCapture.push(active); };
    `,
    AntigravityAccountPicker: `export function AntigravityAccountPicker() { return null; }`,
    AntigravityQuotaBadge: `export function AntigravityQuotaBadge() { return null; }`,
    CodexQuotaBadge: `export function CodexQuotaBadge() { return null; }`,
  };

  const { outputFiles } = await build({
    stdin: {
      contents: transform(entry, { filename: "home-delegate-fixture.tsx", dev }).code,
      resolveDir: repoRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", ...(dev ? ["development"] : [])],
    loader: { ".css": "empty", ".webp": "empty", ".svg": "empty", ".woff2": "empty" },
    plugins: [
      {
        name: "home-delegate-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^@tauri-apps\/(api\/(core|event)|plugin-dialog)$/ },
            ({ path }) => ({ path, namespace: "mock" }),
          );
          builder.onResolve(
            { filter: /^(\.\.\/|\.\/src\/|\.\/)(store|ipc|sessionShortcuts|AntigravityAccountPicker|AntigravityQuotaBadge|CodexQuotaBadge)$/ },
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

test("HomeView renders SessionDelegateBar in draft mode, binds config on submit, hides on unsupported targets, and preserves small-window layout", async () => {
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
    "../src/components/ThemePicker.css",
    "../src/components/VegaHandoff.css",
    "../src/components/StarAtlas.css",
    "../src/components/SessionDelegateBar.css",
  ]
    .map((p) => readFileSync(new URL(p, import.meta.url), "utf8"))
    .join("\n");

  const browser = await chromium.launch({ headless: true, executablePath });
  try {
    for (const dev of [false, true]) {
      const bundleCode = await compileHomeDelegateBundle(dev);
      const page = await browser.newPage({ viewport: { width: 1200, height: 820 } });
      const pageErrors = [];
      page.on("pageerror", (err) => pageErrors.push(err.stack || err.message));

      const html = `<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><style>${css}</style></head><body><div id="root"></div></body></html>`;
      await page.route("http://home-delegate.test/", (route) =>
        route.fulfill({ status: 200, contentType: "text/html; charset=utf-8", body: html }),
      );
      await page.goto("http://home-delegate.test/", { waitUntil: "domcontentloaded" });

      await page.evaluate(() => {
        // This fixture checks desktop controls. Starlink adds an attachment button before Send.
        window.__TAURI_INTERNALS__ = { invoke: (...args) => window.__mockInvoke(...args) };
        localStorage.setItem("fd:lastNewThreadProject", "D:\\code\\nova");
        localStorage.setItem("fd:newThreadAutoMode", "0");
        const db = { sessions: {}, presets: [], activities: [], stickyThreads: {} };
        let revSeq = 1;
        window.__homeEvents = {
          ipcCalls: [],
          optimisticCalls: [],
          createThreadCalls: [],
          terminalCalls: [],
          roamingCalls: [],
          sentPrompts: [],
          openedThreads: [],
          toasts: [],
          dialogs: [],
          shortcutCapture: [],
        };
        window.__mockListen = () => () => {};
        window.__mockInvoke = async (cmd, args) => {
          window.__homeEvents.ipcCalls.push({ cmd, args });
          if (cmd === "delegate_snapshot") return structuredClone(db);
          if (cmd === "delegate_set_session_config") {
            const saved = { ...args.config, revision: revSeq++, updatedAt: Date.now() };
            db.sessions[saved.threadId] = saved;
            return structuredClone(saved);
          }
          return null;
        };
      });

      await page.addScriptTag({ type: "module", content: bundleCode });

      // 1. Home drafting keeps the trigger immediately before Send in the same action row.
      const triggerBtn = page.locator(".home-composer .composer-actions").getByRole("button", { name: "指挥会话", exact: true });
      await triggerBtn.waitFor();
      const layout = await page.evaluate(() => {
        const rect = (selector) => document.querySelector(`.home-composer ${selector}`).getBoundingClientRect();
        return { trigger: rect(".sdb-trigger"), bar: rect(".composer-bar"), send: rect(".composer-btn.send") };
      });
      assert.ok(layout.trigger.top >= layout.bar.top && layout.trigger.bottom <= layout.bar.bottom + 1);
      assert.ok(layout.trigger.right <= layout.send.left && layout.send.left - layout.trigger.right <= 10);
      assert.ok(Math.abs(layout.trigger.y + layout.trigger.height / 2 - layout.send.y - layout.send.height / 2) < 1);

      // 2. Configure 指挥会话 in draft mode: does NOT write to backend yet!
      await triggerBtn.click();
      await page.locator("#sdb-modal-title").waitFor();
      assert.match(
        await page.locator(".sdb-head-hint").textContent(),
        /为即将创建的新会话配置指挥目标/,
      );
      await page.getByRole("button", { name: "规划方案 → 交给目标实现 → 验收" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-active-strip").waitFor();

      const ipcBeforeSubmit = await page.evaluate(() =>
        window.__homeEvents.ipcCalls.filter((c) => c.cmd === "delegate_set_session_config").length,
      );
      assert.equal(ipcBeforeSubmit, 0, "draft save must stay local until thread is created");

      // 3. Submit normal local prompt: consumes draft, passes to createThreadOptimistic, resets bar
      const textarea = page.locator(".home-composer textarea.composer-input");
      await textarea.fill("先规划架构，再让 GPT 实现");
      await page.locator(".home-composer button.composer-btn.send").click();
      await page.getByRole("button", { name: "指挥会话" }).waitFor();

      const optCall = await page.evaluate(() => window.__homeEvents.optimisticCalls.at(-1));
      assert.ok(optCall?.delegateDraft?.enabled, "createThreadOptimistic must receive enabled delegateDraft");
      assert.equal(optCall.delegateDraft.targets[0].model, "local-codex/gpt-5.4");
      assert.equal(optCall.delegateDraft.stages.length, 3);
      assert.equal(
        await page.evaluate(() => window.__getNewSessionDraft()),
        null,
        "draft must be cleared after submit",
      );

      // Saving both advisors must not replace the DeepSeek model picked on Home.
      await page.locator(".home-composer .sel .pill").click();
      await page.locator(".sel-group-row", { hasText: "DeepSeek" }).click();
      await page.locator(".sel-item", { hasText: "DeepSeek / DeepSeek Chat" }).click();
      await triggerBtn.click();
      await page.getByRole("button", { name: "规划器 → 主模型实现 → 验证器" }).click();
      await page.locator(".sdb-model-picker-wrap .pill").last().click();
      await page.locator(".sel-group-row", { hasText: "终端" }).click();
      await page.locator(".sel-item", { hasText: "Codex CLI" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await textarea.fill("按规划完成修改和验证");
      await page.locator(".home-composer button.composer-btn.send").click();
      await triggerBtn.waitFor();
      const ds = await page.evaluate(() => window.__homeEvents.optimisticCalls.at(-1));
      assert.equal(ds.model, "deepseek/deepseek-chat");
      assert.deepEqual(ds.delegateDraft.targets.map((t) => [t.advisorRole, t.runner, t.model]), [
        ["planner", "lyra", "local-codex/gpt-5.4"], ["verifier", "codex_cli", "gpt-5.4"],
      ]);

      // 4. Configure again, test quick disable + re-open + submit with Antigravity CLI preset
      await page.getByRole("button", { name: "指挥会话" }).click();
      await page.getByRole("button", { name: "自由指挥" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-active-strip").waitFor();

      // Quick disable in draft mode reverts to trigger pill, and reopening restores saved targets
      await page.locator(".sdb-bar-btn-off").click();
      await page.getByRole("button", { name: "指挥会话" }).waitFor();
      await page.getByRole("button", { name: "指挥会话" }).click();
      await page.locator("#sdb-modal-title").waitFor();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-active-strip").waitFor();

      const pickTerminalPreset = async (name) => {
        await page.locator(".home-composer .sel .pill").click();
        await page.locator(".sel-group-row", { hasText: "终端" }).click();
        await page.locator(".sel-item", { hasText: name }).click();
      };

      // Switch model picker to Antigravity CLI terminal preset -> SessionDelegateBar remains visible!
      await pickTerminalPreset("反重力 CLI");
      await page.locator(".sdb-active-strip").waitFor();

      // Switch to Codex CLI terminal preset -> SessionDelegateBar remains visible too!
      await pickTerminalPreset("Codex CLI");
      await page.locator(".sdb-active-strip").waitFor();

      // Switch to Devin CLI preset -> SessionDelegateBar is hidden and draft is NOT lost
      await pickTerminalPreset("Devin CLI");
      await page.locator(".sdb-wrap").waitFor({ state: "detached" });
      await textarea.fill("Devin 任务");
      await page.locator(".home-composer button.composer-btn.send").click();
      const devinCall = await page.evaluate(() => window.__homeEvents.terminalCalls.at(-1));
      assert.equal(devinCall?.delegateDraft, null, "Devin CLI submit must not apply delegateDraft");

      // Switch back to Antigravity CLI -> active strip returns and submit passes delegateDraft
      await pickTerminalPreset("反重力 CLI");
      await page.locator(".sdb-active-strip").waitFor();
      await textarea.fill("反重力 CLI 指挥任务");
      await page.locator(".home-composer button.composer-btn.send").click();
      const agyTermCall = await page.evaluate(() => window.__homeEvents.terminalCalls.at(-1));
      assert.ok(agyTermCall?.delegateDraft?.enabled, "Antigravity CLI submit must receive enabled delegateDraft");

      // 5. All 3 themes + small window layout (945x591, 760x520, 640x470) with enabled strip & stages
      await page.getByRole("button", { name: "指挥会话" }).click();
      await page.getByRole("button", { name: "规划方案 → 交给目标实现 → 验收" }).click();
      await page.getByRole("button", { name: "保存并启用" }).click();
      await page.locator(".sdb-active-strip").waitFor();

      for (const theme of ["ink-dark", "ink-light", "rainbow"]) {
        await page.evaluate((t) => { document.documentElement.dataset.theme = t; }, theme);
        for (const [w, h] of [[945, 591], [760, 520], [640, 470]]) {
          await page.setViewportSize({ width: w, height: h });
          const metrics = await page.evaluate(() => {
            const home = document.querySelector(".home");
            const send = document.querySelector(".home-composer .composer-btn.send").getBoundingClientRect();
            const recent = document.querySelector(".recent").getBoundingClientRect();
            const strip = document.querySelector(".sdb-active-strip").getBoundingClientRect();
            return {
              homeScroll: home.scrollHeight,
              homeClient: home.clientHeight,
              sendBottom: send.bottom,
              recentHeight: recent.height,
              stripWidth: strip.width,
              stripHeight: strip.height,
            };
          });
          assert.ok(
            metrics.homeScroll <= metrics.homeClient + 1,
            `dev=${dev} theme=${theme} ${w}x${h}: .home overflowed (${metrics.homeScroll} > ${metrics.homeClient})`,
          );
          assert.ok(
            metrics.sendBottom <= h,
            `dev=${dev} theme=${theme} ${w}x${h}: send button clipped (${metrics.sendBottom} > ${h})`,
          );
          assert.ok(
            metrics.recentHeight > 0,
            `dev=${dev} theme=${theme} ${w}x${h}: .recent compressed away`,
          );
          assert.ok(metrics.stripWidth > 0 && metrics.stripHeight > 0);
        }
      }

      // 6. Optimistic __pending__ thread handoff: active strip stays visible (disabled) -> real thread takes over
      await page.setViewportSize({ width: 1200, height: 820 });
      const currentDraft = await page.evaluate(() => window.__getNewSessionDraft());
      await page.evaluate((draft) => {
        window.__setPendingMirror("__pending__handoff", draft);
        window.__setActiveMode("chat", "__pending__handoff");
      }, currentDraft);
      await page.locator(".sdb-active-strip").waitFor();
      assert.equal(
        await page.locator(".sdb-bar-btn", { hasText: "配置" }).isDisabled(),
        true,
        "pending thread controls must be disabled during creation",
      );
      await page.evaluate(async (draft) => {
        await window.__applyDraftToThread("thread-real-99", draft);
        window.__setActiveMode("chat", "thread-real-99");
        window.__clearPendingMirror("__pending__handoff");
      }, currentDraft);
      await page.locator(".sdb-active-strip").waitFor();
      assert.equal(
        await page.locator(".sdb-bar-btn", { hasText: "配置" }).isDisabled(),
        false,
        "real thread controls must become interactive immediately after handoff",
      );

      assert.deepEqual(pageErrors, [], `unexpected pageerror (dev=${dev}): ${pageErrors.join("\n")}`);
      await page.close();
    }
  } finally {
    await browser.close();
  }
});
