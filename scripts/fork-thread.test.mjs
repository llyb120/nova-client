// Run: node --test scripts/fork-thread.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";
import ts from "typescript";
import { createEffect, createMemo, createRoot, createSignal, createStore, flush, onCleanup } from "@solidjs/signals";
import { chainGroupAnchor } from "../src/threadDisplay.ts";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const chat = read("../src/components/ChatView.tsx");
const compile = (source) => ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;
function load(path, dependencies, globals = {}) {
  const exports = {};
  vm.runInNewContext(compile(read(path)), { exports, require: (name) => {
    assert.ok(name in dependencies, `unexpected dependency: ${name}`);
    return dependencies[name];
  }, ...globals });
  return exports;
}
function between(start, end) {
  const from = chat.indexOf(start), to = chat.indexOf(end, from);
  assert.ok(from >= 0 && to > from);
  return chat.slice(from, to);
}
const logic = compile(
  between("  const [forkSourceId,", "  // worktree 会话的 cwd"),
);
function mount(t, { fork = async () => ({ id: "copy-stage" }), refresh = async () => {} } = {}) {
  const [state, setState] = createStore({
    currentId: "stage",
    settings: { sessionShortcuts: [{ id: "u", keys: "Ctrl+Shift+U", action: "openUnread", target: "" }] },
    running: { stage: true },
    threads: [
      { id: "root", title: "整链根标题" },
      { id: "stage", title: "子 Agent", parentThreadId: "root", subagent: true },
      { id: "sibling", title: "兄弟", parentThreadId: "root" },
      { id: "other", title: "另一会话" },
    ],
  });
  const calls = [];
  const { api } = load("../src/ipc.ts", { "@tauri-apps/api/core": { invoke: async (command, args) => {
    calls.push([command, { ...args }]);
    assert.equal(command, "fork_thread", "fork must not rename, stop, or send a prompt");
    return fork(args);
  } } });
  let keydown, toggles = 0;
  const shortcuts = load("../src/sessionShortcuts.ts", {
    "solid-js": { onSettled: (fn) => fn() },
    "./store": { state, ALL_AGENT_KINDS: [] },
    "./ipc": { api },
  }, { HTMLElement: class {}, window: { addEventListener: (_, fn) => { keydown = fn; } } });
  shortcuts.mountSessionShortcuts({ allowedActions: ["openUnread"], onOpenUnread: () => { toggles++; } });
  const ui = createRoot((dispose) => {
    t.after(dispose);
    return new Function("createSignal", "createMemo", "createEffect", "flush", "onCleanup", "state", "currentMeta", "chainGroupAnchor", "api", "refreshThreads", "openThread", "setShortcutCaptureActive", `${logic}
      return { startFork, closeFork, submitFork, forkSourceId, forkTitle, setForkTitle, forkBusy, forkError, forkedId, forkUnavailable };`
    )(createSignal, createMemo, createEffect, flush, onCleanup, state, () => state.threads.find((thread) => thread.id === state.currentId), chainGroupAnchor, api,
      async () => { calls.push(["refresh"]); await refresh(); },
      async (id) => { calls.push(["open", id]); }, shortcuts.setShortcutCaptureActive);
  });
  flush();
  return { ...ui, state, setState, calls, toggles: () => toggles,
    shortcut: () => keydown({ key: "U", code: "KeyU", ctrlKey: true, altKey: false, shiftKey: true, metaKey: false, target: null, preventDefault() {}, stopPropagation() {} }),
  };
}

test("fork IPC uses frozen Stage id and root default title; running/subagent records remain forkable", async (t) => {
  let resolve;
  const ui = mount(t, { fork: () => new Promise((done) => { resolve = done; }) });
  const original = JSON.stringify(ui.state.threads);
  ui.startFork(); flush();
  assert.equal(ui.forkTitle(), "整链根标题 (fork)");
  ui.setForkTitle("  独立副本  ");
  ui.setState(s => { s.currentId = "other"; }); flush();
  ui.startFork();
  const pending = ui.submitFork();
  ui.closeFork();
  await ui.submitFork();
  assert.equal(ui.forkSourceId(), "stage");
  assert.equal(ui.forkBusy(), true);
  assert.deepEqual(ui.calls, [["fork_thread", { threadId: "stage", title: "独立副本" }]]);
  resolve({ id: "copy-stage" });
  await pending;
  assert.deepEqual(ui.calls.slice(1), [["refresh"], ["open", "copy-stage"]]);
  assert.equal(ui.forkSourceId(), null);
  assert.equal(ui.forkBusy(), false);
  assert.equal(JSON.stringify(ui.state.threads), original);
  assert.equal(ui.state.running.stage, true);
});

test("blank names do not submit; rejection keeps dialog/input; refresh retry does not duplicate a created copy", async (t) => {
  let rejectFork = true, rejectRefresh = true;
  const ui = mount(t, {
    fork: async () => { if (rejectFork) throw new Error("整链不允许 fork"); return { id: "copy-stage" }; },
    refresh: async () => { if (rejectRefresh) throw new Error("列表刷新失败"); },
  });
  ui.startFork();
  ui.setForkTitle(" \t "); flush();
  await ui.submitFork();
  assert.deepEqual(ui.calls, []);
  ui.setForkTitle("保留输入"); flush();
  await ui.submitFork();
  assert.equal(ui.forkSourceId(), "stage");
  assert.equal(ui.forkTitle(), "保留输入");
  assert.equal(ui.forkBusy(), false);
  assert.match(ui.forkError(), /整链不允许 fork/);
  rejectFork = false;
  await ui.submitFork();
  assert.equal(ui.forkedId(), "copy-stage");
  assert.equal(ui.forkTitle(), "保留输入");
  assert.match(ui.forkError(), /副本已创建.*列表刷新失败/);
  rejectRefresh = false;
  await ui.submitFork();
  assert.equal(ui.calls.filter(([command]) => command === "fork_thread").length, 2);
  assert.deepEqual(ui.calls.at(-1), ["open", "copy-stage"]);
  assert.equal(ui.forkSourceId(), null);
});

test("roaming nodes are blocked; the open fork modal pauses session shortcuts", (t) => {
  const ui = mount(t);
  for (const patch of [{ roamingRole: "guest" }, { roamingRole: "host" }]) {
    ui.setState(s => { Object.assign(s.threads[1], patch); }); flush();
    assert.equal(ui.forkUnavailable(), true);
    ui.startFork();
    assert.equal(ui.forkSourceId(), null);
  }
  ui.setState(s => { s.threads[1].roamingRole = null; }); flush();
  ui.startFork(); flush();
  ui.shortcut();
  assert.equal(ui.toggles(), 0);
  ui.closeFork(); flush();
  assert.equal(ui.forkSourceId(), null);
  ui.shortcut();
  assert.equal(ui.toggles(), 1, "normal session shortcuts are restored after closing");
});

test("dialog contracts: native modal focus, name input, Enter/IME, Escape/cancel, scope disclosure", () => {
  const dialog = between("      <Show when={forkSourceId()}>", "      <Show when={!isSubagent() && showShare()");
  for (const pattern of [/<Portal>/, /<dialog/, /aria-labelledby="fork-dialog-title"/, /aria-describedby="fork-dialog-description"/,
    /ref={mountForkDialog\(\)}/, /autofocus/, /<form/, /onSubmit=.*submitFork\(\)/,
    /onCancel=.*preventDefault\(\); closeFork\(\)/, /event\.key === "Enter" && event\.isComposing/,
    /type="button".*onClick={closeFork}>取消/, /type="submit".*disabled={forkBusy\(\) \|\| !forkTitle\(\)\.trim\(\)}/,
    /role="alert"/, /全部 Stage/, /原会话和正在运行的任务不受影响/, /同一工作目录，不复制文件/]) assert.match(dialog, pattern);
  const mountDialog = between("  const mountForkDialog =", "  // worktree 会话的 cwd");
  assert.match(mountDialog, /onSettled\(/);
  assert.match(mountDialog, /dialog\.showModal\(\)/);
  assert.match(mountDialog, /return \(\) => dialog\.close\(\)/);
  const card = readFileSync(new URL("../src/components/CurrentSessionCard.tsx", import.meta.url), "utf8");
  const tabs = readFileSync(new URL("../src/components/SessionTabs.tsx", import.meta.url), "utf8");
  const active=card.indexOf("<Show when={bridge()?.canFork && bridge()?.forkSession}>");
  const context=tabs.indexOf("<Show when={m().activeBridge?.canFork && m().activeBridge?.forkSession}>");
  assert.ok(active >= 0 && context >= 0);
  const cardAction=card.slice(active,card.indexOf("</Show>",active));
  const tabAction=tabs.slice(context,tabs.indexOf("</Show>",context));
  assert.match(chat,/canFork: !!meta && !forkUnavailable\(\)/);
  assert.match(chat,/forkSession: startFork/);
  assert.match(cardAction,/bridge\(\)!\.forkSession!\(\)/);
  assert.match(tabAction,/fork\?\.\(\)/);
  assert.doesNotMatch(cardAction+tabAction,/isSubagent|isRunning/);
});
