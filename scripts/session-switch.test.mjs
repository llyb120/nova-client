import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { transformSync } from "esbuild";
import ts from "typescript";
import { createEffect, createMemo, createRoot, createSignal, createStore, flush, onFlush, reconcile } from "@solidjs/signals";
import { chapterForThread, drawChapter } from "../src/fateSession.ts";
import { taskChains } from "../src/taskChains.ts";
import { splitEffort } from "../src/modelEfforts.ts";

const store = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8");
const js = (source) => transformSync(source, { loader: "ts", target: "esnext" }).code;

// Composer 和 ChatView 通过当前分屏的访问器读取会话数据。使用真实实现，保留 Solid 依赖跟踪。
const paneSetup = js(store.slice(store.indexOf("export function createThreadViewAccessor("),
  store.indexOf("export function threadCwdOf(")).replace("export ", "") + `
  const threadId = () => state.currentId;
  const view = createThreadViewAccessor(threadId);
`);

test("Fate 新会话按权重抽取，连续不重复，旧会话稳定映射", () => {
  let seed = 0x2026;
  const random = () => ((seed = (Math.imul(1664525, seed) + 1013904223) >>> 0) / 2 ** 32);
  let previous = null;
  const counts = [0, 0, 0, 0, 0];
  for (let n = 0; n < 100000; n++) {
    const next = drawChapter(previous, random);
    assert.notEqual(next, previous);
    counts[next]++;
    previous = next;
  }
  for (const [i, count] of counts.entries()) assert.ok(Math.abs(count - (i === 4 ? 12000 : 22000)) < 500);
  assert.equal(chapterForThread("old-thread"), chapterForThread("old-thread"));
});

test("worktree 首条提示词按创建结果路由，不因后台建树失败发到源目录", async () => {
  const start = store.slice(store.indexOf("export async function createThread("), store.indexOf("export async function createTerminalThread("));
  const pending = store.slice(store.indexOf("const pendingWorktreePrompts ="), store.indexOf("export async function sendPromptTo("));
  const branch = { repo: "repo", path: "linked", branch: "topic" };
  for (const [worktree, cwd, latestWorktree, latestCwd, expectedCwd] of [
    [undefined, "repo", undefined, "repo", "repo"],
    [branch, "linked", branch, "linked", "linked"],
    [branch, "repo", undefined, "repo", undefined],
  ]) {
    const sent = [];
    const noop = () => {};
    const thread = { id: "session", cwd, worktree, agentKind: "lyra" };
    const bound = [];
    const deps = {
      state: { fateChapter: 3 },
      rememberChapter: (id, chapter) => bound.push([id, chapter]),
      api: {
        createThread: async () => thread,
        getThread: async () => ({ ...thread, cwd: latestCwd, worktree: latestWorktree }),
      },
      isSupportedAgentKind: () => true,
      rememberThreadSnapshot: noop, applyPendingPreset: noop, reportActivity: noop,
      lastUsed: { setMode: noop, setReasoningEffort: noop },
      flush: fn => fn(), setState: fn => fn({ running: {} }),
      refreshThreads: noop, refreshProjects: noop, ensureModelOptions: noop,
      sendPromptTo: async (id, text, images) => sent.push({ id, text, images, cwd: latestCwd }),
      createdThreadPaneBridge: null,
      threadMetaFromThread: (t, running = false) => ({ ...t, running }),
      setPaneThreads: noop,
      buildPaneViewFromThread: (t) => ({ ...t, items: t.items ?? [] }),
    };
    const createThread = new Function(...Object.keys(deps), `let openThreadRequest = 0; ${js(`${start.replace("export ", "")}\n${pending}`)}; return createThread;`)(...Object.values(deps));
    const draft = { text: "one prompt", images: [] };
    await createThread("repo", "lyra", "", "build", "", false, true, "", "topic", draft);
    await new Promise(setImmediate);
    assert.deepEqual(bound, [["session", 3]]);
    assert.deepEqual(sent, expectedCwd ? [{ id: "session", ...draft, cwd: expectedCwd }] : []);
  }
});

test("Composer 带上下文用量重新挂载时先初始化模型依赖，保留本地和漫游用量更新", () => {
  const file = ts.createSourceFile("Composer.tsx", readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const component = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "Composer");
  const names = new Set(["contextUsage", "isGuest", "usesPeerModels", "guestModels", "guestModelSource"]);
  // Keep source declaration order: evaluating the memo before its dependencies caused REACTIVITY_HALTED.
  const declarations = component.body.statements.filter(node => ts.isVariableStatement(node)
    && node.declarationList.declarations.some(declaration => names.has(declaration.name.getText(file))));
  assert.equal(declarations.length, names.size);
  const mount = new Function("createMemo", "state", "shownModel", "modelChoices", "splitEffort", `${paneSetup}\n${js(declarations.map(node => node.getText(file)).join("\n"))}; return contextUsage;`);
  const options = limit => ({ configOptions: [{ id: "model", options: [{ value: "model", _meta: { contextWindow: limit } }] }] });
  for (const guest of [false, true]) for (const used of [null, 0, 128000]) {
    const [state, setState] = createStore({
      currentId: "thread", agentKind: "lyra", roamingPeer: guest ? "peer" : null,
      threads: [{ id: "thread", roamingRole: guest ? "guest" : null }],
      items: [{ type: "turn", contextTokens: used }], liveUsage: null,
      modelOptions: { lyra: options(1000000) }, peerModels: { peer: { options: { lyra: options(2000000) } } },
    });
    const limit = guest ? 2000000 : 1000000;
    for (let visit = 0; visit < 2; visit++) {
      let dispose;
      try {
        const usage = createRoot(cleanup => {
          dispose = cleanup;
          return mount(createMemo, state, () => "model", (kind, source) =>
            (source === undefined ? state.modelOptions[kind] : source)?.configOptions[0].options ?? [], splitEffort);
        });
        assert.deepEqual(usage(), { used, limit });
        setState(s => { s.liveUsage = { contextTokens: 256000 }; }); flush();
        assert.deepEqual(usage(), { used: 256000, limit });
        setState(s => { s.liveUsage = null; }); flush();
        assert.deepEqual(usage(), { used, limit });
      } finally { dispose?.(); }
    }
  }
});

test("Composer 上下文缺少用量或模型上限时仍可见，同模型不同档位共用上限", () => {
  const file = ts.createSourceFile("Composer.tsx", readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const component = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "Composer");
  const names = new Set(["contextUsage", "isGuest", "usesPeerModels", "guestModels", "guestModelSource"]);
  const declarations = component.body.statements.filter(node => ts.isVariableStatement(node)
    && node.declarationList.declarations.some(declaration => names.has(declaration.name.getText(file))));
  const mount = new Function("createMemo", "state", "shownModel", "modelChoices", "splitEffort", `${paneSetup}\n${js(declarations.map(node => node.getText(file)).join("\n"))}; return contextUsage;`);
  const state = { currentId: "thread", threads: [], agentKind: "lyra", items: [], liveUsage: null };
  let model = "provider/model/variant/high", choices = [];
  const usage = mount(fn => fn, state, () => model, () => choices, splitEffort);
  assert.deepEqual(usage(), { used: null, limit: null });
  state.liveUsage = { contextTokens: 1234 };
  assert.deepEqual(usage(), { used: 1234, limit: null }, "未知上限时不能隐藏已知用量");
  choices = [{ value: "provider/model/variant/low", _meta: { contextWindow: 128000 } }];
  assert.deepEqual(usage(), { used: 1234, limit: 128000 });
  choices = [{ value: "provider/other/variant/high", _meta: { contextWindow: 256000 } }];
  assert.deepEqual(usage(), { used: 1234, limit: null }, "不能借用其他模型的上限");
  model = "provider/model/variant/nested/variant/high";
  choices = [{ value: "provider/model/variant/other/variant/low", _meta: { contextWindow: 256000 } }];
  assert.deepEqual(usage(), { used: 1234, limit: null }, "模型 ID 内的 variant 路径不是强度档位");
});

test("会话标题每笔请求立即更新用量与费用，落库时只接替不叠加", async () => {
  const file = ts.createSourceFile("ChatView.tsx", readFileSync(new URL("../src/components/ChatView.tsx", import.meta.url), "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const format = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "fmtSessionCost");
  const component = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "ChatView");
  const names = new Set(["displayedItems", "tokenStats", "liveUsage", "totalTokens", "legacyPartsKey", "[legacyPrice, setLegacyPrice]", "sessionEstimate", "sessionCost"]);
  const declarations = component.body.statements.filter(node => (ts.isVariableStatement(node)
    && node.declarationList.declarations.some(declaration => names.has(declaration.name.getText(file))))
    || (ts.isExpressionStatement(node) && node.expression.getText(file).startsWith("createEffect(legacyPartsKey,")));
  assert.equal(declarations.length, names.size + 1);
  const mount = new Function("createMemo", "createSignal", "createEffect", "state", "previewItems", "api", "window",
    `${paneSetup}\n${js([format, ...declarations].map(node => node.getText(file)).join("\n"))}; return { totalTokens, sessionCost };`);
  const [state, setState] = createStore({ currentId: "first", model: "p/m", items: [{ type: "turn", totalTokens: 100, inputTokens: 90, outputTokens: 10 }], liveUsage: null });
  const [previewItems, setPreviewItems] = createSignal(null);
  const requests = [];
  const api = { priceSession: (model, parts) => new Promise(resolve => requests.push({ model, parts, resolve })) };
  let dispose;
  const badge = createRoot(cleanup => { dispose = cleanup; return mount(createMemo, createSignal, createEffect, state, previewItems, api, globalThis); });
  const check = (tokens, price) => assert.deepEqual([badge.totalTokens(), badge.sessionCost()], [tokens, price]);
  try {
    flush();
    assert.equal(requests.length, 1);
    requests[0].resolve(0.25); await Promise.resolve(); flush();
    check(100, "$0.2500");
    setState(s => { s.liveUsage = { totalTokens: 20, costUsd: 0.5 }; }); flush();
    check(120, "$0.7500");
    setState(s => { s.liveUsage = { totalTokens: 30, costUsd: 0.75, unknownRequests: 1 }; }); flush();
    check(130, "≥$1.00");
    setState(s => { s.items.push({ type: "turn", ...s.liveUsage }); s.liveUsage = null; }); flush();
    check(130, "≥$1.00");
    assert.equal(requests.length, 1, "live requests and persisted receipts must not reprice history");
    setPreviewItems([]); flush();
    check(0, null);
    setPreviewItems(null); flush();
    setState(s => { s.currentId = "other"; s.model = "p/n"; s.items = []; }); flush();
    check(0, null);
  } finally { dispose?.(); }
});

test("Composer 缓存命中率按当前会话累计，并随进行中用量更新", () => {
  const file = ts.createSourceFile("Composer.tsx", readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const component = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "Composer");
  const declaration = component.body.statements.find(node => ts.isVariableStatement(node)
    && node.declarationList.declarations.some(item => item.name.getText(file) === "cacheUsage"));
  const mount = new Function("createMemo", "state", "running", `${paneSetup}\n${js(declaration.getText(file))}; return cacheUsage;`);
  const [state, setState] = createStore({ running: false, items: [
    { type: "turn", inputTokens: 1000, cacheReadTokens: 500, cacheWriteTokens: 200 },
    { type: "turn", inputTokens: 100, cacheReadTokens: 90 },
  ], liveUsage: null });
  let dispose;
  const usage = createRoot(cleanup => { dispose = cleanup; return mount(createMemo, state, () => state.running); });
  try {
    const history = { input: 1100, read: 590, rate: "53.6" };
    assert.deepEqual(usage(), history, "按 token 加权，而不是对各轮命中率取平均");
    setState(s => {
      s.items[0].outputTokens = 20_000; s.items[0].totalTokens = 21_000;
      s.items[1].outputTokens = 5_000; s.items[1].totalTokens = 5_100;
    }); flush();
    assert.deepEqual(usage(), history, "输出和总 token 变化不降低输入缓存命中率");
    setState(s => { s.running = true; s.liveUsage = null; }); flush();
    assert.deepEqual(usage(), history, "本轮未上报时保留会话已累计用量");
    setState(s => { s.liveUsage = { inputTokens: 400, cacheReadTokens: 100, cacheWriteTokens: 40 }; }); flush();
    assert.deepEqual(usage(), { input: 1500, read: 690, rate: "46.0" }, "实时用量只加一次，输入已包含缓存读写");
    setState(s => { s.liveUsage.outputTokens = 90_000; s.liveUsage.totalTokens = 90_400; }); flush();
    assert.deepEqual(usage(), { input: 1500, read: 690, rate: "46.0" }, "进行中只生成输出不会改变输入缓存命中率");
    setState(s => { s.liveUsage = { inputTokens: 200, cacheReadTokens: 0 }; }); flush();
    assert.deepEqual(usage(), { input: 1300, read: 590, rate: "45.4" });
    setState(s => { s.liveUsage = { inputTokens: 100 }; }); flush();
    assert.deepEqual(usage(), { input: 1200, read: 590, rate: "49.2" }, "缺失缓存明细时输入仍计入、缓存读取按零计");
    for (const invalid of [
      { inputTokens: 0, cacheReadTokens: 0 }, { inputTokens: 100, cacheReadTokens: 101 },
      { inputTokens: 100, cacheReadTokens: -1 }, { inputTokens: Infinity, cacheReadTokens: 1 },
    ]) {
      setState(s => { s.liveUsage = invalid; }); flush();
      assert.deepEqual(usage(), history, "无效用量不能污染已累计结果");
    }
    setState(s => { s.liveUsage = { inputTokens: 400, cacheReadTokens: 100 }; }); flush();
    setState(s => { s.items.push({ type: "turn", inputTokens: 400, cacheReadTokens: 100 }); s.liveUsage = null; }); flush();
    assert.deepEqual(usage(), { input: 1500, read: 690, rate: "46.0" }, "轮次落定后不能重复计算实时用量");
    setState(s => { s.running = false; s.items.push({ type: "turn" }); }); flush();
    assert.deepEqual(usage(), { input: 1500, read: 690, rate: "46.0" }, "缺少用量的轮次不能清空此前统计");
    setState(s => { s.items = [{ type: "turn", inputTokens: 2000, cacheReadTokens: 100 }]; s.liveUsage = { inputTokens: 100, cacheReadTokens: 100 }; }); flush();
    assert.deepEqual(usage(), { input: 2000, read: 100, rate: "5.0" }, "切换会话后不混入旧会话或非运行状态的实时用量");
    setState(s => { s.items = [{ type: "turn", inputTokens: 100 }]; s.liveUsage = null; }); flush();
    assert.equal(usage(), null, "没有任何缓存明细时不虚报命中率");
    setState(s => { s.running = true; s.liveUsage = { inputTokens: 100, cacheReadTokens: 0 }; }); flush();
    assert.deepEqual(usage(), { input: 200, read: 0, rate: "0.0" });
  } finally { dispose(); }
});

test("Composer ignores retired statistics without changing ordinary session usage", () => {
  const source = readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8");
  assert.doesNotMatch(source, /InterleavedBadge|interleavedUsage/);
  assert.match(source, /cacheUsage/);
  assert.match(source, /contextUsage/);
});

test("Composer 缓存命中显示在速度之后，结束后仍显示会话累计", () => {
  const source = readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8");
  assert.match(source, /缓存命中率（当前会话累计）/);
  const file = ts.createSourceFile("Composer.tsx", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  let stats, hasUsage;
  const visit = node => {
    if (ts.isVariableDeclaration(node) && node.name.getText(file) === "hasUsage") hasUsage = node;

    if (ts.isJsxElement(node) && node.openingElement.attributes.properties.some(attr => attr.getText(file) === 'class="composer-run-stats"')) stats = node.parent;
    ts.forEachChild(node, visit);
  };
  visit(file);
  assert.ok(stats);
  assert.ok(hasUsage);
  const code = transformSync(`const ${hasUsage.getText(file)}; const view = ${stats.getText(file)};`, { loader: "tsx", jsxFactory: "h", jsxFragment: "Fragment", target: "esnext" }).code;
  const render = new Function("props", "h", "Show", "Fragment", "running", "contextUsage", "cacheUsage", "runElapsed", "tokenSpeed", "waitingForResults", "fmtTokens", "formatContextTokens", "historyCacheLabel", `${code}; return view;`);
  const h = (tag, props, ...children) => typeof tag === "function" ? tag({ ...props, children }) : children.join("");
  const Show = ({ when, children, fallback }) => when ? children.map(child => typeof child === "function" ? child(() => when) : child).join("") : fallback ?? "";
  for (const running of [true, false]) for (const used of [null, 0, 128000]) for (const limit of [null, 1000000]) for (const cached of [false, true]) {
    const usage = { used, limit };
    const cache = cached ? { input: 1000, read: 500, rate: "50.0" } : null;
    const context = `上下文 ${used ?? "—"}/${limit ?? "—"}`;
    for (const waiting of [false, true]) for (const total of [0, 120]) {
      const sessionUsage = { rawTokens: () => total, tokens: () => total, costText: () => " · $0.50", title: () => "会话用量" };
      const text = render({ sessionUsage }, h, Show, "fragment", () => running, () => usage, () => cache, () => "1:23", () => 35, () => waiting ? "等待结果" : "", String, String, () => "缓存命中率（当前会话累计）");
      const base = running ? `1:23·${context}·${waiting ? "等待结果" : "≈35 tok/s"}` : context;
      assert.equal(text, `${base}${cache ? "·50.0%" : running ? "·—%" : ""}${total ? "·120 tokens · $0.50" : ""}`);
    }
  }
});

test("首页和会话输入框都不再展示看板选择按钮", () => {
  for (const name of ["HomeView", "Composer"]) {
    const source = readFileSync(new URL(`../src/components/${name}.tsx`, import.meta.url), "utf8");
    assert.doesNotMatch(source, /LayoutPicker/);
  }
});

test("Composer 的轮次计时不被轮中引导重置", () => {
  const file = ts.createSourceFile("Composer.tsx", readFileSync(new URL("../src/components/Composer.tsx", import.meta.url), "utf8"), ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const component = file.statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === "Composer");
  const declaration = component.body.statements.find(node => ts.isVariableStatement(node)
    && node.declarationList.declarations.some(item => item.name.getText(file) === "runStartTs"));
  const mount = new Function("createMemo", "state", "threadId", "view", `${js(declaration.getText(file))}; return runStartTs;`);
  const runStart = (items, running = true) => {
    const st = { currentId: "thread", running: { thread: running }, items };
    return mount(fn => fn, st, () => st.currentId, { items: () => st.items })();
  };
  // 轮中引导是同一轮的补充：起点仍是本轮最早那条 user。
  assert.equal(runStart([{ type: "user", ts: 1000 }, { type: "assistant", ts: 2000 }, { type: "user", ts: 9000 }, { type: "assistant", ts: 9500 }]), 1000);
  // 收尾的 turn 之后才有新起点，不能让计时跳回上一轮。
  assert.equal(runStart([{ type: "user", ts: 1000 }, { type: "turn", ts: 2000 }]), null);
  assert.equal(runStart([{ type: "user", ts: 1000 }, { type: "turn", ts: 2000 }, { type: "user", ts: 5000 }]), 5000);
  // 快照未加载（尾部只有流）不能退回当前时间，未运行不显示计时。
  assert.equal(runStart([{ type: "assistant", ts: 1000 }]), null);
  assert.equal(runStart([{ type: "user", ts: 1000 }], false), null);
});

test("文件面板开关跨会话保持，重新挂载恢复全局偏好", () => {
  const saved = new Map();
  const storage = { getItem: key => saved.get(key), setItem: (key, value) => saved.set(key, value) };
  const layoutSource = readFileSync(new URL('../src/workspaceLayout.ts', import.meta.url), 'utf8').replace(/^import .*;\r?\n/gm, '').replace(/export /g, '');
  const loadLayout = () => new Function('createStore', 'createSignal', 'localStorage', `${js(layoutSource)}; return {workspaceLayout, setWorkspaceLayout, defaultWorkspaceLayout, syncWorkspaceOpen};`)(createStore, createSignal, storage);
  let layout = loadLayout();
  const [currentId, setCurrentId] = createSignal('a');
  const [workspaceRequest, setWorkspaceRequest] = createSignal(null);
  const dispose = createRoot(cleanup => {
    createEffect(currentId, () => { setWorkspaceRequest(null); });
    return cleanup;
  });
  flush();
  try {
    assert.equal(layout.workspaceLayout.open, false);
    layout.setWorkspaceLayout({ open: true });
    setWorkspaceRequest({ path: 'a.rs' });
    setCurrentId('b'); flush();
    assert.equal(layout.workspaceLayout.open, true);
    assert.equal(workspaceRequest(), null, 'do not carry a file request to another session');
    // 多分屏切换焦点时保持侧栏开合不变（零抖动）
    layout.syncWorkspaceOpen('a', true);
    layout.syncWorkspaceOpen('b', true);
    assert.equal(layout.workspaceLayout.open, true);
    layout.setWorkspaceLayout({ open: true, widthRatio: .6, minimap: false, softWrap: false }); flush();
    assert.equal(layout.workspaceLayout.open, true, 'appearance settings update immediately');
    assert.equal(loadLayout().workspaceLayout.widthRatio, .6);
    layout.setWorkspaceLayout(layout.defaultWorkspaceLayout); flush();
    assert.equal(layout.workspaceLayout.open, false);
    assert.equal(loadLayout().workspaceLayout.widthRatio, null);
    assert.equal(loadLayout().workspaceLayout.minimap, true);
  } finally { dispose(); }
});

test("空闲子 Agent 重新打开时校准快照，显示后台追加的排队和关闭记录", () => {
  const condition = store.match(/if \((cached && switching[^\n]+)\) \{/)[1];
  const skipRefresh = new Function("cached", "switching", "staleCache", "staleThreadSnapshots", "id", `return ${condition};`);
  assert.equal(skipRefresh({ subagent: true }, true, true, new Set(), "agent"), false);
  assert.equal(skipRefresh({ subagent: false }, true, false, new Set(), "ordinary"), true);
  assert.equal(skipRefresh({}, true, false, new Set(["ordinary"]), "ordinary"), false);
  assert.equal(skipRefresh({ subagent: false }, true, true, new Set(), "ordinary"), false);
});

test("切换时不画过期缓存，同会话静默校准保留内容和折叠", async () => {
  const source = store.slice(store.indexOf("export async function openThread("), store.indexOf("export function closeThread("));
  const noop = () => {};
  const oldItem = { id: 1, text: "原来正在阅读的消息" };
  const cacheItem = { id: 2, text: "缓存消息" };
  const hostItem = { id: 3, text: "权威消息" };

  for (const [label, currentId, cacheState, options, before, resetBefore, final, resetFinal] of [
    ["冷切换", "old", "none", undefined, [], true, [hostItem], true],
    ["过期", "old", "stale", undefined, [], true, [hostItem], true],
    ["分身", "old", "subagent", undefined, [], true, [hostItem], true],
    ["仍在运行", "old", "running", undefined, [], true, [hostItem], true],
    ["新鲜缓存", "old", "fresh", undefined, [cacheItem], true, [cacheItem], true],
    ["普通重开", "target", "fresh", undefined, [cacheItem], true, [hostItem], true],
    ["重连有缓存", "target", "fresh", { viewOnly: true, refreshVisible: true }, [oldItem], false, [hostItem], false],
    ["重连无缓存", "target", "none", { viewOnly: true, refreshVisible: true }, [oldItem], false, [hostItem], false],
    ["刷新不可串会话", "old", "fresh", { viewOnly: true, refreshVisible: true }, [cacheItem], true, [cacheItem], true],
  ]) {
    const target = { id: "target", agentKind: "lyra", items: [hostItem] };
    const cached = cacheState === "none" ? undefined : { ...target, subagent: cacheState === "subagent", items: [cacheItem] };
    const state = {
      currentId, items: [oldItem], expanded: { "thought-1": true }, loadingThread: false, threadLoadError: null,
      unreadTurns: {}, running: { target: cacheState === "running" }, threads: [target],
    };
    let finish;
    let reads = 0;
    const heldReply = new Promise(resolve => { finish = resolve; });
    const deps = {
      state, hostWindowTabs: () => false, markThreadSwitchStart: noop, setUnreadTurns: noop,
      flushPendingStreamUpdates: noop, flushPendingPaneDeltas: noop, rememberCurrentThreadSnapshot: noop,
      discardPendingStreamUpdates: noop, traceThreadSwitch: noop, visibleThreadIdsForReport: noop,
      paneThreads: {}, isPendingThreadId: () => false, visiblePaneThreadIds: new Set(), staleThreadSnapshots: new Set(cacheState === "stale" ? ["target"] : []),
      threadSnapshots: new Map(), liveUsageByThread: new Map(),
      getThreadSnapshot: () => cached, setState: fn => fn(state), flush: fn => fn(), resetExpanded: () => { state.expanded = {}; },
      showThreadSnapshot: (thread, loading) => { state.currentId = thread.id; state.items = thread.items; state.loadingThread = loading; },
      api: { reportActivity: async () => {}, getThreadView: () => { reads++; return heldReply; } },
      rememberThreadSnapshot: noop, ensureModelOptions: noop, applyOp: noop,
      showToast: label => assert.fail(label),
    };
    const open = new Function(...Object.keys(deps), `let openThreadRequest = 0, switchTraceStart = 0, lastActivityReport = 0, snapshotToolUpdates;
${js(source.replace("export ", ""))}
return openThread;`)(...Object.values(deps));
    const pending = open("target", options);
    assert.equal(state.currentId, "target", label);
    assert.deepEqual(state.items, before, label);
    assert.equal(state.loadingThread, before.length === 0, label);
    assert.deepEqual(state.expanded, resetBefore ? {} : { "thought-1": true }, label);
    await new Promise(setImmediate);
    assert.equal(reads, final[0] === cacheItem ? 0 : 1, label);
    assert.deepEqual(state.items, before, `${label}：等待权威快照期间不得显示旧缓存`);
    finish(target);
    await pending;
    assert.deepEqual(state.items, final, label);
    assert.deepEqual(state.expanded, resetFinal ? {} : { "thought-1": true }, label);
    assert.equal(state.loadingThread, false, label);
  }
});

test("多 stage 同链反复切换复用导航列表，新增阶段后更新，断链和成环不挂起", () => {
  const rail = readFileSync(new URL("../src/components/StageRail.tsx", import.meta.url), "utf8");
  const source = rail.slice(rail.indexOf("  const stageIndex ="), rail.indexOf("  const isStageTitle ="));
  const initial = Array.from({ length: 200 }, (_, i) => ({ id: `s${i}`, parentThreadId: i ? `s${i - 1}` : null, createdAt: i }));
  const [threads, setThreads] = createSignal(initial);
  const [currentId, setCurrentId] = createSignal("s0");
  let scans = 0, dispose;
  const state = { get threads() { scans++; return threads(); }, get currentId() { return currentId(); } };
  const stages = createRoot(cleanup => {
    dispose = cleanup;
    return new Function("state", "createMemo", "activeThreadId", `${js(source)}; return stageThreads;`)(state, createMemo, () => state.currentId);
  });
  try {
    const first = stages();
    assert.equal(first.length, 200);
    const initialScans = scans;
    for (let i = 0; i < 1000; i++) {
      setCurrentId(`s${i % 200}`); flush();
      assert.equal(stages(), first);
    }
    assert.equal(scans, initialScans);
    setThreads([...initial, { id: "new", parentThreadId: "s199", createdAt: 200 }]); flush();
    assert.equal(stages().length, 201);
    setThreads([{ id: "s199", parentThreadId: "missing", createdAt: 0 }]); flush();
    assert.equal(stages().length, 1);
    setThreads([{ id: "s199", parentThreadId: "b", createdAt: 0 }, { id: "b", parentThreadId: "s199", createdAt: 1 }]); flush();
    assert.equal(stages().length, 2);
    setCurrentId("missing"); flush();
    assert.deepEqual(stages(), []);
  } finally { dispose(); }
});

test("search reveal waits for bottom-follow state to commit and ignores a departed session", async t => {
  const chat = readFileSync(new URL("../src/components/ChatView.tsx", import.meta.url), "utf8");
  const from = chat.indexOf("  // 会话搜索点击命中：");
  const source = chat.slice(from, chat.indexOf("  // 会话加载和新增轮次", from));
  const [hit, setHit] = createSignal(null);
  const [following, setFollowing] = createSignal(true);
  const [id, setId] = createSignal('a');
  const calls = [];
  createRoot(dispose => {
    t.after(dispose);
    const st = { get currentId() { return id(); }, loadingThread: false };
    new Function('createEffect', 'searchReveal', 'setSearchReveal', 'state', 'threadId', 'view', 'transcriptReady', 'previewItems', 'cancelBottomFollow', 'transcriptRef', 'revealOlderThreadItem', 'let revealGeneration = 0;\n' + source)(
      createEffect, hit, setHit, st, () => st.currentId, { loadingThread: () => st.loadingThread }, () => true, () => null,
      () => { setFollowing(false); }, { revealMatch(...args) { assert.equal(following(), false); calls.push(args); } }, async () => true);
  });
  flush(() => setHit({ threadId: 'a', itemId: 42, query: 'target' }));
  await new Promise(setImmediate);
  assert.deepEqual(calls, [[42, 'target']]);
  flush(() => setHit({ threadId: 'a', itemId: 43, query: 'stale' }));
  flush(() => setId('b'));
  await new Promise(setImmediate);
  assert.deepEqual(calls, [[42, 'target']]);
});

test("队列镜像移除旧 key，清空或挂起后整条链结束", () => {
  const [state, setState] = createStore({ promptQueued: {} });
  const source = store.slice(store.indexOf("export function setPromptQueuedThreads("), store.indexOf("const historyLoads ="));
  const update = new Function("state", "setState", "reconcile", `${js(source.replace("export ", ""))}; return setPromptQueuedThreads;`)(state, setState, reconcile);
  update(new Set(["child"])); flush();
  const active = () => taskChains({
    threads: [{ id: "root" }, { id: "child", parentThreadId: "root" }],
    isRunning: () => false,
    queuedThreads: Object.keys(state.promptQueued),
  }).active;
  assert.equal(active().size, 2);
  update(new Set(["other"])); flush();
  assert.deepEqual(Object.keys(state.promptQueued), ["other"]);
  update(new Set()); flush();
  assert.equal(active().size, 0);
  assert.deepEqual(Object.keys(state.promptQueued), []);
});

test("关闭文件标签前提交编辑快照，未保存内容必须确认且保存失败不丢草稿", async t => {
  const workspace = readFileSync(new URL("../src/components/WorkspacePanel.tsx", import.meta.url), "utf8");
  const actions = workspace.slice(workspace.indexOf("  const snapshotTabs ="), workspace.indexOf("  const revealLine ="));
  const mount = (options = {}) => {
    const writes = [];
    const api = { saveWorkspaceFile: async (...args) => {
      writes.push(args);
      if (options.saveError) throw Error("save failed");
    } };
    return { writes, ...new Function("createSignal", "flush", "api", "options", `
      const initial = (options.ids ?? ["a"]).map(path => ({ file: { path, kind: "text", text: "original" }, original: "original", draft: "original" }));
      const current = initial[0], props = { threadId: "thread" };
      const [tabs, setTabs] = createSignal(initial), [preview, setPreview] = createSignal(current.file);
      const [draft, setDraft] = createSignal(options.clean ? "original" : "edited");
      const [original, setOriginal] = createSignal("original"), [closing, setClosing] = createSignal();
      const [editing, setEditing] = createSignal(true), [source, setSource] = createSignal(false);
      const [saved, setSaved] = createSignal(false), [error, setError] = createSignal("");
      const [saving, setSaving] = createSignal(false), [artifacts, setArtifacts] = createSignal([]);
      const setLoading = () => {}, mode = () => "files", setMode = () => {};
      const panel = { querySelector: () => null }, codeView = undefined;
      const drafts = new Map(options.clean ? [] : [["a", { text: "edited" }]]);
      const draftKey = path => path, normalized = text => text.replace(/\\r\\n/g, "\\n"), commitSheet = async () => true;
      let request = 0;
      ${js(actions)}
      return { closeTab, resolveClose, tabs, preview, closing, drafts, error };
    `)(createSignal, flush, api, options) };
  };
  await t.test("dirty active tab asks before closing; discard only happens after confirmation", async () => {
    const panel = mount();
    await panel.closeTab("a"); flush();
    assert.equal(panel.closing(), "a");
    assert.equal(panel.tabs()[0].draft, "edited");
    assert.equal(panel.drafts.has("a"), true);
    await panel.resolveClose(false); flush();
    assert.equal(panel.tabs().length, 0);
    assert.equal(panel.drafts.has("a"), false);
  });
  await t.test("confirmed save writes the current edit before closing", async () => {
    const panel = mount();
    await panel.closeTab("a"); flush();
    await panel.resolveClose(true); flush();
    assert.deepEqual(panel.writes, [["thread", "a", "original", "edited"]]);
    assert.equal(panel.tabs().length, 0);
  });
  await t.test("failed save keeps the tab and recovery buffer", async () => {
    const panel = mount({ saveError: true });
    await panel.closeTab("a"); flush();
    await panel.resolveClose(true); flush();
    assert.equal(panel.tabs()[0].draft, "edited");
    assert.equal(panel.drafts.has("a"), true);
    assert.match(panel.error(), /save failed/);
  });
  await t.test("closing a clean inactive tab preserves the active edit", async () => {
    const panel = mount({ ids: ["a", "b"] });
    await panel.closeTab("b"); flush();
    assert.deepEqual(panel.tabs().map(tab => tab.file.path), ["a"]);
    assert.equal(panel.tabs()[0].draft, "edited");
    assert.equal(panel.drafts.has("a"), true);
    assert.equal(panel.closing(), undefined);
  });
  await t.test("clean active tab closes without a confirmation", async () => {
    const panel = mount({ clean: true, ids: ["a", "b"] });
    await panel.closeTab("a"); flush();
    assert.deepEqual(panel.tabs().map(tab => tab.file.path), ["b"]);
    assert.equal(panel.preview().path, "b");
    assert.equal(panel.closing(), undefined);
  });
});

test("中转模型预加载等待连接及成员状态提交，覆盖事件与初始化", async t => {
  const ensure = store.slice(store.indexOf("export function ensurePeerModels("), store.indexOf("/** worktree「基于分支」"));
  const preload = store.slice(store.indexOf("export function preloadPeerModels("), store.indexOf("/** 检查更新"));
  const handlers = store.slice(store.indexOf('    listen<RelayStatus>("relay:status"'), store.indexOf("    // 漫游：对端回传其可选模型"));
  const initialStart = store.lastIndexOf("  void api", store.indexOf("    .getRelayPeers()"));
  const initial = store.slice(initialStart, store.indexOf("  void refreshInbox();", initialStart));
  const actions = js(`${ensure}\n${preload}\nconst subscriptions = [${handlers}];\nconst loadInitialPeers = () => { ${initial} };`.replace(/export /g, ""));
  const peer = { token: "peer", online: true };
  const mount = (connected, peers, cached = {}) => {
    const [state, setState] = createStore({ relay: { connected }, peers, settings: { relayToken: "self" }, peerModels: cached });
    const calls = [], events = new Map();
    const api = { requestPeerModels: async token => { calls.push(token); }, getRelayPeers: async () => [peer] };
    const actionsForState = new Function("state", "setState", "api", "onFlush", "listen", "normalizePeers", "refreshInbox", `${actions}; return { preloadPeerModels, loadInitialPeers };`)(
      state, setState, api, onFlush, (name, handler) => events.set(name, handler), raw => Array.isArray(raw) ? raw : raw.peers, async () => {});
    return { calls, events, ...actionsForState };
  };
  const settle = () => new Promise(setImmediate);
  await t.test("reconnect refreshes even a cached online peer", async () => {
    const relay = mount(false, [peer], { peer: {} });
    relay.events.get("relay:status")({ payload: { connected: true } });
    await settle();
    assert.deepEqual(relay.calls, ["peer"]);
  });
  await t.test("presence uses the new peers, skips self/offline and preserves force semantics", async () => {
    const relay = mount(true, [{ token: "departed", online: true }], { peer: {} });
    relay.events.get("relay:peers")({ payload: { peers: [peer, { token: "self", online: true }, { token: "offline", online: false }] } });
    await settle();
    assert.deepEqual(relay.calls, ["peer"]);
    relay.preloadPeerModels(); await settle();
    assert.deepEqual(relay.calls, ["peer"], "normal preloading still reuses the cache");
  });
  await t.test("startup preloads newly loaded peers without waiting for the timer", async () => {
    const relay = mount(true, []);
    relay.loadInitialPeers(); await settle();
    assert.deepEqual(relay.calls, ["peer"]);
  });
});

test("焦点列切入新会话时 syncVisiblePaneThreads 不将其误作后台分屏重复拉取", () => {
  const syncFn = store.slice(
    store.indexOf("export function syncVisiblePaneThreads("),
    store.indexOf("export function reportActivity("),
  ).replace("export function ", "function ");
  const hydrated = [];
  let reported = 0;
  const visiblePaneThreadIds = new Set(["old"]);
  const syncVisiblePaneThreads = new Function(
    "state", "visiblePaneThreadIds", "isPendingThreadId", "flushPendingPaneDeltas",
    "savePaneThreadSnapshot", "threadSnapshots", "staleThreadSnapshots", "paneLoadRequests",
    "setPaneThreads", "setPaneExpanded", "reportActivity", "hydrateBackgroundPaneThread",
    `${js(syncFn)}; return syncVisiblePaneThreads;`,
  )(
    { currentId: "old", running: {} },
    visiblePaneThreadIds,
    (id) => !id || id.startsWith("__pending__"),
    () => {},
    () => {},
    new Map(),
    new Set(),
    new Map(),
    () => {},
    () => {},
    () => { reported++; },
    (id) => { hydrated.push(id); },
  );
  // Single-pane focused switch: activateTab sets focusedThreadId="next" before openThread updates currentId.
  syncVisiblePaneThreads(["next"], "next");
  assert.deepEqual(hydrated, [], "focused tab must not trigger background hydration");
  assert.equal(reported, 0, "mid-switch focused change defers reportActivity to openThread");
  // Multi-pane with a second background column: only the non-focused pane hydrates.
  syncVisiblePaneThreads(["next", "bg-col"], "next");
  assert.deepEqual(hydrated, ["bg-col"]);
});

test("会话列表的任务链索引只构建一次，重复查询不扫描历史，成环也能结束", () => {
  const tabs = readFileSync(new URL("../src/sessionTabsStore.ts", import.meta.url), "utf8");
  const graph = tabs.slice(tabs.indexOf("export function isVisibleSessionThread("),
    tabs.indexOf("export function projectKeyForThread(")).replaceAll("export function", "function");
  let scans = 0;
  const threads = [{ id: "root", parentThreadId: "child" }, { id: "child", parentThreadId: "root" }, ...Array.from({ length: 10000 }, (_, i) => ({ id: `plain-${i}` }))];
  // 比较数组引用不算扫描，记录实际遍历数。
  threads[Symbol.iterator] = function () { scans++; return Array.prototype.values.call(this); };
  createRoot((dispose) => {
    try {
      const members = new Function("state", "createMemo", "createRoot", "isScratch", "normalizeProjectPath",
        `${js(graph)}; return chainMembersOf;`)({ threads }, createMemo, fn => fn(), () => false, () => "/project");
      const first = members(threads, "root");
      assert.deepEqual(first.map(t => t.id), ["root", "child"]);
      for (let i = 0; i < 1000; i++) assert.equal(members(threads, "root"), first);
      assert.equal(scans, 1);
    } finally { dispose(); }
  });
});


test("顾问的迟到展示更新不追加旧行，也不重放完成或清掉下一轮实时用量", () => {
  const select = (from,to) => store.slice(store.indexOf(from),store.indexOf(to,store.indexOf(from)));
  const attach = new Function(js(select("function attachAdvisorPresentation(","function applyPaneOp("))+";return attachAdvisorPresentation;")();
  const existing={type:"turn",id:4,ts:1,turnInstanceId:"exact-occurrence",stopReason:"end_turn",durationMs:12};
  const state=[existing,{type:"user",id:5,text:"新一轮"}];
  const meta={role:"planner",itemIds:[3],sourceSha256:"a".repeat(64),turnInstanceId:"exact-occurrence"};
  attach(state,{...existing,durationMs:99,advisorReply:meta});
  assert.equal(existing.durationMs,12);assert.deepEqual(existing.advisorReply,meta);
  attach(state,{type:"turn",id:1000,advisorReply:meta});assert.equal(state.length,2);
  const cancelled={...existing,id:6,stopReason:"cancelled",advisorReply:undefined};attach([cancelled],{...cancelled,advisorReply:meta});
  assert.equal(cancelled.advisorReply,undefined);
  for(const body of [select("function applyPaneOp(","function applyOp("),select("function applyOp(","// upsert")]){
    assert.ok(body.indexOf("presentationOnly")<body.indexOf('op.t === "usage"'));
    assert.ok(body.includes("attachAdvisorPresentation"));
  }
  const rewritten={...existing,advisorReply:undefined,turnInstanceId:"new-occurrence"};
  attach([rewritten],{...existing,advisorReply:meta});
  assert.equal(rewritten.advisorReply,undefined,"same id/timestamp but different generation");
  const newer={...existing,advisorReply:undefined,ts:2};
  attach([newer],{...existing,advisorReply:meta});
  assert.equal(newer.advisorReply,undefined,"old timestamp");
  const noIdentity={...existing,advisorReply:undefined,turnInstanceId:undefined};
  attach([noIdentity],{...noIdentity,advisorReply:meta});
  assert.equal(noIdentity.advisorReply,undefined);
  const head=select("function applyOp(","  if (op.t === \"usage\")");
  const live={loadingThread:true,items:[{...existing,advisorReply:undefined}],liveUsage:{inputTokens:21}};
  const apply=new Function("setState","attachAdvisorPresentation","state",js(head+"}")+";return applyOp;")(cb=>cb(live),attach,live);
  apply({t:"upsert",item:{...existing,advisorReply:meta},presentationOnly:true});
  assert.deepEqual(live.items[0].advisorReply,meta);assert.deepEqual(live.liveUsage,{inputTokens:21});
  assert.ok(store.includes("for (const item of toolUpdates.presentations.values())"));
  assert.ok(store.includes('!op.presentationOnly && op.item.type === "turn") liveUsageByThread.delete'));
});
