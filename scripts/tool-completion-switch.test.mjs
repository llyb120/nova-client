import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { transformSync } from "esbuild";

const source = readFileSync(new URL("../src/store.ts", import.meta.url), "utf8");
const section = (start, end) => source.slice(source.indexOf(start), source.indexOf(end, source.indexOf(start)));
const js = (text) => transformSync(text, { loader: "ts", target: "esnext" }).code;
const deferred = () => {
  let resolve;
  const promise = new Promise((done) => { resolve = done; });
  return { promise, resolve };
};

for (const cached of [false, true]) {
  test(`${cached ? "暖" : "冷"}切换先接通推流，快照不能吞掉工具完成/失败状态`, async () => {
    const active = deferred();
    const snapshot = deferred();
    const calls = [];
    const running = { id: 6, type: "tool", status: "in_progress", ts: 1000 };
    const thread = { id: "target", items: [running], agentKind: "codex" };
    const state = { currentId: "old", unreadTurns: {}, running: { target: true }, threads: [], items: [] };
    const applyOp = (op) => {
      if (op.t === "delta") {
        const item = state.items.find(item => item.id === op.itemId);
        if (item) item.text += op.text;
        return;
      }
      if (op.t === "remove") {
        state.items = state.items.filter(item => item.id !== op.itemId);
        return;
      }
      const index = state.items.findIndex((item) => item.id === op.item.id);
      if (index < 0) state.items.push(op.item);
      else state.items[index] = op.item;
    };
    const showThreadSnapshot = (value, loadingThread) => Object.assign(state, structuredClone(value), {
      currentId: value.id, loadingThread,
    });
    const dependencies = {
      state, applyOp, showThreadSnapshot, hostWindowTabs: () => null,
      api: {
        reportActivity: () => { calls.push("activate"); return active.promise; },
        getThreadView: () => { calls.push("snapshot"); return snapshot.promise; },
        getThreadItems: async () => [{id: 8, type: "assistant", text: "complete streamed answer", ts: 1000}],
      },
      getThreadSnapshot: () => cached ? structuredClone(thread) : undefined,
      setState: update => update(state),
      flush: (fn) => fn(),
      threadSnapshots: new Map(), staleThreadSnapshots: new Set(["target"]), liveUsageByThread: new Map(),
      paneThreads: {}, paneExpanded: {}, visiblePaneThreadIds: new Set(), lostStreamOps: new Set(),
      flushPendingPaneDeltas() {}, stashCurrentStateToPane() {}, setPaneThreads() {}, setPaneExpanded() {},
      visibleThreadIdsForReport: () => undefined, resyncFinishedTurn() {}, snapshot: (v) => structuredClone(v),
      setUnreadTurns() {}, markThreadSwitchStart() {},
      flushPendingStreamUpdates() {}, rememberCurrentThreadSnapshot() {},
      discardPendingStreamUpdates() {}, resetExpanded() {}, traceThreadSwitch() {},
      rememberThreadSnapshot() {}, ensurePeerModels() {}, ensureModelOptions() {},
    };
    const { openThread, receive } = new Function(...Object.keys(dependencies), `
      let openThreadRequest = 0, snapshotToolUpdates, switchTraceStart = 0, lastActivityReport = 0;
      ${js(section("export async function openThread(", "export function closeThread(")).replace("export ", "")}
      return { openThread, receive(op) {
        const e = { payload: { threadId: "target" } };
        ${js(section("    const apply = (op: UpdateOp) => {", "    if (ops.length > 1)"))}
        apply(op);
      } };
    `)(...Object.values(dependencies));

    const opened = openThread("target");
    assert.deepEqual(calls, ["activate"]);
    active.resolve();
    await Promise.resolve();
    assert.deepEqual(calls, ["activate", "snapshot"]);
    for (const [id, status] of [[6, "completed"], [7, "failed"]]) {
      receive({ t: "upsert", item: { ...running, id, status, rawOutput: { durationMs: 15535 } } });
    }
    receive({t: "delta", itemId: 8, text: "streamed answer"});
    snapshot.resolve(structuredClone(thread)); // older in_progress snapshot arrives last
    await opened;
    assert.equal(state.loadingThread, false);
    assert.deepEqual(state.items.filter(item => item.type === "tool").map((item) => item.status), ["completed", "failed"]);
    assert.equal(state.items.find(item => item.id === 8)?.text, "complete streamed answer");
    assert.equal(state.items[0].rawOutput.durationMs, 15535);
  });
}
