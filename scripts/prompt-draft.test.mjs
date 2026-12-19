import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { transformSync } from "esbuild";
import { createEffect, createMemo, createRoot, createSignal, flush, onCleanup, untrack } from "@solidjs/signals";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const module = { exports: {} };
new Function("module", "exports", transformSync(read("../src/promptDraft.ts"), {
  loader: "ts", format: "cjs",
}).code)(module, module.exports);
const drafts = module.exports;

test("session drafts preserve exact text and attachments independently, and empty input clears them", () => {
  const image = { name: "cat.png", mimeType: "image/png", data: "abc" };
  drafts.saveSessionDraft("a", "  多行\n草稿  ", [image]);
  drafts.saveSessionDraft("b", "B", []);
  drafts.saveSessionDraft(null, "首页", []);
  image.name = "changed";
  assert.deepEqual(drafts.takeSessionDraft("a"), {
    text: "  多行\n草稿  ", images: [{ ...image, name: "cat.png" }],
  });
  assert.equal(drafts.takeSessionDraft("a"), null);
  assert.equal(drafts.takeSessionDraft("b").text, "B");
  assert.equal(drafts.takeSessionDraft(null).text, "首页");
  drafts.saveSessionDraft("a", "old", []);
  drafts.saveSessionDraft("a", "", []);
  assert.equal(drafts.takeSessionDraft("a"), null);
  drafts.saveSessionDraft("a", "", [image]);
  assert.equal(drafts.takeSessionDraft("a").images.length, 1);
});

test("opening a terminal preset seeds its draft before navigating without changing the login configuration", async () => {
  const source = read("../src/store.ts");
  const action = source.slice(source.indexOf("export async function createTerminalThread("), source.indexOf("/** 待创建会话的占位"));
  const createTerminalThread = new Function("deps", `
    const { api, saveSessionDraft, terminalDraftKey, rememberThreadSnapshot, flush, setState, reportActivity, refreshThreads, refreshProjects } = deps;
    ${transformSync(action.replace("export ", ""), { loader: "ts" }).code}
    return createTerminalThread;
  `);
  const state = { threads: [], running: {} };
  const calls = [];
  const noop = () => {};
  const open = createTerminalThread({
    ...drafts, rememberThreadSnapshot: noop, reportActivity: noop, refreshThreads: noop, refreshProjects: noop,
    flush: (action) => action(),
    setState: (action) => {
      action(state);
      assert.ok(drafts.hasTerminalDraft(state.currentId), "draft must be installed before the view switches");
    },
    api: {
      createTerminalThread: async (cwd, title, config) => {
        calls.push({ cwd, title, config: JSON.parse(JSON.stringify(config)) }); // IPC omits undefined options.
        return { id: `term-${calls.length}`, title, cwd, agentKind: "lyra", terminalConfig: config };
      },
    },
  });
  const image = { name: "note.txt", mimeType: "text/plain", data: "eA==" };
  const draft = { text: "  第一行\n第二行  ", images: [image] };
  const shell = { id: "shell", name: " Shell ", command: "start cli", shell: " pwsh ", args: ["-NoProfile"] };
  const first = await open("D:/project", shell, draft);
  assert.deepEqual(calls[0], { cwd: "D:/project", title: "Shell", config: {
    menuItemId: "shell", mode: "command", bypassPermissions: true, initCommand: "start cli", shell: "pwsh", args: ["-NoProfile"],
  } });
  assert.deepEqual(drafts.takeSessionDraft(drafts.terminalDraftKey(first)), draft);
  const second = await open("D:/other", { ...shell, id: "agy", mode: "antigravity", agyAccountId: "saved-account", model: " model-x ", bypassPermissions: false }, draft);
  assert.deepEqual(calls[1].config, {
    menuItemId: "agy", mode: "antigravity", bypassPermissions: false, model: "model-x", agyAccountId: "saved-account",
    initCommand: "", shell: "", args: [],
  });
  const key = drafts.terminalDraftKey(second);
  assert.deepEqual(drafts.takeSessionDraft(key), { ...draft, autoSend: true });
  assert.equal(drafts.takeSessionDraft(key), null, "automatic send intent can only be consumed once");
});

test("terminal sends wait for text writes before committing and don't submit a failed write", async () => {
  const source = read("../src/terminalSessions.ts");
  const start = source.indexOf("export async function sendTerminalInput(");
  const end = source.indexOf("/** 向运行中的终端发送 Esc", start);
  const send = new Function("window", "encodeSoftMultilineTerminalChunks", `
    ${transformSync(source.slice(start, end).replace("export ", ""), { loader: "ts" }).code}
    return sendTerminalInput;
  `)({ setTimeout: (callback) => queueMicrotask(callback) }, (text) => [new TextEncoder().encode(text)]);
  const written = [];
  let error = "";
  let fail = false;
  let release;
  const pending = new Promise((resolve) => { release = resolve; });
  const tab = {
    status: () => "running", error: () => error, terminal: { options: {}, modes: {} }, input: pending,
    sendBytes(data) {
      this.input = this.input.then(() => {
        if (fail) error = "write failed";
        else written.push(new TextDecoder().decode(data));
      });
    },
  };
  const good = send(tab, "hello", { submit: true });
  await Promise.resolve();
  assert.deepEqual(written, []);
  release();
  assert.equal(await good, true);
  assert.deepEqual(written, ["hello", "\r"]);
  fail = true;
  assert.equal(await send(tab, "failed prompt", { submit: true }), false);
  assert.deepEqual(written, ["hello", "\r"]);

  // A tab with writeErrorSeq is not permanently bricked by an earlier unrelated transient error.
  const tabWithSeq = {
    status: () => "running",
    error: () => "stale clipboard error",
    writeErrorSeq: 0,
    terminal: { options: {}, modes: {} },
    input: Promise.resolve(),
    sendBytes(data) {
      this.input = this.input.then(() => {
        written.push(new TextDecoder().decode(data));
      });
    },
  };
  assert.equal(await send(tabWithSeq, "after transient err", { submit: true }), true);
  assert.deepEqual(written.slice(-2), ["after transient err", "\r"]);

  // If a write error occurs during the send itself, writeErrorSeq advances and send returns false.
  const tabFailingWrite = {
    status: () => "running",
    error: () => "",
    writeErrorSeq: 0,
    terminal: { options: {}, modes: {} },
    input: Promise.resolve(),
    sendBytes() {
      this.input = this.input.then(() => {
        this.writeErrorSeq += 1;
      });
    },
  };
  assert.equal(await send(tabFailingWrite, "boom", { submit: true }), false);

  // beforeText runs inside the transaction before text writes and can resolve final text or abort.
  const order = [];
  const tabHook = {
    status: () => "running",
    error: () => "",
    terminal: { options: {}, modes: {} },
    input: Promise.resolve().then(() => order.push("prior-input")),
    sendBytes(data) {
      this.input = this.input.then(() => {
        order.push(`write:${new TextDecoder().decode(data)}`);
      });
    },
  };
  assert.equal(
    await send(tabHook, "", {
      submit: true,
      beforeText: async () => {
        order.push("paste-images");
        return "请查看图片";
      },
    }),
    true,
  );
  assert.deepEqual(order, ["prior-input", "paste-images", "write:请查看图片", "write:\r"]);
  assert.equal(
    await send(tabHook, "ignored", {
      submit: true,
      beforeText: async () => null,
    }),
    false,
  );
});

test("Devin sends one Enter after a delayed prompt redraw; fill-only and closed tabs never submit", async () => {
  const src = read("../src/terminalSessions.ts");
  const part = (start, end) => src.slice(src.indexOf(start), src.indexOf(end, src.indexOf(start))).replace("export ", "");
  const js = transformSync(part("export async function sendTerminalInput(", "/** 向运行中的终端发送 Esc") +
    part("export async function waitForTerminalIdleSettle(", "function activeThreadTerminalTab("), { loader: "ts" }).code;
  for (const scenario of ["send", "fill", "closed"]) {
    let now = 1000;
    const writes = [];
    const tab = {
      cliKind: "devin", status: () => "running", error: () => "", lastOutputAt: 0, disposed: false,
      terminal: { options: { windowsPty: { backend: "conpty" } }, modes: {} },
      sendBytes: data => writes.push([new TextDecoder().decode(data), now]),
    };
    const clock = { setTimeout(fn, ms) {
      now += ms;
      if (now <= 1480) tab.lastOutputAt = now; // CLI still repainting while the PTY write is already resolved
      if (scenario === "closed") tab.disposed = true;
      queueMicrotask(fn);
    } };
    const send = new Function("window", "Date", "encodeSoftMultilineTerminalChunks", `${js}; return sendTerminalInput;`)(
      clock, { now: () => now }, text => [new TextEncoder().encode(text)],
    );
    assert.equal(await send(tab, "hello", { submit: scenario !== "fill" }), scenario !== "closed");
    assert.deepEqual(writes.map(([text]) => text), scenario === "send" ? ["hello", "\r"] : ["hello"]);
    if (scenario === "send") assert.ok(writes[1][1] >= 1480 + 180);
  }
});

test("AGY worldline waits for this PTY before the first write, never submits on timeout", async () => {
  const src = read("../src/components/TerminalSessionView.tsx");
  const body = src.slice(src.indexOf("  const waitForAgyStartupReady"), src.indexOf("  const sendPayloadToTerminal"));
  const check = async (settleAt, replaceAt = Infinity) => {
    let now = 0;
    const tab = { id: "new", status: () => now ? "running" : "starting", error: () => "" };
    const wait = new Function("deps", `const {Date, window, props, activeTerminalTab, isAgyMode,
      settledIdleSessionId, phaseSessionId, agyPhase, agyTurns, isRunningAgyPhase, disposedView} = deps;
      ${transformSync(body, {loader:"ts"}).code}; return waitForAgyStartupReady;`)({
      Date: { now: () => now }, window: { setTimeout: (fn, ms) => { now += ms; queueMicrotask(fn); } },
      props: { threadId: "t" }, activeTerminalTab: () => now < replaceAt ? tab : {}, isAgyMode: () => true,
      settledIdleSessionId: () => now >= settleAt ? "new" : "previous", phaseSessionId: () => "previous",
      agyPhase: () => "working", agyTurns: () => [{}], isRunningAgyPhase: p => p === "working", disposedView: false,
    });
    return [await wait("t", tab), now];
  };
  const [ready, elapsed] = await check(8100);
  assert.ok(ready && elapsed >= 8100, "history, stale phase and running PTY are not input readiness");
  assert.equal((await check(Infinity))[0], false);
  assert.equal((await check(8000, 300))[0], false);
});

test("a forwarded AGY draft waits for CLI readiness, attempts only once and survives a failed send", async () => {
  const source = read("../src/components/TerminalComposer.tsx");
  const section = (begin, end) => source.slice(source.indexOf(begin), source.indexOf(end, source.indexOf(begin)));
  const body = [
    section("  let draftThreadId", "  const flushInputResize"),
    section("  const empty", "  const insertTextAtCursor"),
    section("  const clearInput", "  const onKeyDown"),
  ].join("\n");
  const mount = new Function("props", "deps", `
    const isMobileViewport = () => false;
    const { createMemo, createSignal, createEffect, untrack, onSettled, window, terminalDraftKey, takeSessionDraft,
      saveSessionDraft, createImageAttachments, formatTerminalPromptWithPaths, dropTerminalQueuedPromptsMatching, showToast } = deps;
    ${transformSync(body, { loader: "ts" }).code}
    return { text, submit };
  `);
  const [autoState, setAutoState] = createSignal("waiting");
  const attempts = [];
  const settle = [];
  const key = drafts.terminalDraftKey("agy-ready");
  drafts.saveSessionDraft(key, "first prompt", [], true);
  const view = createRoot((dispose) => ({ dispose, ...mount({
    threadId: "agy-ready", agy: true, terminalReady: true,
    get autoSendState() { return autoState(); },
    onSend: async (payload, submit) => { attempts.push([payload, submit]); return attempts.length > 1; },
  }, {
    ...drafts, createMemo, createSignal, createEffect, untrack,
    onSettled: (fn) => settle.push(fn),
    window: { setTimeout: () => 1, clearTimeout: () => {}, setInterval: () => 1, clearInterval: () => {} },
    createImageAttachments: () => {
      const [images, set] = createSignal([]);
      return { images, set, clear: () => set([]) };
    },
    formatTerminalPromptWithPaths: (text) => text,
    dropTerminalQueuedPromptsMatching: () => {},
    showToast: () => {},
  }) }));
  settle.forEach((fn) => fn()); flush();
  assert.deepEqual(attempts, [], "PTY running is not enough to submit a prompt");
  setAutoState("ready"); flush();
  await Promise.resolve(); flush();
  assert.deepEqual(attempts, [["first prompt", true]]);
  assert.equal(view.text(), "first prompt");
  setAutoState("waiting"); flush(); setAutoState("ready"); flush();
  assert.equal(attempts.length, 1, "do not automatically retry an uncertain send");
  await view.submit(true); flush();
  assert.equal(view.text(), "");
  view.dispose();
});

test("Composer restores on switch and remount, clears sent drafts, and saves under the departing session", () => {
  const source = read("../src/components/Composer.tsx");
  const init = source.slice(source.indexOf("  let draftThreadId"), source.indexOf("  const [cursor"));
  const start = source.lastIndexOf("  createEffect(", source.indexOf("saveSessionDraft(draftThreadId"));
  const lifecycle = source.slice(start, source.indexOf("  const currentQueuedPrompts"));
  const mount = new Function("state", "api", `
    const props = {};
    const threadId = () => props.threadId ?? state.currentId ?? "";
    const { createEffect, createSignal, untrack, onCleanup, saveSessionDraft, takeSessionDraft, rememberPromptDraft } = api;
    ${transformSync(init, { loader: "ts" }).code}
    const [images, set] = createSignal(initialDraft?.images ?? []);
    const attach = { images, set };
    const setCursor = () => {}, setSlashStart = () => {}, setHistoryOpen = () => {}, resizeInput = () => {};
    ${transformSync(lifecycle, { loader: "ts" }).code}
    return { text, setText, attach };
  `);
  const [currentId, setCurrentId] = createSignal("first");
  const state = { get currentId() { return currentId(); } };
  const api = { ...drafts, createEffect, createSignal, untrack, onCleanup };
  let composer, dispose;
  createRoot((cleanup) => { dispose = cleanup; composer = mount(state, api); });
  flush();
  composer.setText("first draft");
  composer.attach.set([{ name: "file.txt", mimeType: "text/plain", data: "xyz" }]);
  setCurrentId("second"); flush();
  assert.equal(composer.text(), "");
  composer.setText("second draft");
  setCurrentId("first"); flush();
  assert.equal(composer.text(), "first draft");
  assert.equal(composer.attach.images()[0].name, "file.txt");
  composer.setText("");
  composer.attach.set([]);
  setCurrentId("second"); flush();
  assert.equal(composer.text(), "second draft");
  setCurrentId("first"); flush();
  assert.equal(composer.text(), "");
  composer.setText("survives unmount");
  setCurrentId(null); flush();
  dispose();
  assert.equal(drafts.takeSessionDraft(null), null);
  setCurrentId("first"); flush();
  createRoot((cleanup) => { dispose = cleanup; composer = mount(state, api); });
  assert.equal(composer.text(), "survives unmount");
  dispose();
});

test("openNewSession inherits terminal menu from the originating terminal session like normal models", () => {
  const utilsMod = { exports: {} };
  new Function("module", "exports", transformSync(read("../src/utils.ts"), {
    loader: "ts", format: "cjs",
  }).code)(utilsMod, utilsMod.exports);
  const { resolveTerminalMenuId } = utilsMod.exports;

  const menus = [
    { id: "m-agy-default", name: "反重力默认", mode: "antigravity", bypassPermissions: true, model: "", command: "", shell: "", args: [] },
    { id: "m-agy-work", name: "反重力工作号", mode: "antigravity", bypassPermissions: true, model: "", agyAccountId: "acc-work", command: "", shell: "", args: [] },
    { id: "m-codex", name: "Codex CLI", mode: "codex", bypassPermissions: true, model: "gpt-5", command: "", shell: "", args: [] },
    { id: "m-devin", name: "Devin CLI", mode: "devin", bypassPermissions: true, model: "", command: "", shell: "", args: [] },
    { id: "m-claude", name: "Claude Code", mode: "command", command: "claude", shell: "pwsh", args: ["-NoLogo"] },
  ];

  // 1. Explicit menuItemId wins even if preset settings changed later.
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "旧标题", terminalConfig: { menuItemId: "m-codex", mode: "codex", model: "old-model", initCommand: "", shell: "", args: [] } },
      menus,
    ),
    "m-codex",
  );
  // 2. Deleted menuItemId returns undefined (never hijacks another menu item).
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "已删除", terminalConfig: { menuItemId: "m-deleted", mode: "codex", model: "gpt-5", initCommand: "", shell: "", args: [] } },
      menus,
    ),
    undefined,
  );
  // 3. Plain terminal (no terminalConfig) and non-terminal threads do not inherit a menu item.
  assert.equal(resolveTerminalMenuId({ terminalThread: true, title: "终端", terminalConfig: null }, menus), undefined);
  assert.equal(resolveTerminalMenuId({ terminalThread: false, title: "Chat", terminalConfig: { menuItemId: "m-codex", initCommand: "", shell: "", args: [] } }, menus), undefined);
  // 4. Legacy threads (no menuItemId) match pinned account before unpinned, and match exact command presets.
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "反重力", terminalConfig: { mode: "antigravity", agyAccountId: "acc-work", initCommand: "", shell: "", args: [] } },
      menus,
    ),
    "m-agy-work",
  );
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "反重力", terminalConfig: { mode: "antigravity", agyAccountId: "acc-personal", initCommand: "", shell: "", args: [] } },
      menus,
    ),
    "m-agy-default",
  );
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "Claude Code", terminalConfig: { mode: "command", initCommand: "claude", shell: "pwsh", args: ["-NoLogo"] } },
      menus,
    ),
    "m-claude",
  );
  assert.equal(
    resolveTerminalMenuId(
      { terminalThread: true, title: "自定义", terminalConfig: { mode: "command", initCommand: "npm run dev", shell: "", args: [] } },
      menus,
    ),
    undefined,
  );

  // 5. Exercise real openNewSession from src/store.ts across terminal, plain terminal, and normal chat sessions.
  const storeSource = read("../src/store.ts");
  const start = storeSource.indexOf("export function openNewSession(");
  const end = storeSource.indexOf("/** HomeView 挂载时取走一次继承种子。", start);
  const openNewSession = new Function("deps", `
    const { state, setState, isFateTheme, drawChapter, isScratch, lastUsed, resolveTerminalMenuId, threadSnapshots, closeThread, setView, inheritSessionDelegateDraft } = deps;
    ${transformSync(storeSource.slice(start, end).replace("export ", ""), { loader: "ts" }).code}
    return openNewSession;
  `);

  const state = {
    theme: "ink-dark",
    fateChapter: null,
    currentId: null,
    cwd: "",
    title: "",
    agentKind: "lyra",
    model: "p/session-model",
    mode: "build",
    reasoningEffort: "high",
    roamingPeer: null,
    pendingNewSessionSeed: null,
    homeComposerFocusAt: 0,
    settings: { terminalMenuItems: menus },
    threads: [
      { id: "t-codex", title: "Codex CLI", cwd: "D:/repo-a", terminalThread: true, terminalConfig: { menuItemId: "m-codex", mode: "codex", model: "gpt-5", initCommand: "", shell: "", args: [] } },
      { id: "t-plain", title: "终端", cwd: "D:/repo-b", terminalThread: true, terminalConfig: null },
      { id: "t-chat", title: "普通会话", cwd: "D:/repo-c", terminalThread: false, agentKind: "lyra", model: "p/session-model" },
    ],
  };
  const invokeOpen = openNewSession({
    state,
    setState: (fn) => fn(state),
    isFateTheme: () => false,
    drawChapter: () => null,
    isScratch: () => false,
    lastUsed: { agentKind: () => "lyra", model: () => "p/last-model", mode: () => "build", reasoningEffort: () => "" },
    resolveTerminalMenuId,
    threadSnapshots: new Map(),
    closeThread: () => { state.currentId = null; },
    setView: () => {},
    inheritSessionDelegateDraft: (threadId) => {
      state.inheritedDelegateFrom = [...(state.inheritedDelegateFrom ?? []), threadId];
    },
  });

  // From terminal preset session -> inherits that session's terminalMenuId + cwd
  state.currentId = "t-codex";
  state.cwd = "D:/repo-a";
  invokeOpen();
  assert.equal(state.pendingNewSessionSeed?.cwd, "D:/repo-a");
  assert.equal(state.pendingNewSessionSeed?.terminalMenuId, "m-codex");

  // From plain terminal session -> terminalMenuId is undefined, falls back to lastUsed model
  state.currentId = "t-plain";
  state.cwd = "D:/repo-b";
  invokeOpen();
  assert.equal(state.pendingNewSessionSeed?.cwd, "D:/repo-b");
  assert.equal(state.pendingNewSessionSeed?.terminalMenuId, undefined);
  assert.equal(state.pendingNewSessionSeed?.model, "p/last-model");

  // From normal chat session -> terminalMenuId is undefined, inherits chat session's own model (not lastUsed)
  state.currentId = "t-chat";
  state.cwd = "D:/repo-c";
  state.agentKind = "lyra";
  state.model = "p/session-model";
  invokeOpen();
  assert.equal(state.pendingNewSessionSeed?.cwd, "D:/repo-c");
  assert.equal(state.pendingNewSessionSeed?.terminalMenuId, undefined);
  assert.equal(state.pendingNewSessionSeed?.model, "p/session-model");
  // Clicking new session from an existing conversation must inherit its planner/delegate config.
  assert.deepEqual(state.inheritedDelegateFrom, ["t-codex", "t-plain", "t-chat"]);
  // On the draft page (no current session) the draft is left untouched.
  invokeOpen();
  assert.deepEqual(state.inheritedDelegateFrom, ["t-codex", "t-plain", "t-chat"]);
});
