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
    mode: "command", bypassPermissions: true, initCommand: "start cli", shell: "pwsh", args: ["-NoProfile"],
  } });
  assert.deepEqual(drafts.takeSessionDraft(drafts.terminalDraftKey(first)), draft);
  const second = await open("D:/other", { ...shell, id: "agy", mode: "antigravity", agyAccountId: "saved-account", model: " model-x ", bypassPermissions: false }, draft);
  assert.deepEqual(calls[1].config, {
    mode: "antigravity", bypassPermissions: false, model: "model-x", agyAccountId: "saved-account",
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
    const { createEffect, createSignal, untrack, onCleanup, saveSessionDraft, takeSessionDraft, rememberPromptDraft } = api;
    ${init}
    const [images, set] = createSignal(initialDraft?.images ?? []);
    const attach = { images, set };
    const setCursor = () => {}, setSlashStart = () => {}, setHistoryOpen = () => {};
    ${lifecycle}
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
