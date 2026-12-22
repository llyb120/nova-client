import assert from "node:assert/strict";
import { test } from "node:test";
import { build } from "esbuild";

const bundled = await build({
  stdin: {
    resolveDir: process.cwd(),
    loader: "ts",
    contents: `
      export * from './src/terminalPromptQueue';
      export * from './src/promptDraft';
      export { state, setState } from './src/store';
      export { api, pasteCalls, setNextPasteResult } from './src/ipc';
      export { getTerminalGroup, sentInputs, setFakeTabCli, setFakeTabMirror, setSendInputResult, reclaimGuards } from './src/terminalSessions';
      export { briefState, setNextBrief } from './src/orchestrator';
      export { flush } from 'solid-js';
    `,
  },
  bundle: true,
  write: false,
  platform: "browser",
  format: "esm",
  conditions: ["browser", "development"],
  plugins: [
    {
      name: "terminal-queue-fixture",
      setup(builder) {
        builder.onResolve(
          { filter: /^(?:\.\/store|\.\/ipc|\.\/terminalSessions|\.\/agyTerminalPrompt|\.\/orchestrator)$/ },
          ({ path }) => ({ path, namespace: "fixture" }),
        );
        builder.onResolve({ filter: /^\.\/src\/store$/ }, () => ({
          path: "./store",
          namespace: "fixture",
        }));
        builder.onResolve({ filter: /^\.\/src\/ipc$/ }, () => ({
          path: "./ipc",
          namespace: "fixture",
        }));
        builder.onResolve({ filter: /^\.\/src\/terminalSessions$/ }, () => ({
          path: "./terminalSessions",
          namespace: "fixture",
        }));
        builder.onResolve({ filter: /^\.\/src\/orchestrator$/ }, () => ({
          path: "./orchestrator",
          namespace: "fixture",
        }));
        builder.onLoad({ filter: /.*/, namespace: "fixture" }, ({ path }) => ({
          loader: "js",
          resolveDir: process.cwd(),
          contents: {
            "./store": `
              import { createStore } from 'solid-js';
              export const [state, setState] = createStore({ running: {}, threads: [] });
            `,
            "./ipc": `
              export const pendingCalls = [];
              export const pasteCalls = [];
              let nextPasteResult = null;
              export function setNextPasteResult(res) {
                nextPasteResult = res;
              }
              export const api = {
                setPromptQueuePending: async (threadId, pending) => {
                  pendingCalls.push({ threadId, pending });
                },
                saveTerminalAttachments: async (imgs) => imgs.map((img, i) => '/tmp/' + i + '-' + img.name),
                pasteAgyTerminalImages: async (id, paths) => {
                  pasteCalls.push({ id, paths });
                  if (typeof nextPasteResult === 'function') return nextPasteResult(id, paths);
                  if (nextPasteResult) return nextPasteResult;
                  return { pastedPaths: [...paths], fallbackPaths: [] };
                },
              };
            `,
            "./terminalSessions": `
              import { createSignal } from 'solid-js';
              const tabStatus = createSignal('running');
              const [cliReady, setCliReady] = createSignal(true);
              const fakeTab = {
                id: 'tab-1',
                disposed: false,
                mirror: false,
                allowInitialAutoSend: false,
                status: tabStatus[0],
                error: () => '',
                terminal: { options: { disableStdin: false } },
                cliKind: null,
                cliReady,
                setCliReady,
              };
              export const sentInputs = [];
              export const reclaimGuards = [];
              let nextSendResult = true;
              export function setSendInputResult(ok) {
                nextSendResult = ok;
              }
              export function setFakeTabCli(kind, ready) {
                fakeTab.cliKind = kind;
                setCliReady(ready);
              }
              export function setFakeTabMirror(mirror, allowInitialAutoSend = false) {
                fakeTab.mirror = mirror;
                fakeTab.allowInitialAutoSend = allowInitialAutoSend;
              }
              export function getTerminalGroup() {
                return { tabs: () => [fakeTab] };
              }
              export async function sendTerminalInput(_tab, payload, options) {
                let finalPayload = payload;
                if (options && typeof options.beforeText === 'function') {
                  const resolved = await options.beforeText();
                  if (resolved === null) return false;
                  finalPayload = resolved;
                }
                sentInputs.push({ payload: finalPayload, options });
                return nextSendResult;
              }
              export function registerTerminalReclaimGuard(guard) {
                reclaimGuards.push(guard);
                return () => {
                  const idx = reclaimGuards.indexOf(guard);
                  if (idx >= 0) reclaimGuards.splice(idx, 1);
                };
              }
            `,
            "./agyTerminalPrompt": `
              export function formatTerminalPromptWithPaths(text, paths) {
                const t = text.trim();
                if (!paths.length) return t;
                return t ? t + '\\n\\n附件文件：\\n' + paths.map(p => '- ' + p).join('\\n') : '请查看以下附件文件：\\n' + paths.map(p => '- ' + p).join('\\n');
              }
              export function partitionAgyAttachmentPaths(paths) {
                const nativeImagePaths = [];
                const fallbackPaths = [];
                for (const p of paths) {
                  if (/\\.(png|jpe?g|gif|webp|bmp|tiff?|svg)$/i.test(p)) nativeImagePaths.push(p);
                  else fallbackPaths.push(p);
                }
                return { nativeImagePaths, fallbackPaths };
              }
              export function formatAgyPromptAfterImagePaste(text, pastedCount, fallbackPaths, submit) {
                if (fallbackPaths.length > 0) return formatTerminalPromptWithPaths(text, fallbackPaths);
                const t = text.trim();
                if (t) return t;
                return pastedCount > 0 && submit ? '请查看图片' : '';
              }
              export function isAgySlashUiCommand(text) {
                const t = text.trim();
                if (!t.startsWith('/')) return false;
                const parts = t.split(/\\s+/);
                if (parts.length <= 1) return true;
                return parts[0].toLowerCase() === '/clear';
              }
            `,
            "./orchestrator": `
              export const briefState = { prepared: [], committed: 0, rolledBack: 0, resetThreads: [], nextBrief: null };
              export function setNextBrief(text) {
                briefState.nextBrief = text;
              }
              export async function prepareTerminalPromptWithDelegateBrief(threadId, payload) {
                briefState.prepared.push({ threadId, payload });
                const brief = briefState.nextBrief;
                if (!brief) {
                  return { payload, injected: false, commit: () => {}, rollback: () => {} };
                }
                return {
                  payload: brief + '\\n\\n' + payload,
                  injected: true,
                  commit: () => { briefState.committed += 1; },
                  rollback: () => { briefState.rolledBack += 1; },
                };
              }
              export function resetBriefSentRevision(threadId) {
                briefState.resetThreads.push(threadId);
              }
            `,
          }[path],
        }));
      },
    },
  ],
});

const mod = await import(
  `data:text/javascript;base64,${Buffer.from(bundled.outputFiles[0].text).toString("base64")}`
);

test("a model-bound continuation waits for idle and confirmation, survives failure and respects stop", async () => {
  const tid = "agy-switch", model = "gemini-4-neon-high", log = [];
  const tick = async () => { mod.flush(); await new Promise(setImmediate); mod.flush(); };
  const unregister = mod.registerTerminalQueueDispatcher(tid, async (item,steer) => {
    log.push([item.text,item.images[0].name,steer,mod.switchingAgyModel(tid)]);
    return true;
  });
  let gate = Promise.withResolvers();
  mod.api.switchAgyTerminalModel = async (...args) => { log.push(args); return gate.promise; };
  mod.setFakeTabCli("antigravity",true);
  try {
    mod.setState(s=>{s.running[tid]=true;});
    mod.enqueueTerminalPrompt(tid,"continue",[{name:"shot.png"}],"test-switch",model);
    await tick();
    const item = mod.terminalQueuedPrompts()[0];
    assert.equal(await mod.dispatchTerminalQueuedPrompt(item,true),false);
    assert.deepEqual(log,[]);
    mod.setState(s=>{s.running[tid]=false;});
    await tick();
    assert.deepEqual(log,[[tid,"tab-1",model]]);
    assert.equal(mod.switchingAgyModel(tid),true);
    gate.reject(Error("no acknowledgement"));
    await tick();
    assert.ok(mod.terminalQueueFailedIds().has(item.id));
    assert.equal(log.length,1);
    gate = Promise.withResolvers();
    const retry = mod.dispatchTerminalQueuedPrompt(item);
    mod.holdTerminalPromptQueue(tid);
    await tick();
    gate.resolve("Gemini 4 Neon (High)");
    assert.equal(await retry,false);
    await tick();
    assert.equal(log.length,2);
    mod.releaseTerminalPromptQueue(tid);
    await tick();
    assert.deepEqual(log.at(-1),["continue","shot.png",false,false]);
    assert.equal(mod.terminalQueuedPrompts().length,0);
  } finally {
    unregister();
    mod.clearTerminalPromptQueue(tid);
    mod.clearTerminalPromptDispatched(tid);
    mod.setFakeTabCli(null,true);
    delete mod.api.switchAgyTerminalModel;
    await tick();
  }
});

test("terminal prompt queue supports FIFO auto-dispatch, steer (Alt+M), hold, withdraw, and failure retry", async () => {
  const tid = "term-thread-1";
  const dispatched = [];
  let failNext = false;

  const unregister = mod.registerTerminalQueueDispatcher(tid, async (item, steerNow) => {
    if (failNext) {
      failNext = false;
      return false;
    }
    dispatched.push({ id: item.id, text: item.text, steerNow });
    if (!steerNow) {
      mod.setTerminalQueueViewBusy(tid, true);
    }
    return true;
  });

  try {
    // 1. Running turn: enqueue two prompts without auto-dispatching.
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();

    mod.enqueueTerminalPrompt(tid, "first queued", [], "tq-1");
    mod.enqueueTerminalPrompt(tid, "second queued", [], "tq-2");
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(dispatched.length, 0);
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["tq-1", "tq-2"],
    );

    // 2. Steer immediately (empty-input Enter -> Alt+M) sends head while running.
    const steered = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], true);
    mod.flush();
    assert.equal(steered, true);
    assert.deepEqual(dispatched, [{ id: "tq-1", text: "first queued", steerNow: true }]);
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["tq-2"],
    );

    // 3. Enqueue another item, then hold (e.g. Stop pressed): idle transition must NOT auto-dispatch.
    mod.enqueueTerminalPrompt(tid, "third queued", [], "tq-3");
    mod.holdTerminalPromptQueue(tid);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(dispatched.length, 1);

    // 4. Withdraw tq-2, release hold -> tq-3 auto-dispatches once and marks busy synchronously.
    const removed = mod.removeTerminalQueuedPrompt("tq-2");
    assert.equal(removed.text, "second queued");
    mod.enqueueTerminalPrompt(tid, "fourth queued", [], "tq-4");
    mod.releaseTerminalPromptQueue(tid);
    mod.flush();
    await new Promise(setImmediate);
    assert.deepEqual(dispatched.slice(1), [{ id: "tq-3", text: "third queued", steerNow: false }]);
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["tq-4"],
    );

    // 5. While busy, tq-4 waits; when busy clears and dispatcher fails once, item stays in failedQueueIds.
    failNext = true;
    mod.setTerminalQueueViewBusy(tid, false);
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.terminalQueueFailedIds().has("tq-4"), true);
    assert.equal(mod.terminalQueuedPrompts().length, 1);

    // Manual retry succeeds and drains the queue.
    const retried = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], false);
    mod.flush();
    assert.equal(retried, true);
    assert.equal(mod.terminalQueueFailedIds().has("tq-4"), false);
    assert.equal(mod.terminalQueuedPrompts().length, 0);
  } finally {
    mod.setTerminalQueueViewBusy(tid, false);
    mod.clearTerminalPromptQueue(tid);
    unregister();
  }
});

test("background fallback dispatch holds remaining queued items until running transitions instead of dumping all at once", async () => {
  const tid = "term-bg-thread";
  mod.sentInputs.length = 0;

  try {
    // 1. Thread is running while view is NOT mounted (user switched away).
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();

    mod.enqueueTerminalPrompt(tid, "bg first", [], "bg-1");
    mod.enqueueTerminalPrompt(tid, "bg second", [], "bg-2");
    mod.enqueueTerminalPrompt(tid, "bg third", [], "bg-3");
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0);

    // 2. Turn finishes in background -> ONLY bg-1 dispatches; bg-2 & bg-3 MUST wait in queue!
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);

    assert.deepEqual(
      mod.sentInputs.map((x) => x.payload),
      ["bg first"],
    );
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["bg-2", "bg-3"],
    );
    assert.equal(mod.isTerminalPromptPendingStart(tid), true);

    // 3. Backend acknowledges running=true -> pendingStart clears, running holds bg-2 & bg-3.
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.isTerminalPromptPendingStart(tid), false);
    assert.equal(mod.sentInputs.length, 1);

    // 4. Turn finishes -> ONLY bg-2 dispatches; bg-3 still waits.
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.deepEqual(
      mod.sentInputs.map((x) => x.payload),
      ["bg first", "bg second"],
    );
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["bg-3"],
    );
  } finally {
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("switching away from a view before backend running catches up preserves pendingStart and does not drop queued items", async () => {
  const tid = "term-switch-thread";
  mod.sentInputs.length = 0;

  try {
    // View sent a prompt optimistically (viewBusy + pendingStart) before state.running[tid] turned true.
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.setTerminalQueueViewBusy(tid, true);
    mod.markTerminalPromptDispatched(tid, 120);
    mod.enqueueTerminalPrompt(tid, "queued after send", [], "sw-1");
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0);

    // Simulate TerminalSessionView unmount on thread switch: clear viewBusy with preservePendingStart.
    mod.setTerminalQueueViewBusy(tid, false, { preservePendingStart: true });
    mod.flush();
    await new Promise(setImmediate);

    // Queued item must NOT dump immediately on unmount!
    assert.equal(mod.sentInputs.length, 0);
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["sw-1"],
    );

    // If backend running never arrived, pendingStart auto-heals after timeout and dispatches cleanly.
    await new Promise((r) => setTimeout(r, 160));
    mod.flush();
    await new Promise(setImmediate);
    assert.deepEqual(
      mod.sentInputs.map((x) => x.payload),
      ["queued after send"],
    );
    assert.equal(mod.terminalQueuedPrompts().length, 0);
  } finally {
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("background dispatch waits for Antigravity CLI startup readiness before writing queued prompt", async () => {
  const tid = "term-agy-startup";
  mod.sentInputs.length = 0;

  try {
    mod.setFakeTabCli("antigravity", false);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.enqueueTerminalPrompt(tid, "wait until agy ready", [], "agy-start-1");
    mod.flush();
    await new Promise(setImmediate);

    assert.equal(mod.sentInputs.length, 0);
    assert.deepEqual(
      mod.terminalQueuedPrompts().map((i) => i.id),
      ["agy-start-1"],
    );

    mod.setFakeTabCli("antigravity", true);
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);

    assert.deepEqual(
      mod.sentInputs.map((x) => x.payload),
      ["wait until agy ready"],
    );
    assert.equal(mod.terminalQueuedPrompts().length, 0);
  } finally {
    mod.setFakeTabCli(null, true);
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("background fallback dispatch injects pending delegate brief and rolls back on PTY write failure", async () => {
  const tid = "term-agy-brief-bg";
  mod.sentInputs.length = 0;
  mod.briefState.prepared.length = 0;
  mod.briefState.committed = 0;
  mod.briefState.rolledBack = 0;

  try {
    mod.setFakeTabCli("antigravity", true);
    mod.setNextBrief("[指挥配置已更新 · 第 2 版]");
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();

    mod.enqueueTerminalPrompt(tid, "请先自己规划方案再让 GPT 实现", [], "bg-brief-1");
    mod.flush();

    // Fail the first PTY write -> brief must roll back and item stay queued/failed.
    mod.setSendInputResult(false);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);

    assert.equal(mod.briefState.prepared.length, 1);
    assert.equal(mod.briefState.rolledBack, 1);
    assert.equal(mod.briefState.committed, 0);
    assert.equal(mod.terminalQueueFailedIds().has("bg-brief-1"), true);

    // Retry succeeds -> brief is injected and committed cleanly.
    mod.setSendInputResult(true);
    const ok = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], false);
    mod.flush();
    assert.equal(ok, true);
    assert.equal(mod.briefState.committed, 1);
    assert.equal(
      mod.sentInputs.at(-1)?.payload,
      "[指挥配置已更新 · 第 2 版]\n\n请先自己规划方案再让 GPT 实现",
    );
  } finally {
    mod.setSendInputResult(true);
    mod.setNextBrief(null);
    mod.setFakeTabCli(null, true);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("background fallback dispatch pastes Antigravity images natively and degrades cleanly on fallback", async () => {
  const tid = "term-agy-img-bg";
  mod.sentInputs.length = 0;
  mod.pasteCalls.length = 0;
  mod.setNextPasteResult(null);

  try {
    mod.setFakeTabCli("antigravity", true);
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();

    // 1. Mixed image + pdf -> image pasted natively, only pdf formatted as attachment path.
    mod.enqueueTerminalPrompt(
      tid,
      "看下这个错误",
      [
        { name: "shot.png", mimeType: "image/png", data: "AA==" },
        { name: "report.pdf", mimeType: "application/pdf", data: "BB==" },
      ],
      "bg-img-1",
    );
    mod.flush();
    const ok1 = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], false);
    assert.equal(ok1, true);
    assert.deepEqual(mod.pasteCalls.at(-1), { id: "tab-1", paths: ["/tmp/0-shot.png"] });
    assert.equal(mod.sentInputs.at(-1)?.payload, "看下这个错误\n\n附件文件：\n- /tmp/1-report.pdf");

    // 2. Image-only prompt -> pasted natively and supplies minimal submit prompt text.
    mod.enqueueTerminalPrompt(
      tid,
      "",
      [{ name: "only.png", mimeType: "image/png", data: "AA==" }],
      "bg-img-2",
    );
    mod.flush();
    const ok2 = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], false);
    assert.equal(ok2, true);
    assert.equal(mod.sentInputs.at(-1)?.payload, "请查看图片");

    // 3. Native paste fails -> falls back cleanly to attachment path format.
    mod.setNextPasteResult({ pastedPaths: [], fallbackPaths: ["/tmp/0-fail.png"] });
    mod.enqueueTerminalPrompt(
      tid,
      "帮看图",
      [{ name: "fail.png", mimeType: "image/png", data: "AA==" }],
      "bg-img-3",
    );
    mod.flush();
    const ok3 = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], false);
    assert.equal(ok3, true);
    assert.equal(mod.sentInputs.at(-1)?.payload, "帮看图\n\n附件文件：\n- /tmp/0-fail.png");
  } finally {
    mod.setNextPasteResult(null);
    mod.setFakeTabCli(null, true);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("Devin CLI waits for startup readiness and supports mid-turn steer dispatch", async () => {
  const tid = "term-devin-startup-steer";
  mod.sentInputs.length = 0;

  try {
    // 1. Cold start: Devin CLI not ready yet -> queued prompt must wait.
    mod.setFakeTabCli("devin", false);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.enqueueTerminalPrompt(tid, "只看最近一个commit就可以了", [], "devin-start-1");
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0);

    // Once ACP ready fires, queued prompt dispatches cleanly with normal submit.
    mod.setFakeTabCli("devin", true);
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.deepEqual(
      mod.sentInputs.map((x) => ({ payload: x.payload, submit: x.options?.submit })),
      [{ payload: "只看最近一个commit就可以了", submit: true }],
    );

    // 2. While Devin is running, explicit mid-turn steer dispatches with submit="steer".
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();
    mod.enqueueTerminalPrompt(tid, "顺便列出改动文件", [], "devin-steer-1");
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 1);

    const steered = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], true);
    mod.flush();
    assert.equal(steered, true);
    assert.deepEqual(mod.sentInputs.at(-1), {
      payload: "顺便列出改动文件",
      options: { submit: "steer", useTerminalPaste: false },
    });
    assert.equal(mod.terminalQueuedPrompts().length, 0);
  } finally {
    mod.setFakeTabCli(null, true);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("Codex CLI waits for startup readiness, supports native image paste, delegate brief injection, and mid-turn steer", async () => {
  const tid = "term-codex-startup-steer";
  mod.sentInputs.length = 0;
  mod.pasteCalls.length = 0;
  mod.briefState.prepared.length = 0;
  mod.briefState.committed = 0;
  mod.briefState.resetThreads.length = 0;

  try {
    mod.setNextBrief("[会话内指挥协作者] target=gpt");
    mod.setFakeTabCli("codex", false);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.enqueueTerminalPrompt(
      tid,
      "修复 Codex 终端单测",
      [{ name: "diag.png", mimeType: "image/png", data: "AA==" }],
      "codex-start-1",
    );
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0, "Codex CLI must wait until startup ready before dispatching");

    mod.setFakeTabCli("codex", true);
    mod.flush();
    await new Promise((r) => setTimeout(r, 160));
    assert.deepEqual(mod.pasteCalls.at(-1), { id: "tab-1", paths: ["/tmp/0-diag.png"] });
    assert.equal(mod.sentInputs.at(-1)?.payload, "[会话内指挥协作者] target=gpt\n\n修复 Codex 终端单测");
    assert.equal(mod.briefState.committed, 1);

    // /clear resets delegate brief revision on Codex CLI
    mod.setNextBrief(null);
    mod.clearTerminalPromptDispatched(tid);
    mod.enqueueTerminalPrompt(tid, "/clear", [], "codex-clear");
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.ok(mod.briefState.resetThreads.includes(tid));

    // Mid-turn steer dispatches with submit="steer"
    mod.setState((s) => {
      s.running[tid] = true;
    });
    mod.flush();
    mod.enqueueTerminalPrompt(tid, "顺便检查 Windows 路径", [], "codex-steer-1");
    mod.flush();
    const steered = await mod.dispatchTerminalQueuedPrompt(mod.terminalQueuedPrompts()[0], true);
    assert.equal(steered, true);
    assert.deepEqual(mod.sentInputs.at(-1), {
      payload: "顺便检查 Windows 路径",
      options: { submit: "steer", useTerminalPaste: false },
    });
  } finally {
    mod.setNextBrief(null);
    mod.setFakeTabCli(null, true);
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

test("background auto-send dispatches initial CLI draft after switching away before initialization finishes", async () => {
  const tid = "term-bg-autosend-cli";
  mod.sentInputs.length = 0;
  mod.pasteCalls.length = 0;
  mod.briefState.prepared.length = 0;
  mod.briefState.committed = 0;

  try {
    mod.setNextBrief("[会话内指挥协作者] target=codex");
    mod.setFakeTabCli("antigravity", false);
    mod.setFakeTabMirror(false, false);
    mod.setState((s) => {
      s.running[tid] = false;
    });

    // User switched away before CLI finished initializing: autoSend draft is stored in sessionDrafts.
    mod.saveSessionDraft(
      mod.terminalDraftKey(tid),
      "后台初始化完成后自动发送首条提示词",
      [{ name: "shot.png", mimeType: "image/png", data: "AA==" }],
      true,
    );
    mod.flush();
    await new Promise(setImmediate);

    assert.equal(mod.sentInputs.length, 0, "must wait until CLI finishes initializing");
    assert.equal(
      mod.reclaimGuards.some((guard) => guard(tid)),
      true,
      "pending autoSend draft must protect initializing CLI from idle reclamation",
    );

    // CLI finishes initializing while user is still on another tab -> background auto-send fires once.
    mod.setFakeTabCli("antigravity", true);
    mod.flush();
    await new Promise((r) => setTimeout(r, 180));

    assert.deepEqual(mod.pasteCalls.at(-1), { id: "tab-1", paths: ["/tmp/0-shot.png"] });
    assert.equal(
      mod.sentInputs.at(-1)?.payload,
      "[会话内指挥协作者] target=codex\n\n后台初始化完成后自动发送首条提示词",
    );
    assert.equal(mod.briefState.committed, 1);
    assert.equal(mod.peekSessionDraft(mod.terminalDraftKey(tid)), null, "auto-sent draft must be cleared");
    assert.equal(mod.isTerminalPromptPendingStart(tid), true);

    // Mirror tabs without allowInitialAutoSend must never auto-send in background.
    const mirrorTid = "term-bg-autosend-mirror";
    mod.sentInputs.length = 0;
    mod.setFakeTabMirror(true, false);
    mod.saveSessionDraft(mod.terminalDraftKey(mirrorTid), "远端镜像禁止自动发送", [], true);
    mod.flush();
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0);
    assert.equal(mod.hasAutoSendTerminalDraft(mirrorTid), true);
    mod.takeSessionDraft(mod.terminalDraftKey(mirrorTid));

    // Slash commands from Home draft are safely rejected (kept as plain draft, autoSend disabled).
    const slashTid = "term-bg-autosend-slash";
    mod.setFakeTabMirror(false, false);
    mod.saveSessionDraft(mod.terminalDraftKey(slashTid), "/clear", [], true);
    mod.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.equal(mod.sentInputs.length, 0);
    assert.deepEqual(mod.peekSessionDraft(mod.terminalDraftKey(slashTid)), { text: "/clear", images: [] });
    mod.takeSessionDraft(mod.terminalDraftKey(slashTid));
  } finally {
    mod.setNextBrief(null);
    mod.setFakeTabMirror(false, false);
    mod.setFakeTabCli(null, true);
    mod.clearTerminalPromptDispatched(tid);
    mod.takeSessionDraft(mod.terminalDraftKey(tid));
    mod.setState((s) => {
      s.running[tid] = false;
    });
    mod.clearTerminalPromptQueue(tid);
    mod.flush();
  }
});

let webStarlinkTerminalFixtureSeq = 0;

async function loadWebStarlinkTerminalQueueFixture({ storageMap, initialReady = true, initialPhase = "idle" }) {
  const instanceId = ++webStarlinkTerminalFixtureSeq;
  const prevWindow = globalThis.window;
  const prevDocument = globalThis.document;
  let visibility = "visible";
  const docListeners = new Map();
  const localStorage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(k, String(v)); },
    removeItem: (k) => { storageMap.delete(k); },
  };
  globalThis.window = { localStorage };
  globalThis.document = {
    get visibilityState() { return visibility; },
    addEventListener(type, fn) {
      if (!docListeners.has(type)) docListeners.set(type, new Set());
      docListeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      docListeners.get(type)?.delete(fn);
    },
    dispatch(type) {
      for (const fn of [...(docListeners.get(type) ?? [])]) fn({});
    },
  };

  const res = await build({
    stdin: {
      resolveDir: process.cwd(),
      loader: "ts",
      contents: `
        export const __fixtureInstance = ${instanceId};
        export * from './src/terminalPromptQueue';
        export { setTerminalCliPhase, isTerminalCliPhaseBusy, clearTerminalCliPhase } from './src/terminalCliState';
        export { state, setState } from './src/store';
        export { setLiveCliPhase, getCliStateCalls } from './src/ipc';
        export { sentInputs, setFakeTabState, setSendInputResult } from './src/terminalSessions';
        export { setReady, setVerifyAlive, verifyCalls } from './src/starlink/bridge';
        export { flush } from 'solid-js';
      `,
    },
    bundle: true,
    write: false,
    platform: "browser",
    format: "esm",
    conditions: ["browser", "development"],
    plugins: [
      {
        name: "web-starlink-terminal-queue-fixture",
        setup(builder) {
          builder.onResolve(
            { filter: /^(?:\.\/store|\.\/ipc|\.\/terminalSessions|\.\/agyTerminalPrompt|\.\/orchestrator|\.\/starlink\/bridge|\.\/starlink\/env)$/ },
            ({ path }) => ({ path, namespace: "fixture" }),
          );
          builder.onResolve({ filter: /^\.\/src\/store$/ }, () => ({ path: "./store", namespace: "fixture" }));
          builder.onResolve({ filter: /^\.\/src\/ipc$/ }, () => ({ path: "./ipc", namespace: "fixture" }));
          builder.onResolve({ filter: /^\.\/src\/terminalSessions$/ }, () => ({ path: "./terminalSessions", namespace: "fixture" }));
          builder.onResolve({ filter: /^\.\/src\/starlink\/bridge$/ }, () => ({ path: "./starlink/bridge", namespace: "fixture" }));
          builder.onLoad({ filter: /.*/, namespace: "fixture" }, ({ path }) => ({
            loader: "js",
            resolveDir: process.cwd(),
            contents: {
              "./store": `
                import { createStore } from 'solid-js';
                export const [state, setState] = createStore({ running: {}, threads: [] });
              `,
              "./ipc": `
                let livePhase = ${JSON.stringify(initialPhase)};
                export const getCliStateCalls = [];
                export function setLiveCliPhase(phase) { livePhase = phase; }
                export const api = {
                  setPromptQueuePending: async () => {},
                  saveTerminalAttachments: async () => [],
                  getTerminalCliState: async (tid, sid) => {
                    getCliStateCalls.push({ tid, sid, phase: livePhase });
                    return livePhase ? { phase: livePhase } : null;
                  },
                };
              `,
              "./terminalSessions": `
                import { createSignal } from 'solid-js';
                const [status, setStatus] = createSignal('running');
                const [cliReady, setCliReady] = createSignal(true);
                const [error, setError] = createSignal('');
                const fakeTab = {
                  id: 'tab-sl-1',
                  disposed: false,
                  mirror: true,
                  needsReattachOnVisible: false,
                  allowInitialAutoSend: false,
                  status,
                  error,
                  terminal: { options: { disableStdin: false } },
                  cliKind: 'antigravity',
                  cliReady,
                  setCliReady,
                };
                export const sentInputs = [];
                let sendOk = true;
                export function setSendInputResult(ok) { sendOk = ok; }
                export function setFakeTabState(patch) {
                  if ('status' in patch) setStatus(patch.status);
                  if ('cliReady' in patch) setCliReady(patch.cliReady);
                  if ('error' in patch) setError(patch.error);
                  if ('needsReattachOnVisible' in patch) fakeTab.needsReattachOnVisible = patch.needsReattachOnVisible;
                  if ('cliKind' in patch) fakeTab.cliKind = patch.cliKind;
                }
                export function getTerminalGroup() {
                  return { tabs: () => [fakeTab] };
                }
                export async function sendTerminalInput(_tab, payload, options) {
                  sentInputs.push({ payload, options });
                  return sendOk;
                }
                export function registerTerminalReclaimGuard() { return () => {}; }
              `,
              "./agyTerminalPrompt": `
                export const formatTerminalPromptWithPaths = (t) => t.trim();
                export const partitionAgyAttachmentPaths = () => ({ nativeImagePaths: [], fallbackPaths: [] });
                export const formatAgyPromptAfterImagePaste = (t) => t.trim();
                export const isAgySlashUiCommand = () => false;
              `,
              "./orchestrator": `
                export async function prepareTerminalPromptWithDelegateBrief(_tid, payload) {
                  return { payload, injected: false, commit: () => {}, rollback: () => {} };
                }
                export function resetBriefSentRevision() {}
              `,
              "./starlink/env": `export const isWebStarlinkMode = () => true;`,
              "./starlink/bridge": `
                import { createSignal } from 'solid-js';
                const [ready, setReady] = createSignal(${initialReady ? "true" : "false"});
                let verifyAlive = true;
                export const verifyCalls = [];
                export { setReady };
                export const setVerifyAlive = (v) => { verifyAlive = v; };
                export const isStarlinkQueueDispatchReady = () => ready();
                export const verifyStarlinkDispatchConnection = async () => {
                  verifyCalls.push(Date.now());
                  return verifyAlive;
                };
                export const isStarlinkTransientNotSentError = (error) =>
                  /Starlink 正在重连中，未在目标机执行|Starlink 未连接|连接已取消/.test(String(error?.message ?? error ?? ''));
              `,
            }[path],
          }));
        },
      },
    ],
  });

  const fixtureMod = await import(
    `data:text/javascript;base64,${Buffer.from(res.outputFiles[0].text).toString("base64")}`
  );
  return {
    mod: fixtureMod,
    setVisibility(next) {
      visibility = next;
      globalThis.document.dispatch("visibilitychange");
    },
    cleanup() {
      if (prevWindow === undefined) delete globalThis.window; else globalThis.window = prevWindow;
      if (prevDocument === undefined) delete globalThis.document; else globalThis.document = prevDocument;
    },
  };
}

test("web starlink terminal queue never bursts on expired pendingStart during background/resume, respects cli working phase, preserves FIFO on failure, and persists across reload", async () => {
  const storageMap = new Map();
  const f1 = await loadWebStarlinkTerminalQueueFixture({ storageMap, initialReady: true, initialPhase: "working" });
  const tid = "sl-term-1";
  try {
    const m = f1.mod;
    // 1. M1 just dispatched and started a short 60ms pendingStart timer; browser switches to background before running=true arrives.
    m.setState((s) => { s.running[tid] = false; });
    m.markTerminalPromptDispatched(tid, 60);
    m.enqueueTerminalPrompt(tid, "term-msg-2", [], "stq-2");
    m.enqueueTerminalPrompt(tid, "term-msg-3", [], "stq-3");
    m.flush();

    f1.setVisibility("hidden");
    // Wait past the 60ms pendingStart timeout while backgrounded: MUST NOT expire blindly or dump stq-2!
    await new Promise((r) => setTimeout(r, 110));
    m.flush();
    await new Promise(setImmediate);
    assert.equal(m.sentInputs.length, 0, "pendingStart must not expire while Web Starlink is hidden");
    assert.equal(m.isTerminalPromptPendingStart(tid), true);

    // 2. Return to foreground while Starlink is probing/reconnecting (ready=false): STILL must not dump stq-2!
    m.setReady(false);
    f1.setVisibility("visible");
    m.flush();
    await new Promise(setImmediate);
    assert.equal(m.sentInputs.length, 0);

    // 3. Starlink finishes resume sync (ready=true), but Host getTerminalCliState reports phase='working' -> cliBusy takes over, stq-2 still waits!
    m.setReady(true);
    m.flush();
    await new Promise((r) => setTimeout(r, 40));
    m.flush();
    assert.equal(m.getCliStateCalls.length >= 1, true);
    assert.equal(m.isTerminalCliPhaseBusy(tid), true);
    assert.equal(m.sentInputs.length, 0, "working CLI phase from backend must keep stq-2 queued");
    assert.deepEqual(m.terminalQueuedPrompts().map((i) => i.id), ["stq-2", "stq-3"]);

    // 4. Even if tab was detached while hidden (needsReattachOnVisible=true & cliReady=false) when phase becomes idle, MUST NOT dispatch until reattached!
    m.setFakeTabState({ needsReattachOnVisible: true, cliReady: false });
    m.setTerminalCliPhase(tid, "idle");
    m.flush();
    await new Promise(setImmediate);
    assert.equal(m.sentInputs.length, 0, "tab needing reattach must not accept queued dispatch");

    // 5. Tab reattached, but stq-2 fails -> stq-2 stays failed AND blocks stq-3 (never skips ahead!).
    m.setSendInputResult(false);
    m.setFakeTabState({ needsReattachOnVisible: false, cliReady: true });
    m.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.equal(m.terminalQueueFailedIds().has("stq-2"), true);
    assert.deepEqual(m.sentInputs.map((x) => x.payload), ["term-msg-2"]);
    assert.deepEqual(m.terminalQueuedPrompts().map((i) => i.id), ["stq-2", "stq-3"]);

    // 6. Retry stq-2 succeeds -> stq-2 removed, stq-3 stays queued & persisted in localStorage!
    m.setSendInputResult(true);
    m.setLiveCliPhase("working");
    const ok = await m.dispatchTerminalQueuedPrompt(m.terminalQueuedPrompts()[0], false);
    m.flush();
    assert.equal(ok, true);
    assert.deepEqual(m.terminalQueuedPrompts().map((i) => i.id), ["stq-3"]);
  } finally {
    f1.cleanup();
  }

  // 7. Simulate mobile browser reloading the tab -> stq-3 hydrates intact and waits for sync + idle CLI!
  const f2 = await loadWebStarlinkTerminalQueueFixture({ storageMap, initialReady: false, initialPhase: "working" });
  try {
    const m2 = f2.mod;
    assert.deepEqual(m2.terminalQueuedPrompts().map((i) => i.id), ["stq-3"]);
    m2.setFakeTabState({ cliReady: false });
    // Simulate syncInitialCliReady seeing working BEFORE cliReady flips true.
    m2.setTerminalCliPhase(tid, "working");
    m2.setFakeTabState({ cliReady: true });
    m2.setReady(true);
    m2.flush();
    await new Promise(setImmediate);
    assert.equal(m2.sentInputs.length, 0, "cliReady flipping true during working phase must not dispatch stq-3");

    // Host finishes working -> idle -> stq-3 dispatches cleanly!
    m2.setTerminalCliPhase(tid, "idle");
    m2.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.deepEqual(m2.sentInputs.map((x) => x.payload), ["term-msg-3"]);
    assert.equal(m2.terminalQueuedPrompts().length, 0);
  } finally {
    f2.cleanup();
  }
});
