import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { transformSync } from "esbuild";
import { LruMap } from "../src/lruMap.ts";
import { displayHistory, mergeHistoryTail } from "../src/threadHistoryPaging.ts";
import { newBrowserUuid } from "../src/browserUuid.ts";

const source = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8");
const js = (text) => transformSync(text, { loader: "ts", target: "esnext" }).code;
const section = (start, end) => {
  const from = source.indexOf(start);
  assert.ok(from >= 0, `missing start marker: ${start}`);
  const to = source.indexOf(end, from);
  assert.ok(to > from, `missing end marker: ${end}`);
  return source.slice(from, to);
};
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
};

function createHarness(overrides = {}) {
  const state = {
    currentId: null,
    items: [],
    plan: null,
    proposedPlan: null,
    cwd: "",
    title: "",
    agentKind: "lyra",
    model: "",
    mode: "",
    reasoningEffort: "",
    roamingPeer: null,
    loadingThread: false,
    threadLoadError: null,
    liveUsage: null,
    running: {},
    unreadTurns: {},
    threads: [],
    logs: [],
    ...overrides.state,
  };
  const calls = {
    reportActivity: [],
    getThreadView: [],
    setUnread: [],
    toasts: [],
    errors: [],
    ensuredModels: [],
  };
  const listeners = new Map();
  const api = {
    reportActivity: async (id) => { calls.reportActivity.push(id); },
    getThreadView: async (id) => {
      calls.getThreadView.push(id);
      return { id, title: `Title ${id}`, cwd: "/repo", agentKind: "lyra", model: "m", mode: "build", reasoningEffort: "high", items: [{ id: 1, type: "assistant", text: `loaded ${id}` }], updatedAt: 2000 };
    },
    getThreadItems: async () => [],
    getThread: async (id) => ({ id, title: `Title ${id}`, items: [], plan: null }),
    ...overrides.api,
  };

  const cacheCore = section("const THREAD_SNAPSHOT_LIMIT =", "function recoverProposedPlan(");
  const pagingHelpers = section("function ownHistory(", "function historyState(");
  const openAndClose = section("export async function openThread(", "export async function createThread(")
    .replaceAll("export async function ", "async function ")
    .replaceAll("export function ", "function ");
  const cwdListener = section('    listen<{ threadId: string; cwd: string }>("thread:cwd-changed",', '    listen<TurnEvent>("acp:turn",').trim().replace(/,$/, ";");
  const metaListener = section('    listen<{ threadId: string; mode?: string | null; reasoningEffort?: string | null; unreadTurns?: number; teamSkills?: string[] }>(', '    // 系统通知点击：').trim().replace(/,$/, ";");
  const reloadListener = section('    listen<{ threadId: string }>("acp:reload",', '    // 团队/漫游中转站事件').trim().replace(/,$/, ";");

  const deps = {
    hostWindowTabs: () => overrides.openOnHost ? {} : null,
    createdThreadPaneBridge: { openOnHost: overrides.openOnHost },
    LruMap,
    chatReadingPositions: new Map(),
    displayHistory,
    mergeHistoryTail,
    state,
    api,
    setState: (update) => update(state),
    flush: (fn) => fn(),
    snapshot: (value) => structuredClone(value),
    reconcile: (next) => (target) => {
      target.length = 0;
      target.push(...structuredClone(next));
    },
    streamSeqByThread: new Map(),
    paneThreads: {},
    paneExpanded: {},
    visiblePaneThreadIds: new Set(),
    isPendingThreadId: (id) => !!id && id.startsWith("__pending__"),
    lostStreamOps: new Set(),
    flushPendingPaneDeltas: () => {},
    stashCurrentStateToPane: () => {},
    setPaneThreads: () => {},
    setPaneExpanded: () => {},
    visibleThreadIdsForReport: () => undefined,
    resyncFinishedTurn: () => {},
    recoverProposedPlan: () => null,
    setUnreadTurns: (id, count) => {
      calls.setUnread.push([id, count]);
      state.unreadTurns[id] = count;
    },
    markThreadSwitchStart: () => {},
    flushPendingStreamUpdates: () => {},
    discardPendingStreamUpdates: () => {},
    resetExpanded: () => {},
    traceThreadSwitch: () => {},
    applyOp: () => {},
    ensurePeerModels: () => {},
    ensureModelOptions: (kind) => { calls.ensuredModels.push(kind); },
    showToast: (text, ms, action) => { calls.toasts.push({ text, ms, action }); },
    lastUsed: {
      agentKind: () => "lyra",
      model: () => "",
      mode: () => "",
      reasoningEffort: () => "",
    },
    reportActivity: () => {},
    listen: (event, handler) => { listeners.set(event, handler); },
    console: { ...console, error: (...args) => calls.errors.push(args) },
  };

  const runtime = new Function(
    ...Object.keys(deps),
    `
      let openThreadRequest = 0, snapshotToolUpdates, switchTraceStart = 0, lastActivityReport = 0;
      ${js(pagingHelpers)}
      ${js(cacheCore)}
      ${js(openAndClose)}
      ${js(cwdListener)}
      ${js(metaListener)}
      ${js(reloadListener)}
      return {
        threadSnapshots,
        staleThreadSnapshots,
        rememberThreadSnapshot,
        patchThreadSnapshotMeta,
        rememberCurrentThreadSnapshot,
        openThread,
        closeThread,
      };
    `,
  )(...Object.values(deps));

  return {
    state,
    calls,
    listeners,
    emit: (event, payload) => listeners.get(event)({ payload }),
    ...runtime,
  };
}

test("Starlink only requests a target tab on explicit navigation, never restore or reload", async () => {
  const opened = [];
  const h = createHarness({ openOnHost: id => opened.push(id) });
  await h.openThread("restored", { viewOnly: true });
  h.emit("acp:reload", { threadId: "restored" });
  assert.deepEqual(opened, []);
  await h.openThread("chosen");
  await h.openThread("chosen");
  await h.openThread("previous", { viewOnly: true });
  assert.deepEqual(opened, ["chosen"]);
});

test("thread:meta-changed 和 thread:cwd-changed 原地更新缓存且不清除过期标记、不覆盖未传字段", async () => {
  const h = createHarness({
    state: {
      currentId: "active",
      threads: [
        { id: "bg", title: "后台会话", cwd: "/old", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
        { id: "other", title: "其他会话", cwd: "/other", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 1000 },
      ],
    },
  });
  h.rememberThreadSnapshot({
    id: "bg",
    title: "后台会话",
    cwd: "/old",
    agentKind: "lyra",
    model: "m",
    mode: "build",
    reasoningEffort: "high",
    items: [],
    updatedAt: 1000,
  });
  h.rememberThreadSnapshot({
    id: "other",
    title: "其他会话",
    cwd: "/other",
    agentKind: "lyra",
    model: "m",
    mode: "build",
    reasoningEffort: "medium",
    items: [{ id: 1, type: "user", text: "hi" }],
    updatedAt: 1000,
  });
  h.staleThreadSnapshots.add("bg");

  // 后台轮次结束触发 set_thread_unread -> thread:meta-changed（仅含 unreadTurns）
  h.emit("thread:meta-changed", { threadId: "bg", unreadTurns: 1 });
  assert.equal(h.staleThreadSnapshots.has("bg"), true, "未读数事件绝不能清除 staleThreadSnapshots");
  assert.equal(h.state.unreadTurns.bg, 1);
  assert.equal(h.state.threads[0].unreadTurns, 1);
  assert.equal(h.threadSnapshots.peek("bg").mode, "build", "未传 mode 时不能覆写成 undefined");
  assert.equal(h.threadSnapshots.peek("bg").reasoningEffort, "high", "未传 reasoningEffort 时不能覆写成 undefined");
  assert.deepEqual([...h.threadSnapshots.keys()], ["bg", "other"], "原地更新不应改变 LRU 顺位");

  // 修改 mode / reasoningEffort / cwd 同样原地更新且保留过期标记
  h.emit("thread:meta-changed", { threadId: "bg", reasoningEffort: "low" });
  h.emit("thread:cwd-changed", { threadId: "bg", cwd: "/linked-worktree" });
  assert.equal(h.staleThreadSnapshots.has("bg"), true, "元数据和 cwd 更新都不能清除过期标记");
  assert.equal(h.threadSnapshots.peek("bg").mode, "build");
  assert.equal(h.threadSnapshots.peek("bg").reasoningEffort, "low");
  assert.equal(h.threadSnapshots.peek("bg").cwd, "/linked-worktree");
  assert.equal(h.state.threads[0].cwd, "/linked-worktree");

  // 切回 bg 时必须走 getThreadView 拉出真实内容，不能把旧空快照直接上屏
  await h.openThread("bg");
  assert.deepEqual(h.calls.getThreadView, ["bg"]);
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.state.items.length, 1);
  assert.equal(h.state.items[0].text, "loaded bg");
});

test("加载中切走或关闭会话时，绝不把空 items 回写为有效缓存或劫持后续页面", async () => {
  const pendingA = deferred();
  const h = createHarness({
    state: {
      currentId: "other",
      threads: [
        { id: "a", title: "会话 A", cwd: "/a", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
        { id: "b", title: "会话 B", cwd: "/b", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
      ],
    },
    api: {
      getThreadView: async (id) => {
        h.calls.getThreadView.push(id);
        if (id === "a" && h.calls.getThreadView.filter((x) => x === "a").length === 1) {
          return pendingA.promise;
        }
        return {
          id,
          title: `Title ${id}`,
          cwd: `/${id}`,
          agentKind: "lyra",
          model: "m",
          items: [{ id: 10, type: "assistant", text: `fresh ${id}` }],
          updatedAt: 3000,
        };
      },
    },
  });

  // a 已有旧快照且标记为过期
  h.rememberThreadSnapshot({
    id: "a",
    title: "会话 A",
    cwd: "/a",
    agentKind: "lyra",
    model: "m",
    items: [{ id: 1, type: "assistant", text: "old a" }],
    updatedAt: 1000,
  });
  h.staleThreadSnapshots.add("a");

  // 点开 a：同步清屏并进入 loadingThread=true
  const firstOpenA = h.openThread("a");
  assert.equal(h.state.currentId, "a");
  assert.equal(h.state.loadingThread, true);
  assert.deepEqual(h.state.items, []);
  // 让 reportActivity 完成后真正进入 getThreadView("a") 等待态
  await Promise.resolve();
  assert.deepEqual(h.calls.getThreadView, ["a"]);

  // a 还在等待 getThreadView 时切去 b
  await h.openThread("b");
  assert.equal(h.state.currentId, "b");
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.staleThreadSnapshots.has("a"), true, "加载中切走不能清掉 a 的过期标记");
  assert.equal(h.threadSnapshots.peek("a").items.length, 1, "加载中切走绝不能把空 items 写进 a 的缓存");

  // 旧请求返回应被 request 编号拦截
  pendingA.resolve({ id: "a", title: "stale response", cwd: "/a", agentKind: "lyra", items: [], updatedAt: 1500 });
  await firstOpenA;
  assert.equal(h.state.currentId, "b");

  // 再切回 a：重新拉取并正确显示内容
  await h.openThread("a");
  assert.equal(h.state.currentId, "a");
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.state.items[0].text, "fresh a");

  // 冷加载期间调用 closeThread：不能被迟到的 getThreadView 劫持回会话页
  const pendingCold = deferred();
  const h2 = createHarness({
    api: {
      getThreadView: async (id) => {
        h2.calls.getThreadView.push(id);
        return pendingCold.promise;
      },
    },
  });
  const openingCold = h2.openThread("cold");
  assert.equal(h2.state.loadingThread, true);
  await Promise.resolve();
  assert.deepEqual(h2.calls.getThreadView, ["cold"]);
  h2.closeThread();
  assert.equal(h2.state.currentId, null);
  assert.equal(h2.state.loadingThread, false);
  pendingCold.resolve({ id: "cold", title: "Cold", cwd: "/cold", agentKind: "lyra", items: [{ id: 1, type: "user", text: "hi" }], updatedAt: 1000 });
  await openingCold;
  assert.equal(h2.state.currentId, null, "关闭会话后迟到的冷加载快照不能抢回界面");
});

test("reportActivity 等待期间即便 stale 标记被外部清掉，已清屏的过期会话仍必须拉取 getThreadView", async () => {
  const activity = deferred();
  const h = createHarness({
    state: {
      currentId: "other",
      unreadTurns: { target: 1 },
      threads: [{ id: "target", title: "目标会话", cwd: "/t", agentKind: "lyra", model: "m", unreadTurns: 1, updatedAt: 2000 }],
    },
    api: {
      reportActivity: async (id) => {
        h.calls.reportActivity.push(id);
        return activity.promise;
      },
    },
  });
  h.rememberThreadSnapshot({ id: "target", title: "目标会话", cwd: "/t", agentKind: "lyra", model: "m", items: [], updatedAt: 1000 });
  h.staleThreadSnapshots.add("target");

  const opening = h.openThread("target");
  assert.equal(h.state.currentId, "target");
  assert.equal(h.state.loadingThread, true);
  assert.deepEqual(h.state.items, []);

  // 模拟 await reportActivity 期间外部意外清除了 staleThreadSnapshots
  h.staleThreadSnapshots.delete("target");
  activity.resolve();
  await opening;

  assert.deepEqual(h.calls.getThreadView, ["target"], "已按 staleCache 清屏后绝不能提前 return 跳过 getThreadView");
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.state.items.length, 1);
  assert.equal(h.state.items[0].text, "loaded target");
});

test("openThread 异常不再静默伪装成空会话：保留脏标记、提示错误、不污染缓存、支持重试且忽略过时失败", async () => {
  let failTarget = true;
  const slowFail = deferred();
  const h = createHarness({
    state: {
      currentId: "home-prev",
      threads: [
        { id: "target", title: "重要会话", cwd: "/t", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
        { id: "healthy", title: "正常会话", cwd: "/h", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
        { id: "slow", title: "慢会话", cwd: "/s", agentKind: "lyra", model: "m", unreadTurns: 0, updatedAt: 2000 },
      ],
    },
    api: {
      getThreadView: async (id) => {
        h.calls.getThreadView.push(id);
        if (id === "target" && failTarget) throw new Error("IPC timeout");
        if (id === "slow") return slowFail.promise;
        return {
          id,
          title: `Title ${id}`,
          cwd: `/${id}`,
          agentKind: "lyra",
          model: "m",
          items: [{ id: 1, type: "assistant", text: `ok ${id}` }],
          updatedAt: 2500,
        };
      },
    },
  });

  // 即使是分身（subagent=true，原本不在 staleThreadSnapshots 里）加载失败，也要保留脏标记防毒缓存
  h.rememberThreadSnapshot({
    id: "target",
    title: "重要会话",
    cwd: "/t",
    agentKind: "lyra",
    subagent: true,
    items: [{ id: 9, type: "assistant", text: "previous" }],
    updatedAt: 1000,
  });

  await h.openThread("target");
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.state.threadLoadError, "IPC timeout");
  assert.equal(h.staleThreadSnapshots.has("target"), true, "加载失败必须保留脏标记");
  assert.equal(h.calls.toasts.length, 1);
  assert.match(h.calls.toasts[0].text, /IPC timeout/);
  assert.equal(h.calls.toasts[0].action?.label, "重试");

  // 失败状态下切去别的会话，绝不能把空 items 写进 target 缓存
  await h.openThread("healthy");
  assert.equal(h.state.currentId, "healthy");
  assert.equal(h.state.threadLoadError, null);
  assert.equal(h.staleThreadSnapshots.has("target"), true);
  assert.equal(h.threadSnapshots.peek("target").items[0].text, "previous");

  // 切回 target 依然失败后，通过原地重试（switching=false）恢复
  await h.openThread("target");
  assert.equal(h.state.threadLoadError, "IPC timeout");
  failTarget = false;
  await h.openThread("target");
  assert.equal(h.state.threadLoadError, null);
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.state.items[0].text, "ok target");

  // 过时请求的异常不能干扰已经切到的新会话
  const toastCountBefore = h.calls.toasts.length;
  const staleOpening = h.openThread("slow");
  await Promise.resolve();
  assert.equal(h.calls.getThreadView.at(-1), "slow");
  await h.openThread("healthy");
  slowFail.reject(new Error("late failure"));
  await staleOpening;
  assert.equal(h.state.currentId, "healthy");
  assert.equal(h.state.threadLoadError, null);
  assert.equal(h.state.loadingThread, false);
  assert.equal(h.calls.toasts.length, toastCountBefore);
});

test("运行中后台会话和后台 acp:reload 都会标脏并重新拉取权威快照", async () => {
  const h = createHarness({
    state: {
      currentId: "current",
      running: { bgRun: true },
    },
  });
  h.rememberThreadSnapshot({ id: "bgRun", title: "bgRun", cwd: "/r", agentKind: "lyra", items: [], updatedAt: 1000 });
  h.rememberThreadSnapshot({ id: "roam", title: "roam", cwd: "/r", agentKind: "lyra", items: [], updatedAt: 1000 });

  h.emit("acp:reload", { threadId: "roam" });
  assert.equal(h.staleThreadSnapshots.has("roam"), true, "后台会话收到 acp:reload 必须标脏");

  await h.openThread("bgRun");
  assert.deepEqual(h.calls.getThreadView, ["bgRun"], "后台运行中会话不能命中旧缓存");
  assert.equal(h.state.items[0].text, "loaded bgRun");

  await h.openThread("roam");
  assert.deepEqual(h.calls.getThreadView, ["bgRun", "roam"]);
  assert.equal(h.state.items[0].text, "loaded roam");
});

test("createThreadOptimistic 创建完成前用户已切走时，不缓存空快照", async () => {
  const body = source.slice(source.indexOf("export function createThreadOptimistic("), source.indexOf("export const lastUsed"));
  const created = deferred();
  const remembered = [];
  const sent = [];
  const bound = [];
  const state = { fateChapter: 2, currentId: null, items: [], running: {}, threads: [] };
  const noop = () => {};
  const deps = {
    state,
    newBrowserUuid,
    rememberChapter: (id, chapter) => bound.push([id, chapter]),
    isSupportedAgentKind: () => true,
    PENDING_THREAD_PREFIX: "__pending__",
    optimisticHandoffs: new Map(),
    bumpChatScrollToBottom: noop,
    setState: (update) => update(state),
    flush: (fn) => fn(),
    api: { createThread: () => created.promise },
    rememberThreadSnapshot: (thread) => remembered.push(thread),
    applyPendingPreset: noop,
    lastUsed: { setMode: noop, setReasoningEffort: noop },
    reportActivity: noop,
    sendPromptTo: async (id, text, images) => { sent.push({ id, text, images }); },
    refreshThreads: noop,
    refreshProjects: noop,
    ensureModelOptions: noop,
    optimisticRunningThreads: new Set(),
    rememberPromptDraft: noop,
    setView: noop,
    showToast: noop,
    setPendingThreadDelegateDraft: noop,
    clearPendingThreadDelegateDraft: noop,
    restoreNewSessionDelegateDraftIfEmpty: noop,
    applyDelegateDraftToThread: noop,
    createdThreadPaneBridge: null,
    threadMetaFromThread: (t, running = false) => ({ ...t, running }),
    paneThreads: {},
    paneExpanded: {},
    setPaneThreads: noop,
    setPaneExpanded: noop,
    buildPaneViewFromThread: (t) => ({ ...t, items: t.items ?? [] }),
    snapshot: (v) => structuredClone(v),
  };
  const createThreadOptimistic = new Function(
    ...Object.keys(deps),
    `let openThreadRequest = 0; ${js(body.replace("export ", ""))}; return createThreadOptimistic;`,
  )(...Object.values(deps));

  createThreadOptimistic("/repo", "lyra", "m", "build", "", "hello", [], false);
  assert.ok(state.currentId.startsWith("__pending__"));
  // 后端返回前用户切去了其他会话
  state.currentId = "other-thread";
  state.fateChapter = 4;
  created.resolve({ id: "new-1", title: "", cwd: "/repo", agentKind: "lyra", items: [], updatedAt: 1000 });
  await new Promise((resolve) => setImmediate(resolve));

  assert.deepEqual(bound, [["new-1", 2]], "创建成功时应绑定提交时的场景");
  assert.deepEqual(remembered, [], "切走后不能把新会话的空 items 写进缓存");
  assert.deepEqual(sent, [{ id: "new-1", text: "hello", images: [] }]);
});
