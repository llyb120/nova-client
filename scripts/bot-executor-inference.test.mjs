import test from "node:test";
import assert from "node:assert/strict";
import {
  extractReadOnlyClues,
  inferWorkCwd,
  inferWorkExecutor,
  isReadOnlyToolItem,
  resolveRequestedExecutor,
} from "../src/bots/executorInference.ts";

const cliItems = [
  { id: "cli-codex", name: "Codex CLI", mode: "codex", model: "gpt-5.4", command: "", shell: "", args: [] },
  { id: "cli-agy", name: "Antigravity", mode: "antigravity", model: "", command: "", shell: "", args: [] },
  { id: "cli-shell", name: "PowerShell", mode: "command", command: "", shell: "powershell", args: [] },
];

const availableModels = [
  { value: "codebuddy/deepseek-v4.1-flash", name: "DeepSeek-V4.1-Flash" },
  { value: "anthropic/claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
  { value: "openai/gpt-5.4", name: "GPT-5.4" },
];

const baseCtx = (overrides = {}) => ({
  input: "帮我修一下登录超时问题",
  memory: [],
  sessions: [],
  projects: ["D:\\code\\nova-client-master", "D:\\code\\other-app"],
  terminalMenuItems: cliItems,
  availableModels,
  defaultLyraModel: "codebuddy/deepseek-v4.1-flash",
  lightweightModel: "codebuddy/deepseek-v4.1-flash",
  ...overrides,
});

test("executor inference prioritizes explicit context over memory and history, without false positives", () => {
  const withHistory = baseCtx({
    sessions: [
      { id: "s1", cwd: "D:\\code\\nova-client-master", agentKind: "lyra", model: "anthropic/claude-sonnet-4-6", updatedAt: 1000 },
    ],
  });

  // Explicit CLI cue in input wins over history
  const codex = inferWorkExecutor({ ...withHistory, input: "用 codex 帮我重构这部分逻辑" }, "D:\\code\\nova-client-master");
  assert.equal(codex?.terminalMenuId, "cli-codex");
  assert.equal(codex?.reason, "context");

  // Explicit model ID in input wins over history
  const gpt = inferWorkExecutor({ ...withHistory, input: "让 gpt-5.4 来写这份单测" }, "D:\\code\\nova-client-master");
  assert.equal(gpt?.model, "openai/gpt-5.4");
  assert.equal(gpt?.terminalMenuId, undefined);
  assert.equal(gpt?.reason, "context");

  // Merely discussing a tool/repo name without an executor cue must NOT override history!
  const discussion = inferWorkExecutor({ ...withHistory, input: "看看 codex 相关的适配代码怎么写的" }, "D:\\code\\nova-client-master");
  assert.equal(discussion?.model, "anthropic/claude-sonnet-4-6");
  assert.equal(discussion?.reason, "project_history");
});

test("executor inference honors Bot memory habits (scoped before global)", () => {
  const ctx = baseCtx({
    memory: [
      { key: "编码工具偏好", scope: "", kind: "preference", value: "平时优先使用 Antigravity", source: "u1", version: 1, createdAt: 1, updatedAt: 100 },
      { key: "默认执行器", scope: "nova-client-master", kind: "decision", value: "用 Claude Sonnet 4.6 处理", source: "u2", version: 2, createdAt: 1, updatedAt: 200 },
    ],
    sessions: [
      { id: "s1", cwd: "D:\\code\\nova-client-master", terminalThread: true, terminalConfig: { menuItemId: "cli-codex", mode: "codex" }, updatedAt: 500 },
    ],
  });

  const novaExec = inferWorkExecutor(ctx, "D:\\code\\nova-client-master");
  assert.equal(novaExec?.model, "anthropic/claude-sonnet-4-6");
  assert.equal(novaExec?.reason, "memory");

  const otherExec = inferWorkExecutor(ctx, "D:\\code\\other-app");
  assert.equal(otherExec?.terminalMenuId, "cli-agy");
  assert.equal(otherExec?.reason, "memory");
});

test("executor inference scores project history before global history using recency + frequency and skips command shells", () => {
  const ctx = baseCtx({
    sessions: [
      // One-off recent Lyra session in nova, preceded by 4 Codex CLI sessions -> Codex habit wins!
      { id: "s0", cwd: "D:\\code\\nova-client-master", agentKind: "lyra", model: "codebuddy/deepseek-v4.1-flash", updatedAt: 900 },
      { id: "s1", cwd: "D:\\code\\nova-client-master", terminalThread: true, terminalConfig: { menuItemId: "cli-codex", mode: "codex" }, updatedAt: 850 },
      { id: "s2", cwd: "D:\\code\\nova-client-master", terminalThread: true, terminalConfig: { menuItemId: "cli-codex", mode: "codex" }, updatedAt: 800 },
      { id: "s3", cwd: "D:\\code\\nova-client-master", terminalThread: true, terminalConfig: { menuItemId: "cli-codex", mode: "codex" }, updatedAt: 750 },
      { id: "s4", cwd: "D:\\code\\nova-client-master", terminalThread: true, terminalConfig: { menuItemId: "cli-codex", mode: "codex" }, updatedAt: 700 },
      // Command shell must never be selected as AI executor
      { id: "s5", cwd: "D:\\code\\other-app", terminalThread: true, terminalConfig: { menuItemId: "cli-shell", mode: "command" }, updatedAt: 999 },
      // Bot brain sessions are excluded
      { id: "s6", cwd: "D:\\code\\other-app", agentKind: "lyra", model: "codebuddy/deepseek-v4.1-flash", botBrain: true, updatedAt: 1000 },
      // Other app uses Claude
      { id: "s7", cwd: "D:\\code\\other-app", agentKind: "lyra", model: "anthropic/claude-sonnet-4-6", updatedAt: 600 },
    ],
  });

  const forNova = inferWorkExecutor(ctx, "D:\\code\\nova-client-master");
  assert.equal(forNova?.terminalMenuId, "cli-codex");
  assert.equal(forNova?.reason, "project_history");

  const forOther = inferWorkExecutor(ctx, "D:\\code\\other-app");
  assert.equal(forOther?.model, "anthropic/claude-sonnet-4-6");
  assert.equal(forOther?.reason, "project_history");

  // Brand-new project with no project history falls back to global history habit (Codex)
  const forBrandNew = inferWorkExecutor(ctx, "D:\\code\\brand-new");
  assert.equal(forBrandNew?.terminalMenuId, "cli-codex");
  assert.equal(forBrandNew?.reason, "global_history");
});

test("cwd inference uses explicit mention, memory paths, and non-scratch recent sessions", () => {
  const ctx = baseCtx({
    input: "检查一下其他项目的构建脚本",
    sessions: [
      { id: "sc", cwd: "C:\\Users\\me\\.nova\\scratch\\tmp1", updatedAt: 2000 },
      { id: "real", cwd: "D:\\code\\nova-client-master", updatedAt: 1000 },
    ],
  });
  // Skips scratch folder in favor of real project session
  assert.equal(inferWorkCwd(ctx), "D:\\code\\nova-client-master");

  // Matches project mention in input
  assert.equal(inferWorkCwd({ ...ctx, input: "帮我看下 other-app 的配置" }), "D:\\code\\other-app");

  // Uses explicit path in Bot memory when input doesn't name a project
  const memCtx = baseCtx({
    input: "帮我跑一下单测",
    sessions: [],
    projects: [],
    memory: [
      { key: "主工作目录", scope: "", kind: "fact", value: "平时主要在 D:\\work\\billing-service 开发", source: "m1", version: 1, createdAt: 1, updatedAt: 10 },
    ],
  });
  assert.equal(inferWorkCwd(memCtx), "D:\\work\\billing-service");
});

test("simpleMode enforces managed target and read-only tool classifier blocks mutations", () => {
  const simple = inferWorkExecutor(baseCtx({
    simpleMode: true,
    simpleTarget: { agentKind: "lyra", model: "managed/default" },
    input: "用 codex 帮我改代码",
  }));
  assert.equal(simple?.model, "managed/default");
  assert.equal(simple?.simple, true);
  assert.equal(simple?.terminalMenuId, undefined);

  assert.equal(isReadOnlyToolItem({ kind: "read", title: "Lyra / read" }), true);
  assert.equal(isReadOnlyToolItem({ kind: "search", title: "Lyra / grep" }), true);
  assert.equal(isReadOnlyToolItem({ kind: "execute", title: "bash", rawInput: { command: "Get-ChildItem D:\\" } }), true);
  assert.equal(isReadOnlyToolItem({ kind: "execute", title: "bash", rawInput: { command: "git status && rg foo" } }), true);

  assert.equal(isReadOnlyToolItem({ kind: "edit", title: "Lyra / edit" }), false);
  assert.equal(isReadOnlyToolItem({ kind: "execute", title: "bash", rawInput: { command: "rm -rf dist" } }), false);
  assert.equal(isReadOnlyToolItem({ kind: "execute", title: "bash", rawInput: { command: "git commit -m fix" } }), false);
  assert.equal(isReadOnlyToolItem({ kind: "execute", title: "bash", rawInput: { command: "echo hi > a.txt" } }), false);

  const clues = extractReadOnlyClues([
    { kind: "read", title: "read Cargo.toml", status: "completed", content: [{ text: "name = nova" }] },
    { kind: "read", title: "read .env", status: "completed", content: [{ text: "API_KEY=sk-1234567890abcdef1234567890" }] },
    { kind: "edit", title: "edit foo.rs", status: "completed", content: [{ text: "mutated" }] },
  ]);
  assert.match(clues, /read Cargo\.toml/);
  assert.match(clues, /name = nova/);
  assert.doesNotMatch(clues, /sk-1234567890/);
  assert.doesNotMatch(clues, /mutated/);
});

test("a new step keeps a valid executor but an explicit change follows project preset history", () => {
  const project = "/projects/app";
  const alternate = { ...cliItems[1], id: "agy-work", name: "Work" };
  const previous = { id: "one", terminal: "codex", menuId: "cli-codex", target: {agentKind:"lyra",model:"gpt-5.4"} };
  const ctx = baseCtx({
    input: "再查一下",
    terminalMenuItems: [...cliItems, alternate],
    sessions: [
      { id: "elsewhere", cwd: "/projects/docs", updatedAt: 10, terminalThread: true, terminalConfig: {mode:"antigravity", menuItemId:"cli-agy"} },
      { id: "here", cwd: project, updatedAt: 5, terminalThread: true, terminalConfig: {mode:"antigravity", menuItemId:"agy-work"} },
    ],
  });
  assert.equal(inferWorkExecutor(ctx, project, previous).terminalMenuId, "cli-codex");
  assert.equal(inferWorkExecutor({...ctx,input:"用反重力cli做，再查一下"}, project, previous).terminalMenuId, "agy-work");
  assert.equal(inferWorkExecutor(ctx, project, {...previous,menuId:"retired"}).terminalMenuId, "agy-work");
});

test("Antigravity CLI resolves account/model from recent habits and asks user when ambiguous", () => {
  const accounts = [
    { id: "acc-work", label: "工作号", email: "work@example.com" },
    { id: "acc-personal", label: "个人号", email: "me@example.com" },
  ];
  const agyModels = [
    { value: "gemini-3-pro", name: "Gemini 3 Pro" },
    { value: "claude-opus-4-6", name: "Claude Opus 4.6" },
  ];
  const project = "D:\\code\\nova-client-master";

  // 1. Multiple Antigravity presets with no history -> must ask instead of blindly picking presets[0]
  const multiPresets = [
    { id: "agy-a", name: "反重力 Work", mode: "antigravity", agyAccountId: "acc-work", model: "gemini-3-pro", command: "", shell: "", args: [] },
    { id: "agy-b", name: "反重力 Personal", mode: "antigravity", agyAccountId: "acc-personal", model: "claude-opus-4-6", command: "", shell: "", args: [] },
  ];
  const ambiguousPreset = resolveRequestedExecutor(baseCtx({
    input: "用反重力cli查",
    terminalMenuItems: [...cliItems.filter(c => c.mode !== "antigravity"), ...multiPresets],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [],
  }), project);
  assert.equal(ambiguousPreset.executor, undefined);
  assert.equal(ambiguousPreset.ambiguity?.kind, "antigravity_preset");
  assert.equal(ambiguousPreset.ambiguity?.options.length, 2);

  // Clicking one of the generated options immediately resolves cleanly to that exact preset
  const pickedOption = resolveRequestedExecutor(baseCtx({
    input: ambiguousPreset.ambiguity.options[1],
    terminalMenuItems: [...cliItems.filter(c => c.mode !== "antigravity"), ...multiPresets],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [],
  }), project);
  assert.equal(pickedOption.ambiguity, undefined);
  assert.equal(pickedOption.executor?.terminalMenuId, "agy-b");

  // 2. Recent project Antigravity habit matched by agyAccountId + model (even without menuItemId) resolves automatically
  const byHabit = resolveRequestedExecutor(baseCtx({
    input: "用反重力cli查",
    terminalMenuItems: [...cliItems.filter(c => c.mode !== "antigravity"), ...multiPresets],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [
      { id: "h1", cwd: project, updatedAt: 2000, terminalThread: true, terminalConfig: { mode: "antigravity", agyAccountId: "acc-personal", model: "claude-opus-4-6" } },
    ],
  }), project);
  assert.equal(byHabit.ambiguity, undefined);
  assert.equal(byHabit.executor?.terminalMenuId, "agy-b");

  // 3. Single flexible Antigravity preset (blank account & model):
  //    a) with recent sessions -> inherits habitual account & model
  const flexHabit = resolveRequestedExecutor(baseCtx({
    input: "用反重力cli查",
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [
      { id: "f1", cwd: project, updatedAt: 3000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "cli-agy", agyAccountId: "acc-work", model: "gemini-3-pro" } },
    ],
  }), project);
  assert.equal(flexHabit.ambiguity, undefined);
  assert.equal(flexHabit.executor?.terminalMenuId, "cli-agy");
  assert.equal(flexHabit.executor?.agyAccountId, "acc-work");
  assert.equal(flexHabit.executor?.model, "gemini-3-pro");

  //    b) with multiple accounts and NO history -> asks user which account to use
  const flexAsk = resolveRequestedExecutor(baseCtx({
    input: "用反重力cli查",
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [],
  }), project);
  assert.equal(flexAsk.executor, undefined);
  assert.equal(flexAsk.ambiguity?.kind, "antigravity_account");
  assert.equal(flexAsk.ambiguity?.options.length, 2);

  //    c) user clicks one of the account options -> selects that account cleanly
  const flexChosen = resolveRequestedExecutor(baseCtx({
    input: flexAsk.ambiguity.options[0],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [],
  }), project);
  assert.equal(flexChosen.ambiguity, undefined);
  assert.equal(flexChosen.executor?.terminalMenuId, "cli-agy");
  assert.equal(flexChosen.executor?.agyAccountId, "acc-work");

  // 4. Zero Antigravity presets configured -> reports missing preset instead of silently running Lyra
  const missingPreset = resolveRequestedExecutor(baseCtx({
    input: "用反重力cli查",
    terminalMenuItems: cliItems.filter(c => c.mode !== "antigravity"),
  }), project);
  assert.equal(missingPreset.executor, undefined);
  assert.equal(missingPreset.ambiguity?.kind, "antigravity_missing");
});
