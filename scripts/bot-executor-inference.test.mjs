import test from "node:test";
import assert from "node:assert/strict";
import { capture } from "../src/bots/memory.ts";
import { newBot } from "../src/bots/conversation.ts";
import { matchesAgyModel } from "../src/agyModel.ts";
import {
  agyContinuation,
  excludesAntigravity,
  extractReadOnlyClues,
  inferWorkCwd,
  inferWorkExecutor,
  isReadOnlyToolItem,
  resolveExecutorHint,
  resolveRequestedExecutor,
  resolveWorkExecutor,
  summarizeLyraModelsForPrompt,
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

test("unknown providers, opaque IDs and new strengths come entirely from the CLI catalog", () => {
  const task = {id:"one",terminal:"antigravity",target:{model:"private/old@1"}};
  const levels = [{value:"sprint",name:"飞速"},{value:"steady",name:"常规"}];
  const models = [
    {value:"private/old@1", name:"Older (飞速)"},
    {value:"vendor/alpha:17@c", name:"Bright Comet (常规)"},
    {value:"vendor/omega:48@f", name:"Bright Comet (飞速)"},
    {value:"k2-2029", name:"秋水"},
    {value:"odd-8", name:"Version Eight"},
    {value:"odd-9", name:"Version Nine"},
  ];
  const source = {configOptions:[{id:"model",options:models},{id:"thought_level",options:levels}]};
  const pick = (input,hint)=>agyContinuation(baseCtx({input,antigravityModels:models,antigravityLevels:levels}),task,hint);
  assert.deepEqual(pick("用 Comet 继续"),{model:models[2].value,only:false});
  assert.deepEqual(pick("切换到 Bright Comet (常规)"),{model:models[1].value,only:true});
  assert.deepEqual(pick("切到 vendor/alpha:17@c"),{model:models[1].value,only:true});
  assert.deepEqual(pick("用秋水继续"),{model:models[3].value,only:false});
  assert.deepEqual(pick("接下来这轮交由秋水完成",models[3].value),{model:models[3].value,only:false});
  assert.equal(pick("接着检查日志",models[3].value),undefined);
  assert.equal(pick("换成 Version").ambiguity.options.length,2);
  assert.equal(matchesAgyModel(models[2].value,"Bright Comet (飞速)",source),true);
  assert.equal(matchesAgyModel(models[2].value,"Bright Comet (常规)",source),false);
  assert.equal(matchesAgyModel("k2-2029","秋水 (飞速)",source),true);
  assert.equal(matchesAgyModel("k2-2029","秋水 (High)",source),false);
  models.push({value:"k4",name:"秋水"});
  assert.equal(matchesAgyModel("k2-2029","秋水",source),false);
  assert.equal(pick("换成秋水").ambiguity.options.length,2);
});

test("same-session Antigravity requests follow the live effort, explicit slug and account", () => {
  const task = {id:"one", terminal:"antigravity", menuId:"a", agyAccountId:"alice",
    target:{model:"gemini-4-helium-xhigh"}};
  const ctx = baseCtx({
    sessions:[{id:"one",terminalConfig:{mode:"antigravity",model:"gemini-4-helium-high",agyAccountId:"alice"}}],
    terminalMenuItems:[
      {id:"a",name:"账户 H",mode:"antigravity",model:"gemini-4-helium-high",agyAccountId:"alice"},
      {id:"b",name:"账户 N",mode:"antigravity",model:"gemini-4-neon-xhigh",agyAccountId:"alice"},
      {id:"c",name:"其他账户",mode:"antigravity",model:"gemini-4-neon-xhigh",agyAccountId:"bob"},
    ],
    antigravityModels:["gemini-4-neon-high","gemini-4-neon-xhigh"].map(value=>({value})),
    antigravityLevels:["high","xhigh"].map(value=>({value})),
  });
  const pick = (input, extras={})=>agyContinuation({...ctx,input,...extras},task);
  assert.deepEqual(pick("用Neon继续干活"),{model:"gemini-4-neon-high",only:false});
  assert.deepEqual(pick("用 Neon 继续，不要修改测试"),{model:"gemini-4-neon-high",only:false});
  assert.deepEqual(pick("切换模型到 Neon"),{model:"gemini-4-neon-high",only:true});
  assert.deepEqual(pick("换成 neon xhigh"),{model:"gemini-4-neon-xhigh",only:true});
  assert.deepEqual(pick("切到 gemini-4-neon-xhigh"),{model:"gemini-4-neon-xhigh",only:true});
  assert.deepEqual(pick("用账户 N 继续"),{model:"gemini-4-neon-xhigh",only:false});
  assert.deepEqual(pick("切到 Neon",{sessions:[]}),{model:"gemini-4-neon-xhigh",only:true});
  const unknown = agyContinuation({...ctx,sessions:[],input:"用Neon继续"}, {...task,target:{model:""}});
  assert.equal(unknown.ambiguity.options.length,2);
  for (const input of ["不要换成Neon","先别切换模型到 Neon","能换成Neon吗？","用其他账户 Neon 继续","新开会话用Neon","对比Helium和Neon","切到 neon ultra"]) {
    assert.equal(pick(input),undefined,input);
  }
  assert.equal(pick("切到 Neon",{simpleMode:true}),undefined);
  assert.equal(agyContinuation({...ctx,input:"切到 Neon"},{...task,terminal:"codex"}),undefined);
});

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

test("a scoped default wins over Antigravity history and guessed hints but not the user's explicit executor", () => {
  const bot = newBot({remember:true});
  const model = "test/deepseek-v4.1-flash-1214/variant/high";
  capture(bot, "涉及到git的操作，一般用deepseek-v4.1-flash-1214做", "remember");
  const cwd = "/projects/example";
  const old = {id:"prev",title:"统计今日提交代码量",target:{agentKind:"lyra",model:""},terminal:"antigravity",menuId:"cli-agy"};
  const ctx = baseCtx({
    memory: bot.memory,
    availableModels: [...availableModels, {value:model}],
    sessions: [{id:old.id,cwd,terminalThread:true,terminalConfig:{mode:"antigravity",menuItemId:"cli-agy"}}],
  });
  for (const input of ["查查看我今天一共提交了多少代码","统计各仓库提交行数","git log","查看未提交的改动","列出分支"]) {
    const {executor} = resolveWorkExecutor({...ctx,input},cwd,undefined,"反重力");
    assert.equal(executor.model,model,input);
    assert.equal(executor.reason,"memory");
  }
  assert.equal(resolveWorkExecutor({...ctx,input:"再查一下"},cwd,old).executor.model,model);
  assert.equal(resolveWorkExecutor({...ctx,input:"这次用 Codex 查 git log"},cwd).executor.terminalMenuId,"cli-codex");
  for (const input of ["提交表单","查看代码","看下 digital 登录页"]) {
    assert.equal(resolveWorkExecutor({...ctx,input},cwd).executor.terminalMenuId,"cli-agy",input);
  }
  assert.equal(resolveWorkExecutor({...ctx,input:"查 Git 提交",availableModels},cwd).ambiguity.kind,"executor_unmatched");
  capture(bot, "涉及查询的任务，都用42T组做", "preset");
  const withPreset = {...ctx,terminalMenuItems:[...cliItems,{id:"other",mode:"antigravity",name:"42 T组"}]};
  assert.equal(resolveWorkExecutor({...withPreset,input:"统计本周反馈条数"},cwd).executor.terminalMenuId,"other");
  const active = {id:"ongoing",title:"统计提交量",target:{agentKind:"lyra",model}};
  assert.equal(resolveWorkExecutor({...withPreset,input:"只统计两个仓库"},cwd,active).executor.model,model);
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

test("Antigravity preset & account mentions in input, memory, clarification, and continuation never silently pick the wrong account", () => {
  const accounts = [
    { id: "acc-119", label: "llyb119", email: "llyb119@gmail.com" },
    { id: "acc-120", label: "llyb120", email: "llyb120@gmail.com" },
    { id: "acc-aj", label: "allisonzhao123", email: "allisonzhao123@gmail.com" },
    { id: "acc-bin", label: "bin045454", email: "bin045454@gmail.com" },
  ];
  const presets = [
    { id: "p-119n", name: "119 N哥", mode: "antigravity", agyAccountId: "acc-119", model: "gemini-4-neon-high", command: "", shell: "", args: [] },
    { id: "p-120n", name: "120 N哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh", command: "", shell: "", args: [] },
    { id: "p-120h", name: "120 H哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-helium-high", command: "", shell: "", args: [] },
    { id: "p-aj", name: "aj", mode: "antigravity", agyAccountId: "acc-aj", model: "gemini-4-neon-xhigh", command: "", shell: "", args: [] },
  ];
  const agyModels = [
    { value: "gemini-4-neon-high", name: "Gemini Neon (High)" },
    { value: "gemini-4-neon-xhigh", name: "Gemini Neon (XHigh)" },
    { value: "gemini-helium-high", name: "Gemini Helium (High)" },
  ];
  const project = "D:\\code\\nova-client-master";
  const sessionsWith120Habit = [
    { id: "s-1", cwd: project, updatedAt: 5000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "p-120n", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh" } },
    { id: "s-2", cwd: project, updatedAt: 4000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "p-120n", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh" } },
  ];

  // 1. Memory naming a later preset ("aj" / "120 N哥") must NOT be hijacked by presets[0] ("119 N哥") via generic "反重力" alias
  const memAj = resolveWorkExecutor(baseCtx({
    input: "帮我查一下路由代码",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
    memory: [
      { key: "反重力偏好", scope: "", kind: "preference", value: "反重力用 aj", source: "u1", version: 1, createdAt: 1, updatedAt: 500 },
    ],
  }), project);
  assert.equal(memAj.ambiguity, undefined);
  assert.equal(memAj.executor?.terminalMenuId, "p-aj");
  assert.equal(memAj.executor?.reason, "memory");

  // 2. Memory naming an account shared by multiple presets (llyb120 -> 120 N哥 + 120 H哥) narrows by model or project habit, never falls outside llyb120
  const mem120Model = resolveWorkExecutor(baseCtx({
    input: "帮我查一下构建脚本",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
    memory: [
      { key: "反重力账号", scope: "", kind: "preference", value: "反重力用 llyb120，模型用 gemini-helium-high", source: "u2", version: 1, createdAt: 1, updatedAt: 600 },
    ],
  }), project);
  assert.equal(mem120Model.executor?.terminalMenuId, "p-120h");

  // 3. Direct account mention WITHOUT saying "反重力" (e.g. "用 llyb119 查", "这次用 allisonzhao123", "用119N哥查")
  const byAccNoAgy = resolveRequestedExecutor(baseCtx({
    input: "用 llyb119 帮我查一下日志",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(byAccNoAgy.executor?.terminalMenuId, "p-119n");

  const byCompactPreset = resolveRequestedExecutor(baseCtx({
    input: "这次用119N哥",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(byCompactPreset.executor?.terminalMenuId, "p-119n");

  const byAjNoVerb = resolveRequestedExecutor(baseCtx({
    input: "这次用 aj",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(byAjNoVerb.executor?.terminalMenuId, "p-aj");

  // Negation must NOT trigger a preset switch
  const negated = resolveRequestedExecutor(baseCtx({
    input: "不要用 119 N哥",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(negated.executor, undefined);

  // 4. Bare reply to a clarification card ("aj" or "llyb119") resolves immediately when allowBare=true
  const barePreset = resolveRequestedExecutor(baseCtx({
    input: "119 N哥",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
  }), project, { allowBare: true });
  assert.equal(barePreset.executor?.terminalMenuId, "p-119n");

  const bareAccount = resolveRequestedExecutor(baseCtx({
    input: "allisonzhao123",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
  }), project, { allowBare: true });
  assert.equal(bareAccount.executor?.terminalMenuId, "p-aj");

  // 5. Explicit account NOT bound to any pinned preset (bin045454):
  //    a) Without any flexible preset -> must NOT silently launch 120 N哥; returns antigravity_account_unbound
  const unbound = resolveRequestedExecutor(baseCtx({
    input: "用 bin045454 账号帮我查一下",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(unbound.executor, undefined);
  assert.equal(unbound.ambiguity?.kind, "antigravity_account_unbound");
  assert.match(unbound.ambiguity?.question ?? "", /bin045454/);
  assert.equal(unbound.ambiguity?.options.length, 4);

  //    b) Also in Bot memory -> surfaces unbound ambiguity instead of silently falling back to 120 N哥
  const unboundMem = resolveWorkExecutor(baseCtx({
    input: "帮我查一下代码",
    terminalMenuItems: presets,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
    memory: [
      { key: "反重力账号", scope: "", kind: "preference", value: "反重力账号用 bin045454", source: "u3", version: 1, createdAt: 1, updatedAt: 700 },
    ],
  }), project);
  assert.equal(unboundMem.executor, undefined);
  assert.equal(unboundMem.ambiguity?.kind, "antigravity_account_unbound");

  //    c) When a flexible preset (blank agyAccountId) DOES exist alongside pinned presets -> picks flexible preset + bin045454!
  const withFlex = [
    ...presets,
    { id: "p-flex", name: "反重力通用", mode: "antigravity", model: "", command: "", shell: "", args: [] },
  ];
  const flexResolved = resolveRequestedExecutor(baseCtx({
    input: "用反重力 bin045454 查一下",
    terminalMenuItems: withFlex,
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: sessionsWith120Habit,
  }), project);
  assert.equal(flexResolved.ambiguity, undefined);
  assert.equal(flexResolved.executor?.terminalMenuId, "p-flex");
  assert.equal(flexResolved.executor?.agyAccountId, "acc-bin");

  //    d) Memory with a single flexible preset preserves agyAccountId
  const flexMem = resolveWorkExecutor(baseCtx({
    input: "帮我查一下单测",
    terminalMenuItems: [
      { id: "p-flex", name: "反重力通用", mode: "antigravity", model: "", command: "", shell: "", args: [] },
    ],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    memory: [
      { key: "反重力账号", scope: "", kind: "preference", value: "反重力用 bin045454", source: "u4", version: 1, createdAt: 1, updatedAt: 800 },
    ],
  }), project);
  assert.equal(flexMem.executor?.terminalMenuId, "p-flex");
  assert.equal(flexMem.executor?.agyAccountId, "acc-bin");
  assert.equal(flexMem.executor?.reason, "memory");

  //    e) Single pinned preset with conflicting explicit account -> must NOT silently launch wrong pinned account
  const singlePinnedConflict = resolveRequestedExecutor(baseCtx({
    input: "用反重力 llyb119 查一下",
    terminalMenuItems: [presets[1]], // only 120 N哥 (acc-120)
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
  }), project);
  assert.equal(singlePinnedConflict.executor, undefined);
  assert.equal(singlePinnedConflict.ambiguity?.kind, "antigravity_account_unbound");

  // 6. Continuing a previous task on a flexible Antigravity preset preserves agyAccountId & model
  const continued = inferWorkExecutor(baseCtx({
    input: "顺便跑下测试",
    terminalMenuItems: [
      { id: "p-flex", name: "反重力通用", mode: "antigravity", model: "", command: "", shell: "", args: [] },
    ],
    antigravityAccounts: accounts,
    antigravityModels: agyModels,
    sessions: [
      { id: "prev-1", cwd: project, updatedAt: 1000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "p-flex", agyAccountId: "acc-bin", model: "gemini-helium-high" } },
    ],
  }), project, {
    id: "prev-1",
    terminal: "antigravity",
    menuId: "p-flex",
    agyAccountId: "acc-bin",
    target: { agentKind: "lyra", model: "gemini-helium-high" },
  });
  assert.equal(continued?.terminalMenuId, "p-flex");
  assert.equal(continued?.agyAccountId, "acc-bin");
  assert.equal(continued?.model, "gemini-helium-high");

  // 7. Flexible preset with activeAntigravityAccountId and no history uses active account cleanly
  const activeFallback = resolveRequestedExecutor(baseCtx({
    input: "用反重力查一下",
    terminalMenuItems: [
      { id: "p-flex", name: "反重力通用", mode: "antigravity", model: "", command: "", shell: "", args: [] },
    ],
    antigravityAccounts: accounts,
    activeAntigravityAccountId: "acc-119",
    antigravityModels: agyModels,
    sessions: [],
  }), project);
  assert.equal(activeFallback.ambiguity, undefined);
  assert.equal(activeFallback.executor?.terminalMenuId, "p-flex");
  assert.equal(activeFallback.executor?.agyAccountId, "acc-119");
});

test("Lyra model matching supports spaces/hyphens, shorthand, provider/variant ranking, and generic Lyra cues", () => {
  const realModels = [
    { value: "codebuddy/deepseek-v4.1-flash/variant/high", name: "CodeBuddy / DeepSeek-V4.1-Flash · High" },
    { value: "opencode-go/deepseek-v4.1-flash/variant/high", name: "OpenCode Go / DeepSeek V4.1 Flash 1214 · High" },
    { value: "opendesign/deepseek-v4.1-flash-1214/variant/low", name: "OpenDesign / DeepSeek V4.1 Flash 1214 · Low" },
    { value: "opendesign/deepseek-v4.1-flash-1214/variant/high", name: "OpenDesign / DeepSeek V4.1 Flash 1214 · High" },
    { value: "梦嘉/deepseek-v4.1-flash/variant/high", name: "梦嘉 / DeepSeek V4.1 Flash · High" },
    { value: "梦嘉/deepseek-v4.1-flash-1214/variant/low", name: "梦嘉 / DeepSeek V4.1 Flash 1214 · Low" },
    { value: "梦嘉/deepseek-v4.1-flash-1214/variant/high", name: "梦嘉 / DeepSeek V4.1 Flash 1214 · High" },
    { value: "anthropic/claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
  ];
  const agyPresets = [
    { id: "p-120n", name: "120 N哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh", command: "", shell: "", args: [] },
    { id: "p-120h", name: "120 H哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-helium-high", command: "", shell: "", args: [] },
  ];
  const project = "D:\\code\\nova-client-master";
  const sessions = [
    { id: "agy-1", cwd: project, updatedAt: 9000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "p-120n", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh" } },
    { id: "lyra-1", cwd: project, updatedAt: 7000, agentKind: "lyra", model: "梦嘉/deepseek-v4.1-flash-1214/variant/high" },
    { id: "lyra-2", cwd: "D:\\code\\vega-master-dev", updatedAt: 6000, agentKind: "lyra", model: "梦嘉/deepseek-v4.1-flash-1214/variant/high" },
  ];
  const ctx = baseCtx({
    terminalMenuItems: agyPresets,
    availableModels: realModels,
    sessions,
    defaultLyraModel: "codebuddy/deepseek-v4.1-flash/variant/high",
  });

  // 1. Space-separated display name (without provider/variant) matches and ranks by Lyra habit ("梦嘉/.../high")
  const bySpaces = resolveRequestedExecutor({ ...ctx, input: "用deepseek v4.1 flash 1214" }, project);
  assert.equal(bySpaces.ambiguity, undefined);
  assert.equal(bySpaces.executor?.terminalMenuId, undefined);
  assert.equal(bySpaces.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");

  // 2. Compact shorthand ("dsv4.1f 1214") resolves cleanly both in input and executor_hint
  const byShorthand = resolveRequestedExecutor({ ...ctx, input: "涉及git的查询任务，都用dsv4.1f 1214" }, project);
  assert.equal(byShorthand.executor?.terminalMenuId, undefined);
  assert.equal(byShorthand.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");

  const byHint = resolveExecutorHint(ctx, "lyra 普通模型 deepseek v4.1 flash 1214", project);
  assert.equal(byHint.ambiguity, undefined);
  assert.equal(byHint.executor?.terminalMenuId, undefined);
  assert.equal(byHint.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");
  assert.equal(byHint.executor?.genericLyra, undefined);

  // 3. Explicit provider & variant override habit
  const byExplicitProv = resolveRequestedExecutor({ ...ctx, input: "用 opendesign deepseek v4.1 flash 1214 low" }, project);
  assert.equal(byExplicitProv.executor?.model, "opendesign/deepseek-v4.1-flash-1214/variant/low");

  // 4. Generic "not antigravity, use lyra ordinary model" selects habitual Lyra model (never Antigravity!)
  const byGenericLyra = resolveRequestedExecutor({ ...ctx, input: "不是反重力，是lyra的普通模型" }, project);
  assert.equal(byGenericLyra.ambiguity, undefined);
  assert.equal(byGenericLyra.executor?.terminalMenuId, undefined);
  assert.equal(byGenericLyra.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");
  assert.equal(byGenericLyra.executor?.genericLyra, true);
  assert.equal(excludesAntigravity("不是反重力，是lyra的普通模型"), true);

  // 5. Discussing lyra source code without an executor cue must NOT hijack history
  const lyraDiscussion = resolveRequestedExecutor({ ...ctx, input: "看看 lyra 的路由代码怎么写的" }, project);
  assert.equal(lyraDiscussion.executor, undefined);
  assert.equal(lyraDiscussion.ambiguity, undefined);
});

test("negated Antigravity mentions and descriptive fact memories never force Antigravity CLI", () => {
  const realModels = [
    { value: "梦嘉/deepseek-v4.1-flash-1214/variant/high", name: "梦嘉 / DeepSeek V4.1 Flash 1214 · High" },
    { value: "anthropic/claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
  ];
  const presets = [
    { id: "p-119n", name: "119 N哥", mode: "antigravity", agyAccountId: "acc-119", model: "gemini-4-neon-high", command: "", shell: "", args: [] },
    { id: "p-120n", name: "120 N哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh", command: "", shell: "", args: [] },
    { id: "p-120h", name: "120 H哥", mode: "antigravity", agyAccountId: "acc-120", model: "gemini-helium-high", command: "", shell: "", args: [] },
    { id: "p-aj", name: "aj", mode: "antigravity", agyAccountId: "acc-aj", model: "gemini-4-neon-xhigh", command: "", shell: "", args: [] },
  ];
  const project = "D:\\code\\nova-client-master";
  const agyOnlyHistory = [
    { id: "s1", cwd: project, updatedAt: 5000, terminalThread: true, terminalConfig: { mode: "antigravity", menuItemId: "p-120n", agyAccountId: "acc-120", model: "gemini-4-neon-xhigh" } },
  ];

  // Exact reproduction: fact memories saying "不是反重力预设" / "反重力预设清单" must be ignored,
  // allowing the actual preference ("dsv4.1f 1214") to resolve to Lyra.
  const fromMemories = resolveWorkExecutor(baseCtx({
    input: "现在用它重跑 vega / nova 未提交统计（新建事项）",
    terminalMenuItems: presets,
    availableModels: realModels,
    sessions: agyOnlyHistory,
    defaultLyraModel: "梦嘉/deepseek-v4.1-flash-1214/variant/high",
    memory: [
      { key: "git查询执行器", scope: "", kind: "preference", value: "涉及git的查询任务使用dsv4.1f 1214", source: "m1", version: 5, createdAt: 1, updatedAt: 100 },
      { key: "反重力预设清单", scope: "", kind: "fact", value: "可用预设含119 N哥、120 N哥、120 H哥、aj、Devin；无dsv4.1f 1214", source: "m2", version: 6, createdAt: 1, updatedAt: 200 },
      { key: "常用模型来源", scope: "", kind: "fact", value: "dsv4.1f 1214 是 lyra 里的普通模型（DeepSeek V4.1 Flash），不是反重力预设", source: "m3", version: 7, createdAt: 1, updatedAt: 300 },
    ],
  }), project);
  assert.equal(fromMemories.ambiguity, undefined);
  assert.equal(fromMemories.executor?.terminalMenuId, undefined);
  assert.equal(fromMemories.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");
  assert.equal(fromMemories.executor?.reason, "memory");

  // Even a preference memory that negates Antigravity must NOT trigger Antigravity
  const negatedPref = resolveWorkExecutor(baseCtx({
    input: "帮我查一下接口",
    terminalMenuItems: presets,
    availableModels: realModels,
    sessions: agyOnlyHistory,
    memory: [
      { key: "执行器偏好", scope: "", kind: "preference", value: "以后不要用反重力，改用 Claude Sonnet 4.6", source: "m4", version: 8, createdAt: 1, updatedAt: 400 },
    ],
  }), project);
  assert.equal(negatedPref.executor?.terminalMenuId, undefined);
  assert.equal(negatedPref.executor?.model, "anthropic/claude-sonnet-4-6");

  // Explicit Antigravity exclusion in input bypasses previous Antigravity task, history, and CLI brain -> falls back to Lyra
  const prevAgyTask = {
    id: "prev-agy",
    terminal: "antigravity",
    menuId: "p-120n",
    agyAccountId: "acc-120",
    target: { agentKind: "lyra", model: "gemini-4-neon-xhigh" },
  };
  const excluded = resolveWorkExecutor(baseCtx({
    input: "不要用反重力，重新统计一遍",
    terminalMenuItems: presets,
    availableModels: realModels,
    sessions: agyOnlyHistory,
    botBrain: { mode: "cli", profile: { terminalMenuId: "p-120h", agentKind: "lyra", model: "gemini-helium-high", cwd: "", freshScratch: true, mode: "build", quote: "", reasoningEffort: "", roam: null } },
    defaultLyraModel: "梦嘉/deepseek-v4.1-flash-1214/variant/high",
  }), project, prevAgyTask);
  assert.equal(excluded.executor?.terminalMenuId, undefined);
  assert.equal(excluded.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");
});

test("unmatched explicit executor_hint asks for clarification instead of silently falling back to Antigravity", () => {
  const realModels = [
    { value: "梦嘉/deepseek-v4.1-flash-1214/variant/high", name: "梦嘉 / DeepSeek V4.1 Flash 1214 · High" },
    { value: "梦嘉/deepseek-v4.1-flash-1214/variant/low", name: "梦嘉 / DeepSeek V4.1 Flash 1214 · Low" },
    { value: "anthropic/claude-sonnet-4-6", name: "Claude Sonnet 4.6" },
  ];
  const ctx = baseCtx({
    availableModels: realModels,
    defaultLyraModel: "梦嘉/deepseek-v4.1-flash-1214/variant/high",
  });

  const unmatched = resolveExecutorHint(ctx, "qwen-99-ultra", "D:\\code\\nova-client-master");
  assert.equal(unmatched.executor, undefined);
  assert.equal(unmatched.ambiguity?.kind, "executor_unmatched");
  assert.match(unmatched.ambiguity?.question ?? "", /qwen-99-ultra/);
  assert.ok((unmatched.ambiguity?.options.length ?? 0) >= 2);

  // Clicking the first offered Lyra option resolves cleanly back to that exact model
  const clicked = resolveRequestedExecutor({ ...ctx, input: unmatched.ambiguity.options[0] }, "D:\\code\\nova-client-master", { allowBare: true });
  assert.equal(clicked.ambiguity, undefined);
  assert.equal(clicked.executor?.terminalMenuId, undefined);
  assert.equal(clicked.executor?.model, "梦嘉/deepseek-v4.1-flash-1214/variant/high");

  // Generic hints like "默认" / "auto" stay non-blocking
  assert.deepEqual(resolveExecutorHint(ctx, "默认"), {});
  assert.deepEqual(resolveExecutorHint(ctx, "auto"), {});

  // Prompt summary deduplicates effort variants and prioritizes favorites & recent Lyra sessions
  const summary = summarizeLyraModelsForPrompt(realModels, {
    favorites: ["lyra:anthropic/claude-sonnet-4-6"],
    defaultModel: "梦嘉/deepseek-v4.1-flash-1214/variant/high",
    limit: 5,
  });
  assert.equal(summary.length, 2);
  assert.match(summary[0], /Claude Sonnet 4\.6/);
  assert.match(summary[1], /梦嘉 \/ DeepSeek V4\.1 Flash 1214/);
});

test("a second opinion excludes the previous model and its variants before consulting project history", () => {
  const previous={id:"a",target:{agentKind:"lyra",model:"openai/gpt-5.4/variant/high"}};
  const cwd="/app";
  const ctx=baseCtx({input:"用另一个模型再查一下",sessions:[
    {id:"s1",cwd,agentKind:"lyra",model:"openai/gpt-5.4",updatedAt:300},
    {id:"s2",cwd,agentKind:"lyra",model:"anthropic/claude-sonnet-4-6",updatedAt:100},
  ]});
  assert.equal(resolveWorkExecutor(ctx,cwd,previous).executor.model,"anthropic/claude-sonnet-4-6");
  const only={...ctx,availableModels:[availableModels[2],{value:"openai/gpt-5.4/variant/low"}]};
  assert.ok(resolveWorkExecutor(only,cwd,previous).ambiguity);
  assert.equal(resolveWorkExecutor({...ctx,input:"不要换一个模型"},cwd,previous).executor.model,previous.target.model);
});
