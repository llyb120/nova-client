import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync } from 'node:fs';
import { transformSync } from 'esbuild';
import { createSignal, flush } from '@solidjs/signals';

// Execute the shared close action with real batched signals; no PTY or process is started.
const source = readFileSync(new URL('../src/terminalSessions.ts', import.meta.url), 'utf8');
const action = source.slice(source.indexOf('export async function closeTerminalTab('), source.indexOf('export async function closeTerminalGroup('));
const close = new Function(transformSync(action.replace('export ', ''), { loader: 'ts' }).code + '; return closeTerminalTab;')();
function group(ids, selected) {
  const [tabs, setTabs] = createSignal(ids.map(id => ({ id, disposed: false, terminal: { dispose() {} }, host: { remove() {} } })));
  const [activeId, setActiveId] = createSignal(selected);
  return { tabs, setTabs, activeId, setActiveId };
}

test('closing an active terminal chooses a surviving neighbour before the batch commits', async () => {
  const g = group(['a', 'b', 'c'], 'c');
  await close(g, g.tabs()[2]);
  flush();
  assert.deepEqual(g.tabs().map(tab => tab.id), ['a', 'b']);
  assert.equal(g.activeId(), 'b');
  await close(g, g.tabs()[1]);
  flush();
  assert.equal(g.activeId(), 'a');
  await close(g, g.tabs()[0]);
  flush();
  assert.equal(g.activeId(), '');
});

test('same-frame terminal closes never resurrect disposed tabs or keep a removed selection', async () => {
  for (const selected of ['a', 'b', 'c']) {
    const g = group(['a', 'b', 'c'], selected);
    const [a, b] = g.tabs();
    await Promise.all([close(g, a), close(g, b)]);
    flush();
    assert.deepEqual(g.tabs().map(tab => tab.id), ['c']);
    assert.equal(g.activeId(), 'c');
  }
});

const reclaimSlice = source.slice(
  source.indexOf('export const TERMINAL_RECLAIM_INTERVAL_MS'),
  source.indexOf('type TerminalReclaimGuard'),
);
const {
  selectTerminalsToReclaim,
  TERMINAL_DETACH_GRACE_MS,
  TERMINAL_EXITED_IDLE_TTL_MS,
  TERMINAL_CLI_IDLE_TTL_MS,
  TERMINAL_SHELL_IDLE_TTL_MS,
} = new Function(
  transformSync(reclaimSlice.replaceAll('export ', ''), { loader: 'ts' }).code +
    '; return { selectTerminalsToReclaim, TERMINAL_DETACH_GRACE_MS, TERMINAL_EXITED_IDLE_TTL_MS, TERMINAL_CLI_IDLE_TTL_MS, TERMINAL_SHELL_IDLE_TTL_MS };',
)();

test('idle reclamation protects attached, running, queued, and busy-shell terminals while evicting stale or excess CLI sessions', () => {
  const now = 10_000_000;
  const makeCli = (id, idleMs, overrides = {}) => ({
    id,
    threadId: `t-${id}`,
    status: 'running',
    attached: false,
    cliKind: 'antigravity',
    lastActiveAt: now - idleMs,
    detachedAt: now - idleMs,
    guarded: false,
    checkedShellChildren: false,
    backend: {
      id,
      threadId: `t-${id}`,
      cliKind: 'antigravity',
      phase: 'idle',
      running: false,
      taskCount: 0,
      idleMs,
      hasChildProcess: false,
    },
    ...overrides,
  });

  const victims = selectTerminalsToReclaim([
    // Protected: attached even if idle past TTL
    makeCli('attached', TERMINAL_CLI_IDLE_TTL_MS + 60_000, { attached: true }),
    // Protected: backend running / active background task / guarded queue
    makeCli('running', TERMINAL_CLI_IDLE_TTL_MS + 60_000, {
      backend: { id: 'running', running: true, taskCount: 0, idleMs: TERMINAL_CLI_IDLE_TTL_MS + 60_000, phase: 'working', cliKind: 'antigravity', hasChildProcess: false },
    }),
    makeCli('bg-task', TERMINAL_CLI_IDLE_TTL_MS + 60_000, {
      backend: { id: 'bg-task', running: false, taskCount: 1, subagentCount: 0, idleMs: TERMINAL_CLI_IDLE_TTL_MS + 60_000, phase: 'idle', cliKind: 'antigravity', hasChildProcess: false },
    }),
    makeCli('swarm-active', TERMINAL_CLI_IDLE_TTL_MS + 60_000, {
      backend: { id: 'swarm-active', running: false, taskCount: 0, subagentCount: 3, idleMs: TERMINAL_CLI_IDLE_TTL_MS + 60_000, phase: 'idle', cliKind: 'antigravity', hasChildProcess: false },
    }),
    makeCli('queued', TERMINAL_CLI_IDLE_TTL_MS + 60_000, { guarded: true }),
    // Protected: detached too recently (inside grace window)
    makeCli('recent', TERMINAL_DETACH_GRACE_MS - 1_000),
    // Evicted by CLI idle TTL
    makeCli('stale-cli', TERMINAL_CLI_IDLE_TTL_MS + 1_000),
    // 5 idle CLI sessions inside TTL -> oldest 1 evicted by LRU (maxIdleCli = 4)
    makeCli('lru-oldest', 5 * 60_000),
    makeCli('lru-2', 4 * 60_000),
    makeCli('lru-3', 3 * 60_000),
    makeCli('lru-4', 2 * 60_000),
    makeCli('lru-5', 1 * 60_000),
    // Protected shell: has active child process even past shell TTL
    {
      id: 'busy-shell',
      threadId: 't-busy-shell',
      status: 'running',
      attached: false,
      cliKind: null,
      lastActiveAt: now - (TERMINAL_SHELL_IDLE_TTL_MS + 10_000),
      detachedAt: now - (TERMINAL_SHELL_IDLE_TTL_MS + 10_000),
      guarded: false,
      checkedShellChildren: true,
      backend: { id: 'busy-shell', running: false, taskCount: 0, idleMs: TERMINAL_SHELL_IDLE_TTL_MS + 10_000, hasChildProcess: true },
    },
    // Evicted shell: no child process and past shell TTL
    {
      id: 'idle-shell',
      threadId: 't-idle-shell',
      status: 'running',
      attached: false,
      cliKind: null,
      lastActiveAt: now - (TERMINAL_SHELL_IDLE_TTL_MS + 10_000),
      detachedAt: now - (TERMINAL_SHELL_IDLE_TTL_MS + 10_000),
      guarded: false,
      checkedShellChildren: true,
      backend: { id: 'idle-shell', running: false, taskCount: 0, idleMs: TERMINAL_SHELL_IDLE_TTL_MS + 10_000, hasChildProcess: false },
    },
    // Evicted exited tab after exited TTL
    {
      id: 'dead-tab',
      threadId: 't-dead',
      status: 'exited',
      attached: false,
      cliKind: 'devin',
      lastActiveAt: now - (TERMINAL_EXITED_IDLE_TTL_MS + 5_000),
      detachedAt: now - (TERMINAL_EXITED_IDLE_TTL_MS + 5_000),
      guarded: false,
      checkedShellChildren: false,
      backend: null,
    },
  ], { now });

  assert.deepEqual(victims.sort(), ['dead-tab', 'idle-shell', 'lru-oldest', 'stale-cli']);
});
