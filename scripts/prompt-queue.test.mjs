// Solid 2 batching regression: real queue/signals, isolated IPC, no requests to Nova.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'esbuild';

const bundled = await build({
  stdin: { resolveDir: process.cwd(), loader: 'ts', contents: `
    export * from './src/promptQueue';
    export { setState, sent, complete, mirrored } from './src/store';
    export { flush } from 'solid-js';
  ` },
  bundle: true, write: false, platform: 'browser', format: 'esm',
  conditions: ['browser', 'development'],
  plugins: [{ name: 'queue-ipc-fixture', setup(builder) {
    builder.onResolve({ filter: /^(?:\.\/store|\.\/ipc|@tauri-apps\/api\/event)$/ }, ({ path }) => ({ path, namespace: 'fixture' }));
    builder.onResolve({ filter: /^\.\/src\/store$/ }, () => ({ path: './store', namespace: 'fixture' }));
    builder.onLoad({ filter: /.*/, namespace: 'fixture' }, ({ path }) => ({ loader: 'js', resolveDir: process.cwd(), contents: {
      './store': `
        import { createStore } from 'solid-js';
        export const [state, setState] = createStore({ currentId: 'thread', agentKind: 'lyra', threads: [], running: {} });
        export const sent = []; export let mirrored = []; let resolve;
        export const complete = () => { const fn = resolve; resolve = null; fn?.(); };
        export const setPromptQueuedThreads = ids => { mirrored = [...ids]; };
        export async function sendPromptTo(id, text) {
          sent.push({ id, text });
          await new Promise(done => { resolve = done; });
        }
        export const sendPrompt = text => sendPromptTo(state.currentId, text);
      `,
      './ipc': 'export const api = { setPromptQueuePending: async () => {} };',
      '@tauri-apps/api/event': 'export const listen = async () => () => {};',
    }[path] }));
  } }],
});
const queue = await import(`data:text/javascript;base64,${Buffer.from(bundled.outputFiles[0].text).toString('base64')}`);

test('same-frame dispatch and reactive dispatcher cannot send a prompt twice', async () => {
  queue.holdPromptQueue('thread');
  queue.enqueuePrompt('thread', 'one prompt', [], 'queued-1');
  queue.flush();
  assert.equal(queue.sent.length, 0);
  const item = queue.queuedPrompts()[0];
  const first = queue.dispatchQueuedPrompt(item);
  await queue.dispatchQueuedPrompt(item);
  await new Promise(setImmediate);
  assert.equal(queue.sent.length, 1, 'the synchronous in-flight guard precedes the batched UI flag');
  queue.complete();
  await first;
  queue.flush();
  assert.equal(queue.queuedPrompts().length, 0);
  assert.equal(queue.dispatchingQueueIds().size, 0);
  assert.deepEqual(queue.mirrored, []);

  queue.holdPromptQueue('thread');
  queue.enqueuePrompt('thread', 'withdrawn', [], 'queued-2');
  queue.flush();
  assert.equal(queue.removeQueuedPrompt('queued-2').text, 'withdrawn');
  queue.flush();
  await new Promise(setImmediate);
  assert.equal(queue.sent.length, 1, 'removing and releasing a held queue in one batch must not send it');
});

test('antigravity queue ignores mid-turn steer and auto-dispatches FIFO after turn ends', async () => {
  const before = queue.sent.length;
  queue.setState(s => {
    s.currentId = 'agy-thread';
    s.agentKind = 'antigravity';
    s.running['agy-thread'] = true;
  });
  queue.flush();

  queue.enqueuePrompt('agy-thread', 'first queued', [], 'agy-q1');
  queue.enqueuePrompt('agy-thread', 'second queued', [], 'agy-q2');
  queue.flush();

  // Mid-turn steer attempt on Antigravity must not send or remove the queued item.
  await queue.dispatchQueuedPrompt(queue.queuedPrompts()[0], true);
  queue.flush();
  assert.equal(queue.sent.length, before);
  assert.deepEqual(queue.queuedPrompts().map(i => i.id), ['agy-q1', 'agy-q2']);

  // Turn 1 ends -> first queued item auto-dispatches.
  queue.setState(s => { s.running['agy-thread'] = false; });
  queue.flush();
  await new Promise(setImmediate);
  assert.equal(queue.sent.length, before + 1);
  assert.deepEqual(queue.sent.at(-1), { id: 'agy-thread', text: 'first queued' });

  // Simulate deliverPrompt marking running=true before send resolves.
  queue.setState(s => { s.running['agy-thread'] = true; });
  queue.complete();
  await new Promise(setImmediate);
  queue.flush();
  assert.deepEqual(queue.queuedPrompts().map(i => i.id), ['agy-q2']);

  // Turn 2 ends -> second queued item auto-dispatches.
  queue.setState(s => { s.running['agy-thread'] = false; });
  queue.flush();
  await new Promise(setImmediate);
  assert.equal(queue.sent.length, before + 2);
  assert.deepEqual(queue.sent.at(-1), { id: 'agy-thread', text: 'second queued' });
  queue.setState(s => { s.running['agy-thread'] = true; });
  queue.complete();
  await new Promise(setImmediate);
  queue.flush();
  assert.equal(queue.queuedPrompts().length, 0);
});

let webStarlinkQueueFixtureSeq = 0;

async function loadWebStarlinkQueueFixture({ storageMap, initialReady = true, initialAlive = true }) {
  const instanceId = ++webStarlinkQueueFixtureSeq;
  const res = await build({
    stdin: { resolveDir: process.cwd(), loader: 'ts', contents: `
      export const __fixtureInstance = ${instanceId};
      export * from './src/promptQueue';
      export { loadPersistedPromptQueue, savePersistedPromptQueue } from './src/promptQueueStorage';
      export { setState, sent, setNextError, complete, mirrored } from './src/store';
      export { setReady, setVerifyAlive, verifyCalls } from './src/starlink/bridge';
      export { flush } from 'solid-js';
    ` },
    bundle: true, write: false, platform: 'browser', format: 'esm',
    conditions: ['browser', 'development'],
    plugins: [{ name: 'web-starlink-queue-fixture', setup(builder) {
      builder.onResolve(
        { filter: /^(?:\.\/store|\.\/ipc|\.\/starlink\/bridge|\.\/starlink\/env|@tauri-apps\/api\/event)$/ },
        ({ path }) => ({ path, namespace: 'fixture' }),
      );
      builder.onResolve({ filter: /^\.\/src\/store$/ }, () => ({ path: './store', namespace: 'fixture' }));
      builder.onResolve({ filter: /^\.\/src\/starlink\/bridge$/ }, () => ({ path: './starlink/bridge', namespace: 'fixture' }));
      builder.onLoad({ filter: /.*/, namespace: 'fixture' }, ({ path }) => ({ loader: 'js', resolveDir: process.cwd(), contents: {
        './store': `
          import { createStore } from 'solid-js';
          export const [state, setState] = createStore({ currentId: 'sl-thread', agentKind: 'lyra', threads: [], running: {} });
          export const sent = [];
          export let mirrored = [];
          let nextError = null;
          let resolve;
          export const setNextError = (err) => { nextError = err; };
          export const complete = () => { const fn = resolve; resolve = null; fn?.(); };
          export const setPromptQueuedThreads = ids => { mirrored = [...ids]; };
          export async function sendPromptTo(id, text) {
            if (nextError) {
              const err = nextError;
              nextError = null;
              throw new Error(err);
            }
            sent.push({ id, text });
            setState(s => { s.running[id] = true; });
            await new Promise(done => { resolve = done; });
          }
          export const sendPrompt = text => sendPromptTo(state.currentId, text);
        `,
        './ipc': 'export const api = { setPromptQueuePending: async () => {} };',
        './starlink/env': 'export const isWebStarlinkMode = () => true;',
        './starlink/bridge': `
          import { createSignal } from 'solid-js';
          const [ready, setReady] = createSignal(${initialReady ? 'true' : 'false'});
          let verifyAlive = ${initialAlive ? 'true' : 'false'};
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
        '@tauri-apps/api/event': 'export const listen = async () => () => {};',
      }[path] }));
    } }],
  });
  const prevWindow = globalThis.window;
  const prevDocument = globalThis.document;
  let visibility = 'visible';
  const localStorage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(k, String(v)); },
    removeItem: (k) => { storageMap.delete(k); },
  };
  globalThis.window = { localStorage };
  globalThis.document = {
    get visibilityState() { return visibility; },
    setVisibility(v) { visibility = v; },
    addEventListener() {},
    removeEventListener() {},
  };
  const mod = await import(`data:text/javascript;base64,${Buffer.from(res.outputFiles[0].text).toString('base64')}`);
  return {
    mod,
    setVisibility: (v) => { visibility = v; },
    cleanup: () => {
      if (prevWindow === undefined) delete globalThis.window; else globalThis.window = prevWindow;
      if (prevDocument === undefined) delete globalThis.document; else globalThis.document = prevDocument;
    },
  };
}

test('web starlink gates auto-dispatch during background/resume sync, preserves FIFO on failure, and persists across reload', async () => {
  const storageMap = new Map();
  const f1 = await loadWebStarlinkQueueFixture({ storageMap, initialReady: false, initialAlive: true });
  try {
    const q = f1.mod;
    const tid = 'sl-thread';
    q.setState(s => { s.running[tid] = false; });
    q.enqueuePrompt(tid, 'msg-1', [], 'sl-q1');
    q.enqueuePrompt(tid, 'msg-2', [], 'sl-q2');
    q.enqueuePrompt(tid, 'msg-3', [], 'sl-q3');
    q.flush();
    await new Promise(setImmediate);

    // 1. Starlink resuming / syncing -> nothing dispatches yet, and all 3 items are persisted.
    assert.equal(q.sent.length, 0);
    assert.deepEqual(q.queuedPrompts().map(i => i.id), ['sl-q1', 'sl-q2', 'sl-q3']);
    const persisted = JSON.parse(storageMap.get('fd:promptQueue:v1'));
    assert.deepEqual(persisted.items.map(i => i.id), ['sl-q1', 'sl-q2', 'sl-q3']);

    // 2. Hidden tab with dead mobile socket -> pre-dispatch liveness check aborts cleanly without failing msg-1.
    f1.setVisibility('hidden');
    q.setVerifyAlive(false);
    q.setReady(true);
    q.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.equal(q.verifyCalls.length, 1);
    assert.equal(q.sent.length, 0);
    assert.equal(q.failedQueueIds().size, 0);
    assert.deepEqual(q.queuedPrompts().map(i => i.id), ['sl-q1', 'sl-q2', 'sl-q3']);

    // 3. Return to foreground & reconnect: transient pre-send error keeps msg-1 clean (not marked failed) and does NOT skip to msg-2.
    q.setReady(false);
    q.flush();
    f1.setVisibility('visible');
    q.setVerifyAlive(true);
    q.setNextError('Starlink 正在重连中，未在目标机执行');
    q.setReady(true);
    q.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.equal(q.sent.length, 0);
    assert.equal(q.failedQueueIds().size, 0, 'pre-send transient error must not permanently mark failed');
    assert.deepEqual(q.queuedPrompts().map(i => i.id), ['sl-q1', 'sl-q2', 'sl-q3']);

    // 4. Ambiguous disconnect error ("执行结果未知") marks msg-1 failed AND blocks msg-2/msg-3 in strict FIFO order.
    q.setReady(false);
    q.flush();
    q.setNextError('Starlink 连接已中断，执行结果未知，请先确认目标机状态');
    q.setReady(true);
    q.flush();
    await new Promise(setImmediate);
    await new Promise(setImmediate);
    assert.equal(q.sent.length, 0);
    assert.equal(q.failedQueueIds().has('sl-q1'), true);
    assert.deepEqual(q.queuedPrompts().map(i => i.id), ['sl-q1', 'sl-q2', 'sl-q3']);
    assert.deepEqual(q.mirrored, [], 'failed head blocks queue so task chain is not marked pending auto-dispatch');

    // 5. Manual retry of msg-1 succeeds -> msg-1 removed, msg-2 & msg-3 remain persisted while turn runs.
    const retryPromise = q.dispatchQueuedPrompt(q.queuedPrompts()[0]);
    await new Promise(setImmediate);
    assert.deepEqual(q.sent, [{ id: tid, text: 'msg-1' }]);
    // While msg-1 is in-flight, storage records inFlightIds for crash/reload safety.
    const midFlight = JSON.parse(storageMap.get('fd:promptQueue:v1'));
    assert.deepEqual(midFlight.inFlightIds, ['sl-q1']);
    q.complete();
    await retryPromise;
    q.flush();
    assert.deepEqual(q.queuedPrompts().map(i => i.id), ['sl-q2', 'sl-q3']);
  } finally {
    f1.cleanup();
  }

  // 6. Simulate mobile browser evicting & reloading the Web Starlink tab -> msg-2 & msg-3 hydrate safely!
  const f2 = await loadWebStarlinkQueueFixture({ storageMap, initialReady: false, initialAlive: true });
  try {
    const q2 = f2.mod;
    assert.deepEqual(q2.queuedPrompts().map(i => i.id), ['sl-q2', 'sl-q3']);
    assert.equal(q2.failedQueueIds().size, 0);
    q2.flush();
    await new Promise(setImmediate);
    assert.equal(q2.sent.length, 0, 'hydrated queue must wait until initial Starlink sync completes');

    // Initial refreshThreads completes and thread is idle -> msg-2 dispatches, msg-3 waits!
    q2.setReady(true);
    q2.flush();
    await new Promise(setImmediate);
    assert.deepEqual(q2.sent, [{ id: 'sl-thread', text: 'msg-2' }]);
    q2.complete();
    await new Promise(setImmediate);
    q2.flush();
    assert.deepEqual(q2.queuedPrompts().map(i => i.id), ['sl-q3']);
  } finally {
    f2.cleanup();
  }

  // 7. Simulate tab reload while an item was inFlight -> promoted to failedIds (neither lost nor double-sent).
  const crashStorage = new Map([
    [
      'fd:promptQueue:v1',
      JSON.stringify({
        version: 1,
        savedAt: Date.now(),
        items: [
          { id: 'c1', threadId: 'sl-thread', text: 'maybe sent', ts: Date.now(), images: [] },
          { id: 'c2', threadId: 'sl-thread', text: 'after c1', ts: Date.now(), images: [] },
        ],
        heldThreadIds: [],
        failedIds: [],
        inFlightIds: ['c1'],
      }),
    ],
  ]);
  const f3 = await loadWebStarlinkQueueFixture({ storageMap: crashStorage, initialReady: true, initialAlive: true });
  try {
    const q3 = f3.mod;
    q3.flush();
    await new Promise(setImmediate);
    assert.deepEqual(q3.queuedPrompts().map(i => i.id), ['c1', 'c2']);
    assert.equal(q3.failedQueueIds().has('c1'), true);
    assert.equal(q3.sent.length, 0, 'uncertain in-flight item must block c2 instead of double-sending or skipping');
  } finally {
    f3.cleanup();
  }
});
