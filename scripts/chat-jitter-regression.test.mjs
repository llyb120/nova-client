// Regression tests for chat transcript vertical jitter / unexpected scroll displacement:
// 1. Composer multi-line Backspace / IME shorter commit must not collapse textarea or clamp transcript scrollTop.
// 2. TerminalComposer multi-line typing/backspacing must not collapse textarea or clamp transcript scrollTop.
// 3. Viewport growth (panel collapse / composer shrink) while pinned to bottom must keep stickToBottom.
// 4. LongMarkdown streaming at fractional DPI must not lose bottom-pin from zero-delta scroll echoes or placeholder bounce.
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { access, readFile } from 'node:fs/promises';
import { constants } from 'node:fs';
import { createServer } from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const require = createRequire(path.join(root, 'node_modules/__chat_jitter_test__.cjs'));
const { build } = require('esbuild');
const { transformAsync } = require('@babel/core');
const solidPlugin = require('@solidjs/babel-plugin');
const { chromium } = require('playwright-core');

async function resolveBrowser() {
  const candidates = [
    process.env.TEST_BROWSER,
    chromium.executablePath(),
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/opt/google/chrome/chrome',
    '/opt/microsoft/msedge/msedge',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
  ].filter(Boolean);
  for (const candidate of candidates) {
    try {
      await access(candidate, constants.X_OK);
      return candidate;
    } catch {}
  }
  throw new Error('No Chromium found; set TEST_BROWSER');
}

const fixtureCode = `
import { render } from '@solidjs/web';
import { createSignal, flush, Show } from 'solid-js';
import { HtmlTranscript } from './src/components/HtmlTranscript';
import { Composer } from './src/components/Composer';
import { TerminalComposer } from './src/components/TerminalComposer';
import TerminalSessionView from './src/components/TerminalSessionView';
import { saveThreadPipState } from './src/components/TerminalPipOverlay';
import { getTerminalGroup } from './src/terminalSessions';
import { dispatchTerminalQueuedPrompt, enqueueTerminalPrompt, terminalQueuedPrompts } from './src/terminalPromptQueue';
import { state, setState, toggleExpanded } from './src/store';
import { resolveUserScrollStick } from './src/scrollStick';
import './src/app.css';
import './src/components/WorkspaceTerminal.css';

function mkGroups(count = 20) {
  return Array.from({ length: count }, (_, i) => ({
    user: { type: 'user', id: i * 3 + 1, ts: 1000 + i, text: 'user prompt ' + i },
    body: [{ type: 'assistant', id: i * 3 + 2, ts: 1000 + i, text: 'answer-' + i + ' paragraph text '.repeat(14) + '\\n\\nline2-' + i }],
    turn: { type: 'turn', id: i * 3 + 3, ts: 1000 + i, durationMs: 1200, stopReason: 'end' },
  }));
}

setState(s => {
  s.currentId = 't1';
  s.threads = [{ id: 't1', title: 'Test', cwd: 'D:/code', agentKind: 'lyra', model: 'gpt-5', updatedAt: Date.now() }];
  s.running = {};
});

const [mode, setMode] = createSignal('chat');
const [threadId, setThreadId] = createSignal('t1');
const [groups, setGroups] = createSignal(mkGroups(20));
const [running, setRunning] = createSignal(false);
const [stick, setStick] = createSignal(true);
const [showPanel, setShowPanel] = createSignal(false);
const [cliSlotRev, setCliSlotRev] = createSignal(0);
const [cliExtraTall, setCliExtraTall] = createSignal(false);
let handle;
let lastScrollTop = 0;
let userScrollEvents = 0;

window.__jitter = {
  setMode,
  setRunning,
  setShowPanel,
  setCliExtraTall,
  bumpCliSlotRev() { setCliSlotRev(v => v + 1); },
  pushFoldedToolToLast() {
    setGroups(prev => {
      const next = prev.slice();
      const last = next[next.length - 1];
      const nextId = 90000 + last.body.length;
      next[next.length - 1] = {
        ...last,
        body: [
          { type: 'tool', id: nextId, ts: Date.now(), toolCallId: 'tool-' + nextId, title: 'step ' + nextId, kind: 'read', status: 'completed', content: [], locations: [] },
          ...last.body,
        ],
      };
      return next;
    });
  },
  resetUserScrollCount() { userScrollEvents = 0; },
  userScrollCount() { return userScrollEvents; },
  switchThread(nextId, count = 24) {
    setRunning(false);
    setStick(true);
    setThreadId(nextId);
    setGroups(mkGroups(count));
  },
  reconcileCloneGroups() {
    setGroups(prev => structuredClone(prev));
  },
  startLongMarkdownStream() {
    const base = Array.from({ length: 120 }, (_, i) => '## Section ' + i + '\\n\\n' + ('Detailed content line 中文测试. '.repeat(12)) + '\\n\\n').join('');
    const gs = mkGroups(5);
    gs[4] = {
      user: { type: 'user', id: 500, ts: 2000, text: 'long stream' },
      body: [{ type: 'assistant', id: 501, ts: 2000, text: base }],
    };
    setGroups(gs);
    setRunning(true);
    return base;
  },
  appendLastAssistant(text) {
    setGroups(prev => {
      const next = prev.slice();
      const last = next[next.length - 1];
      const idx = last.body.findIndex(item => item.type === 'assistant');
      const body = last.body.slice();
      if (idx >= 0) body[idx] = { ...body[idx], text };
      else body.push({ type: 'assistant', id: 99001, ts: Date.now(), text });
      next[next.length - 1] = {
        ...last,
        turn: undefined,
        body,
      };
      return next;
    });
  },
  mountNestedScrollTurn() {
    const id = threadId();
    toggleExpanded('turn-88003', true, id);
    toggleExpanded('process-88001', true, id);
    toggleExpanded('tool-88001', true, id);
    setRunning(false);
    setGroups(prev => {
      const next = prev.slice();
      next[next.length - 1] = {
        user: { type: 'user', id: 88000, ts: 4000, text: 'nested scroll check' },
        body: [
          {
            type: 'tool',
            id: 88001,
            ts: 4000,
            toolCallId: 'tc-88001',
            title: 'Run long output',
            kind: 'execute',
            status: 'completed',
            content: [{ type: 'content', content: { type: 'text', text: Array.from({ length: 70 }, (_, k) => 'tool output line ' + k).join('\\n') } }],
            locations: [],
          },
          {
            type: 'assistant',
            id: 88002,
            ts: 4000,
            text: '\\x60\\x60\\x60ts\\n' + ('const veryLongHorizontalCodeLine = "0123456789abcdef"; ').repeat(10) + '\\n\\x60\\x60\\x60',
          },
        ],
        turn: { type: 'turn', id: 88003, ts: 4000, durationMs: 500, stopReason: 'end' },
      };
      return next;
    });
  },
  hostCenter() {
    const host = document.querySelector('.html-transcript');
    const hr = host.getBoundingClientRect();
    return { x: Math.round(hr.left + hr.width / 2), y: Math.round(hr.top + hr.height / 2) };
  },
  mountExpandedThoughtTurn({ tid = 't9-thought', paragraphs = 20, live = true, withConclusion = false, preExpand = true } = {}) {
    const mkThought = (n) => Array.from({ length: n }, (_, i) =>
      '思考步骤 ' + (i + 1) + '：排查 src/components/HtmlTranscript.tsx 与 src/components/HtmlTurn.tsx 在思考过程展开时滚到底部的高度与锚点稳定性。'.repeat(2)
      + (i % 3 === 1 ? '\\n\\n\\x60\\x60\\x60ts\\nconst check = (top: number, max: number) => max - top <= 2;\\n\\x60\\x60\\x60' : '')
    ).join('\\n\\n');
    const gs = mkGroups(9);
    const body = [
      { type: 'thought', id: 91001, ts: 5000, text: mkThought(paragraphs) },
      { type: 'tool', id: 91002, ts: 5000, toolCallId: 'tc-91002', title: 'Read src/components/HtmlTurn.tsx', kind: 'read', status: 'completed', content: [], locations: [{ path: 'src/components/HtmlTurn.tsx' }] },
    ];
    if (!live || withConclusion) {
      body.push({
        type: 'assistant',
        id: 91003,
        ts: 5000,
        text: '思考展开后的最终结论。\\n\\n' + ('结论正文段落用于验证超长思考块下方的视口锚定稳定性。'.repeat(12) + '\\n\\n').repeat(6),
      });
    }
    gs.push({
      user: { type: 'user', id: 91000, ts: 5000, text: '测试思考过程展开滚底' },
      body,
      turn: live ? undefined : { type: 'turn', id: 91004, ts: 5000, durationMs: 2800, totalTokens: 2100, outputTokens: 700, stopReason: 'end_turn' },
    });
    const exp = preExpand
      ? (live
          ? { 'process-91001': true, 'thought-91001': true }
          : { 'turn-91004': true, 'process-91001': true, 'thought-91001': true })
      : {};
    setState(s => {
      const existing = s.threads.filter(t => t.id !== tid);
      s.threads = [...existing, { id: tid, title: 'Thought Expand Test', cwd: 'D:/code', agentKind: 'lyra', model: 'gpt-5', updatedAt: Date.now() }];
      s.currentId = tid;
      s.expanded = exp;
    });
    setMode('chat');
    setRunning(live);
    setStick(true);
    setThreadId(tid);
    setGroups(gs);
  },
  appendLastThoughtDelta(extra) {
    setGroups(prev => {
      const next = prev.slice();
      const last = next[next.length - 1];
      const body = last.body.slice();
      const idx = body.findIndex(item => item.type === 'thought');
      if (idx >= 0) body[idx] = { ...body[idx], text: body[idx].text + extra };
      next[next.length - 1] = { ...last, body };
      return next;
    });
  },
  mountRealTerminalSession(tid = 't8-real-cli') {
    saveThreadPipState(tid, 'minimized', 'pip');
    window.__mockAgyTurns = Array.from({ length: 18 }, (_, i) => ({
      index: i,
      prompt: 'CLI 用户提问 ' + i,
      promptTimestamp: 1000 + i,
      response: ('CLI 历史回复正文内容，用于构建真实 TerminalSessionView 滚动视口。').repeat(5) + '\\n\\n段落 ' + i,
      responseTimestamp: 1000 + i,
      processItems: i === 17 ? [{ id: 's-1', stepIndex: 0, itemType: 'tool', kind: 'read', title: 'Read file', status: 'completed' }] : [],
      asks: [],
    }));
    window.__sentTerminalPrompts = [];
    const mockTab = {
      id: 'pty-' + tid,
      threadId: tid,
      cliKind: 'antigravity',
      ready: true,
      disposed: false,
      mirror: false,
      attachGen: 1,
      writeErrorSeq: 0,
      allowInitialAutoSend: false,
      input: Promise.resolve(),
      status: () => 'running',
      error: () => '',
      mirrorState: () => null,
      cliReady: () => true,
      setCliReady: () => {},
      getInputDiagnostics: () => ({}),
      sendPrompt: async (text, opts) => {
        window.__sentTerminalPrompts.push({ text, opts });
        return 'sent';
      },
      sendBytes: () => {},
      terminal: {
        cols: 80,
        rows: 24,
        options: {},
        modes: {},
        hasSelection: () => false,
        focus: () => {},
        paste: () => {},
        resize: () => {},
      },
    };
    const grp = getTerminalGroup('thread:' + tid);
    grp.setTabs([mockTab]);
    grp.setActiveId(mockTab.id);
    setState(s => {
      const existing = s.threads.filter(t => t.id !== tid);
      s.threads = [
        ...existing,
        {
          id: tid,
          title: 'Real CLI Worldline',
          cwd: 'D:/code',
          agentKind: 'lyra',
          terminalMode: true,
          agyConversationId: 'conv-' + tid,
          terminalConfig: { mode: 'antigravity', bypassPermissions: true },
          updatedAt: Date.now(),
        },
      ];
      s.currentId = tid;
      s.running[tid] = true;
    });
    window.__mockCliRunning = true;
    setThreadId(tid);
    setMode('real-cli');
  },
  emitRealCliTurns(mutator) {
    mutator(window.__mockAgyTurns);
    window.__emitTauriEvent?.('terminal:agy-turns', {
      threadId: threadId(),
      turns: structuredClone(window.__mockAgyTurns),
    });
  },
  setRealCliRunning(nextRunning) {
    const tid = threadId();
    window.__mockCliRunning = nextRunning;
    setState(s => { s.running[tid] = nextRunning; });
    window.__emitTauriEvent?.('terminal:agy-state', {
      threadId: tid,
      sessionId: 'pty-' + tid,
      phase: nextRunning ? 'working' : 'idle',
      coordinatorBusy: nextRunning,
      taskCount: 0,
      subagentCount: 0,
    });
    flush();
  },
  enqueueRealCliPrompt(text) {
    const tid = threadId();
    enqueueTerminalPrompt(tid, text, [], 'auto-q-1');
    flush();
  },
  realCliStats() {
    const host = document.querySelector('.html-transcript');
    const rows = [...host.querySelectorAll('.html-transcript-row[data-group-index]')];
    const lastRow = rows.at(-1);
    const hr = host.getBoundingClientRect();
    const rr = lastRow?.getBoundingClientRect();
    const max = Math.max(0, host.scrollHeight - host.clientHeight);
    return {
      top: host.scrollTop,
      max,
      isAtBottom: max - host.scrollTop <= 2,
      rowBottomRel: rr ? rr.bottom - hr.bottom : null,
      groupCount: rows.length,
      sentPrompts: window.__sentTerminalPrompts?.slice() ?? [],
    };
  },
  growClosedLastAssistant(extra) {
    setGroups(prev => {
      const next = prev.slice();
      const last = next[next.length - 1];
      const idx = last.body.findIndex(item => item.type === 'assistant');
      const body = last.body.slice();
      if (idx >= 0) body[idx] = { ...body[idx], text: body[idx].text + extra };
      next[next.length - 1] = { ...last, body };
      return next;
    });
  },
  appendShortTailGroups(count = 4) {
    setGroups(prev => {
      const base = prev.length * 10 + 5000;
      const tail = Array.from({ length: count }, (_, k) => ({
        user: { type: 'user', id: base + k * 3 + 1, ts: 3000 + k, text: 'ok ' + k },
        body: [{ type: 'assistant', id: base + k * 3 + 2, ts: 3000 + k, text: '收到。' }],
        turn: { type: 'turn', id: base + k * 3 + 3, ts: 3000 + k, durationMs: 120, stopReason: 'end' },
      }));
      return [...prev, ...tail];
    });
  },
  scrollToBottom() {
    setStick(true);
    handle?.scrollToBottom();
  },
  stats() {
    const host = document.querySelector('.html-transcript');
    const rows = [...host.querySelectorAll('.html-transcript-row[data-group-index]')];
    const lastRow = rows[rows.length - 1];
    const hr = host.getBoundingClientRect();
    const rr = lastRow?.getBoundingClientRect();
    return {
      top: handle?.scrollTop(),
      max: handle?.maxScrollTop(),
      stick: stick(),
      isAtBottom: handle?.isAtBottom(),
      ch: host.clientHeight,
      sh: host.scrollHeight,
      rowTop: rr ? rr.top - hr.top : null,
      rowBottomRel: rr ? rr.bottom - hr.bottom : null,
      overshoot: host.scrollHeight - host.scrollTop - host.clientHeight,
    };
  },
};

render(() => {
  return (
    <Show when={mode() !== 'real-cli'} fallback={
      <div style={{ height: "100vh", width: "100vw", display: "flex", overflow: "hidden" }}>
        <TerminalSessionView threadId={threadId()} focused />
      </div>
    }>
    <main class={["chat", { "cli-chat-view": mode() === "cli" }]} style={{ height: "100vh", width: "100vw" }}>
      <div class="chat-shell">
        <div class="chat-primary">
          <div class="chat-body">
            <HtmlTranscript
              ref={h => { handle = h; }}
              threadId={threadId()}
              groups={groups()}
              permissions={[]}
              running={running()}
              loading={false}
              preview={false}
              emptyHint="empty"
              onReturnToCurrent={() => {}}
              onScroll={(top, max, user) => {
                if (user) {
                  userScrollEvents++;
                  setStick(prev => resolveUserScrollStick(lastScrollTop, top, max, prev));
                }
                lastScrollTop = top;
              }}
              onBrowseDetail={() => setStick(false)}
              renderTurnBeforeConclusion={(_group, idx) => (
                <Show when={mode() === "cli" && idx === groups().length - 1}>
                  <div class="cli-turn-extras cli-turn-asks-before" data-slot-rev={cliSlotRev()}>before-ask</div>
                </Show>
              )}
              renderTurnExtras={(_group, idx) => (
                <Show when={mode() === "cli" && idx === groups().length - 1}>
                  <div
                    class="cli-turn-extras"
                    data-extra-rev={cliSlotRev()}
                    style={{ padding: cliExtraTall() ? "18px 0" : "0" }}
                  >
                    after-extra
                  </div>
                </Show>
              )}
            />
          </div>
          <footer class="chat-foot">
            <Show when={showPanel()}>
              <div style={{ height: "64px", background: "#222" }}>panel</div>
            </Show>
            <Show when={mode() === 'chat'} fallback={
              <TerminalComposer
                threadId="t1"
                agy
                autoSendState="ready"
                terminalReady
                canStop={running()}
                running={running()}
                onStop={() => {}}
                onSend={async () => true}
              />
            }>
              <Composer threadId="t1" focused />
            </Show>
          </footer>
        </div>
      </div>
    </main>
    </Show>
  );
}, document.getElementById('root'));
`;

async function solid(source, filename) {
  const result = await transformAsync(source, {
    filename,
    babelrc: false,
    configFile: false,
    plugins: [[solidPlugin, { generate: 'dom', hydratable: false, dev: false }]],
    parserOpts: { plugins: ['jsx', 'typescript'] },
  });
  return result.code;
}

const built = await build({
  absWorkingDir: root,
  stdin: { contents: await solid(fixtureCode, path.join(root, 'chat-jitter-fixture.tsx')), resolveDir: root, sourcefile: 'chat-jitter-fixture.tsx', loader: 'ts' },
  bundle: true,
  write: false,
  outdir: path.join(root, '.tmp/chat-jitter-test'),
  entryNames: 'bundle',
  platform: 'browser',
  format: 'esm',
  target: 'es2022',
  conditions: ['browser'],
  define: { 'import.meta.env.DEV': 'false', 'import.meta.env.PROD': 'true' },
  loader: { '.woff2': 'file', '.woff': 'file', '.ttf': 'file', '.svg': 'file', '.png': 'file', '.webp': 'file', '.avif': 'file' },
  plugins: [{
    name: 'solid',
    setup(b) {
      b.onLoad({ filter: /WorkspaceTerminal\.tsx$/ }, async () => ({
        contents: 'export const confirmRemoteStart = async () => true; export function RemoteTerminalNotice() { return null; } export default function WorkspaceTerminal() { return null; }',
        loader: 'ts',
      }));
      b.onLoad({ filter: /\.[jt]sx$/ }, async ({ path: f }) => ({ contents: await solid(await readFile(f, 'utf8'), f), loader: 'ts' }));
    },
  }],
});

const files = new Map(built.outputFiles.map(f => ['/' + path.basename(f.path), f.contents]));
const server = createServer((req, res) => {
  const pathname = new URL(req.url, 'http://localhost').pathname;
  if (pathname === '/') {
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    res.end('<!doctype html><html data-theme="ink-dark"><head><meta charset="utf-8"><link rel="stylesheet" href="/bundle.css"><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style></head><body><div id="root"></div><script type="module" src="/bundle.js"></script></body></html>');
  } else if (files.has(pathname)) {
    res.setHeader('Content-Type', pathname.endsWith('.css') ? 'text/css' : pathname.endsWith('.js') ? 'text/javascript' : 'application/octet-stream');
    res.end(files.get(pathname));
  } else { res.statusCode = 404; res.end(); }
});
await new Promise(r => server.listen(0, '127.0.0.1', r));
const port = server.address().port;
const browserPath = await resolveBrowser();
const browser = await chromium.launch({
  executablePath: browserPath,
  headless: true,
  args: ['--force-device-scale-factor=1.25'],
});

try {
  const page = await browser.newPage({ viewport: { width: 1120, height: 800 } });
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.addInitScript(() => {
    const callbacks = new Map();
    const listeners = new Map();
    let nextCbId = 1;
    window.__emitTauriEvent = (event, payload) => {
      for (const cbId of listeners.get(event) ?? []) {
        callbacks.get(cbId)?.({ event, id: cbId, payload });
      }
    };
    window.__TAURI_INTERNALS__ = {
      transformCallback: (fn) => {
        const id = nextCbId++;
        callbacks.set(id, fn);
        return id;
      },
      unregisterCallback: (id) => { callbacks.delete(id); },
      convertFileSrc: (p) => p,
      invoke: async (cmd, args) => {
        if (cmd === 'plugin:event|listen') {
          const set = listeners.get(args.event) ?? new Set();
          set.add(args.handler);
          listeners.set(args.event, set);
          return args.handler;
        }
        if (cmd === 'plugin:event|unlisten') {
          listeners.get(args?.event)?.delete(args?.eventId);
          return null;
        }
        if (cmd === 'get_agy_terminal_turns') return structuredClone(window.__mockAgyTurns ?? []);
        if (cmd === 'get_terminal_cli_state') {
          const busy = window.__mockCliRunning !== false;
          return { phase: busy ? 'working' : 'idle', coordinatorBusy: busy, taskCount: 0, subagentCount: 0 };
        }
        if (cmd === 'get_session_orchestrator_config') return { enabled: false, revision: 0, brief: '', targets: [], stages: [] };
        if (cmd === 'list_threads') return [];
        return null;
      },
    };
    window.__roLoopErrors = [];
    window.addEventListener('error', (ev) => {
      if (String(ev.message).includes('ResizeObserver')) window.__roLoopErrors.push(ev.message);
    });
  });
  await page.route('**/*', route => new URL(route.request().url()).origin === `http://127.0.0.1:${port}` ? route.continue() : route.abort());
  await page.goto(`http://127.0.0.1:${port}/`, { waitUntil: 'load' });
  await page.waitForFunction(() => window.__jitter?.stats().top > 0, null, { timeout: 10000 });
  const settle = () => page.evaluate(async () => { for (let i = 0; i < 6; i++) await new Promise(requestAnimationFrame); });
  await settle();

  // 1. Composer multi-line Backspace + IME shorter commit must not move transcript text or break stickToBottom.
  const ta = page.locator('textarea.composer-input');
  await ta.click();
  await ta.fill('line1\nline2\nline3\nline4\nline5\nline6 with some extra text');
  await settle();
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  const beforeBackspace = await page.evaluate(() => window.__jitter.stats());
  await page.evaluate(() => {
    window.__scrollHits = 0;
    window.__scrollListener = () => { window.__scrollHits++; };
    document.querySelector('.html-transcript').addEventListener('scroll', window.__scrollListener, { passive: true });
  });
  await ta.press('Backspace');
  await settle();
  await ta.press('Backspace');
  await settle();
  // Simulate typing pinyin that expands then commits to shorter Hanzi on the same line count.
  await ta.type('shangxiachouchu');
  await settle();
  await ta.evaluate(el => {
    el.value = el.value.slice(0, -15) + '上下抽搐';
    el.dispatchEvent(new InputEvent('input', { bubbles: true, data: '上下抽搐', inputType: 'insertCompositionText' }));
  });
  await settle();
  const afterEdit = await page.evaluate(() => {
    document.querySelector('.html-transcript').removeEventListener('scroll', window.__scrollListener);
    return { stats: window.__jitter.stats(), hits: window.__scrollHits };
  });
  assert.equal(afterEdit.hits, 0, `Composer Backspace/IME caused ${afterEdit.hits} unexpected scroll events`);
  assert.ok(Math.abs(afterEdit.stats.rowTop - beforeBackspace.rowTop) <= 0.5, `Composer Backspace/IME shifted chat text: ${beforeBackspace.rowTop} -> ${afterEdit.stats.rowTop}`);
  assert.equal(afterEdit.stats.stick, true, 'Composer Backspace/IME dropped stickToBottom');
  assert.equal(afterEdit.stats.isAtBottom, true, 'Composer Backspace/IME moved away from bottom');

  // 2. Composer shrinking by one line while pinned to bottom keeps bottom stick cleanly.
  await ta.evaluate(el => {
    el.value = 'line1\nline2\nline3\nline4\nline5';
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContentBackward' }));
  });
  await settle();
  const afterShrink = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterShrink.stick, true, 'Composer line shrink dropped stickToBottom');
  assert.equal(afterShrink.isAtBottom, true, 'Composer line shrink left transcript off-bottom');

  // 3. Panel above composer disappearing while pinned to bottom keeps stickToBottom.
  await page.evaluate(() => window.__jitter.setShowPanel(true));
  await settle();
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  await page.evaluate(() => window.__jitter.setShowPanel(false));
  await settle();
  const afterPanelHide = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterPanelHide.stick, true, 'Panel collapse dropped stickToBottom');
  assert.equal(afterPanelHide.isAtBottom, true, 'Panel collapse left transcript off-bottom');

  // 4. TerminalComposer multi-line typing and backspacing must not move transcript text.
  await page.evaluate(() => window.__jitter.setMode('cli'));
  await settle();
  const tta = page.locator('textarea.terminal-composer-input');
  await tta.click();
  await tta.fill('line1\nline2\nline3\nline4\nline5');
  await settle();
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  const beforeCliType = await page.evaluate(() => window.__jitter.stats());
  await page.evaluate(() => {
    window.__scrollHits = 0;
    window.__scrollListener = () => { window.__scrollHits++; };
    document.querySelector('.html-transcript').addEventListener('scroll', window.__scrollListener, { passive: true });
  });
  await tta.type('abc');
  await settle();
  await tta.press('Backspace');
  await settle();
  const afterCliType = await page.evaluate(() => {
    document.querySelector('.html-transcript').removeEventListener('scroll', window.__scrollListener);
    return { stats: window.__jitter.stats(), hits: window.__scrollHits };
  });
  assert.equal(afterCliType.hits, 0, `TerminalComposer typing/backspacing caused ${afterCliType.hits} unexpected scroll events`);
  assert.ok(Math.abs(afterCliType.stats.rowTop - beforeCliType.rowTop) <= 0.5, `TerminalComposer typing shifted chat text: ${beforeCliType.rowTop} -> ${afterCliType.stats.rowTop}`);
  assert.equal(afterCliType.stats.stick, true, 'TerminalComposer typing dropped stickToBottom');

  // 5. LongMarkdown streaming at 1.25x DPI keeps stickToBottom and paints cleanly at bottom.
  await page.evaluate(() => window.__jitter.setMode('chat'));
  await settle();
  await page.evaluate(() => window.__jitter.resetUserScrollCount());
  const base = await page.evaluate(() => window.__jitter.startLongMarkdownStream());
  await page.waitForTimeout(200);
  const paintedOvershoots = [];
  let acc = base;
  for (let i = 0; i < 16; i++) {
    acc += `\n\n### Stream burst ${i}\n\n` + 'Streaming long markdown paragraph text 中文内容测试 '.repeat(14);
    await page.evaluate(t => window.__jitter.appendLastAssistant(t), acc);
    await page.waitForTimeout(55);
    const snap = await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => setTimeout(() => resolve(window.__jitter.stats()), 0))));
    paintedOvershoots.push(Math.round(snap.overshoot * 10) / 10);
  }
  await page.waitForTimeout(160);
  const finalLong = await page.evaluate(() => ({
    stats: window.__jitter.stats(),
    userScrolls: window.__jitter.userScrollCount(),
  }));
  assert.equal(finalLong.userScrolls, 0, `LongMarkdown streaming emitted ${finalLong.userScrolls} false user scroll events`);
  assert.equal(finalLong.stats.stick, true, 'LongMarkdown streaming lost stickToBottom');
  assert.equal(finalLong.stats.isAtBottom, true, `LongMarkdown streaming ended off-bottom (overshoot=${finalLong.stats.overshoot})`);
  assert.ok(Math.max(...paintedOvershoots) <= 2, `LongMarkdown streaming painted off-bottom frames: ${JSON.stringify(paintedOvershoots)}`);

  // 6. Subtle upward scroll (1.5px) right after streaming advances scrollTop must detach stickToBottom cleanly
  // instead of fighting the user on the next streaming delta due to stale parent lastScrollTop.
  await page.evaluate(() => {
    const host = document.querySelector('.html-transcript');
    host.scrollTop = Math.max(0, host.scrollTop - 1.5);
  });
  await settle();
  const afterSubtleUp = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterSubtleUp.stick, false, 'Subtle upward scroll after streaming failed to detach stickToBottom');
  const topBeforeNextDelta = afterSubtleUp.top;
  acc += '\n\nAnother streamed paragraph after user scrolled up slightly.\n\n' + 'More text '.repeat(25);
  await page.evaluate(t => window.__jitter.appendLastAssistant(t), acc);
  await page.waitForTimeout(160);
  await settle();
  const afterNextDelta = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterNextDelta.stick, false, 'Subsequent streaming delta re-pinned stickToBottom');
  assert.ok(Math.abs(afterNextDelta.top - topBeforeNextDelta) <= 1, `Subsequent streaming delta yanked scrollTop: ${topBeforeNextDelta} -> ${afterNextDelta.top}`);

  // 7. Downward mouse wheel scrolling over a fixed backdrop must stay on the compositor:
  //    - no global blocking wheel listener (watchAltWheel stays detached unless Alt is held)
  //    - .html-transcript is promoted to a single [OverflowScrolling] layer (no per-row Overlap splitting)
  //    - zero main-thread scroll hit-tests and zero per-frame PaintArtifactCompositor rebuilds during steady scroll.
  await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.className = 'sky-backdrop';
    canvas.width = 1120;
    canvas.height = 800;
    const ctx = canvas.getContext('2d', { alpha: false });
    if (ctx) { ctx.fillStyle = '#07090e'; ctx.fillRect(0, 0, 1120, 800); }
    document.body.prepend(canvas);
    const host = document.querySelector('.html-transcript');
    host.scrollTop = Math.max(0, Math.min(host.scrollTop - 1200, host.scrollHeight - host.clientHeight - 1200));
  });
  await settle();
  const cdp = await page.context().newCDPSession(page);
  try {
    await cdp.send('DOM.enable');
    await cdp.send('LayerTree.enable');
    let lastLayers = [];
    cdp.on('LayerTree.layerTreeDidChange', ev => { if (ev.layers) lastLayers = ev.layers; });
    await page.evaluate(() => {
      window.__wheelCancelables = [];
      window.__wheelProbeFn = e => window.__wheelCancelables.push(e.cancelable);
      window.addEventListener('wheel', window.__wheelProbeFn, { passive: true });
    });
    await page.mouse.move(560, 320);
    await settle();
    await cdp.send('Tracing.start', {
      categories: 'input,cc,blink,devtools.timeline',
      transferMode: 'ReturnAsStream',
    });
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(40);
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(40);
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(120);

    const completed = new Promise(resolve => cdp.once('Tracing.tracingComplete', resolve));
    await cdp.send('Tracing.end');
    const { stream } = await completed;
    let traceJson = '';
    for (;;) {
      const part = await cdp.send('IO.read', { handle: stream });
      traceJson += part.base64Encoded ? Buffer.from(part.data, 'base64').toString() : part.data;
      if (part.eof) break;
    }
    await cdp.send('IO.close', { handle: stream });

    const cancelables = await page.evaluate(() => {
      window.removeEventListener('wheel', window.__wheelProbeFn);
      return window.__wheelCancelables;
    });
    assert.ok(cancelables.length >= 3, `Expected wheel events during downward scroll check, got ${cancelables.length}`);
    assert.ok(cancelables.every(c => c === false), `Downward wheel scroll hit a blocking listener (cancelable=${JSON.stringify(cancelables)})`);

    const doc = await cdp.send('DOM.getDocument', { depth: -1 });
    const nodeMap = new Map();
    const walk = n => { nodeMap.set(n.backendNodeId, n); n.children?.forEach(walk); };
    walk(doc.root);
    let hasOverflowScrolling = false;
    let rowOverlapLayers = 0;
    for (const l of lastLayers) {
      const n = nodeMap.get(l.backendNodeId);
      const attrs = n?.attributes || [];
      const cls = attrs.includes('class') ? attrs[attrs.indexOf('class') + 1] : '';
      const reasons = (await cdp.send('LayerTree.compositingReasons', { layerId: l.layerId }).catch(() => ({}))).compositingReasonIds || [];
      if (cls === 'html-transcript' && reasons.includes('OverflowScrolling')) hasOverflowScrolling = true;
      if (cls.includes('html-transcript-row')) rowOverlapLayers++;
    }
    assert.equal(hasOverflowScrolling, true, '.html-transcript must be promoted to an [OverflowScrolling] composited layer');
    assert.equal(rowOverlapLayers, 0, `.html-transcript-row must not split into ${rowOverlapLayers} separate Overlap layers`);

    const evs = JSON.parse(traceJson).traceEvents || [];
    const mainHitTests = evs.filter(e => e.name === 'PostingHitTestToMainThread').length;
    assert.equal(mainHitTests, 0, `Downward wheel scroll fell back to main-thread hit-testing ${mainHitTests} times`);
  } finally {
    await cdp.detach();
  }

  // 8. Switching into a session and wheeling down (including after equivalent group replacement)
  //    must preserve offscreen estimated heights without scrollHeight collapse or backward scrollTop jumps.
  await page.evaluate(() => window.__jitter.switchThread('t2', 26));
  await settle();
  const afterSwitch = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterSwitch.isAtBottom, true, 'Switched session must land at bottom');
  // Equivalent replacement of group objects (e.g. snapshot refresh) must not reset unmounted rows to 240px.
  await page.evaluate(() => {
    const host = document.querySelector('.html-transcript');
    const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    window.__switchEvents = [];
    Object.defineProperty(host, 'scrollTop', {
      get() { return desc.get.call(this); },
      set(v) {
        const before = desc.get.call(this);
        desc.set.call(this, v);
        window.__switchEvents.push({ type: 'set', before, req: v, after: desc.get.call(this), sh: host.scrollHeight });
      },
      configurable: true,
    });
    host.addEventListener('scroll', () => {
      window.__switchEvents.push({ type: 'scroll', top: desc.get.call(host), sh: host.scrollHeight });
    }, { passive: true });
    window.__jitter.reconcileCloneGroups();
  });
  await settle();
  const afterReconcile = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterReconcile.sh, afterSwitch.sh, `Equivalent group replacement changed scrollHeight: ${afterSwitch.sh} -> ${afterReconcile.sh}`);
  await page.evaluate(() => { window.__switchEvents.length = 0; });
  await page.mouse.move(560, 320);
  for (let i = 0; i < 6; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(35);
  }
  const wheelAfterSwitch = await page.evaluate(() => ({
    events: window.__switchEvents.slice(),
    stats: window.__jitter.stats(),
  }));
  const pullBacks = wheelAfterSwitch.events.filter(e => e.type === 'set');
  assert.equal(pullBacks.length, 0, `Downward wheel after session switch triggered scrollTop writes: ${JSON.stringify(pullBacks)}`);
  assert.ok(wheelAfterSwitch.stats.top >= afterReconcile.top - 0.01, `Downward wheel after session switch moved backward: ${afterReconcile.top} -> ${wheelAfterSwitch.stats.top}`);

  // 9. CLI worldline: extra slots (beforeConclusion / extra) must keep DOM identity across
  //    props.groups updates, unchanged-height updates while wheeling down to bottom must not
  //    force redundant scrollTop writes, and row height changes must never trigger ResizeObserver loops.
  await page.evaluate(() => {
    window.__jitter.setMode('cli');
    window.__jitter.switchThread('t3-cli', 22);
  });
  await settle();
  await page.evaluate(() => {
    const host = document.querySelector('.html-transcript');
    host.scrollTop = Math.max(0, host.scrollHeight - host.clientHeight - 360);
    window.__cliBeforeEl = document.querySelector('.cli-turn-asks-before');
    window.__cliExtraEl = document.querySelector('.cli-turn-extras:not(.cli-turn-asks-before)');
    window.__switchEvents.length = 0;
  });
  await settle();
  await page.mouse.move(560, 320);
  for (let i = 0; i < 6; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(25);
    await page.evaluate(() => {
      window.__jitter.pushFoldedToolToLast();
      window.__jitter.bumpCliSlotRev();
    });
    await page.waitForTimeout(25);
  }
  await settle();
  const cliBottom = await page.evaluate(() => ({
    sameBefore: !!window.__cliBeforeEl && document.querySelector('.cli-turn-asks-before') === window.__cliBeforeEl,
    sameExtra: !!window.__cliExtraEl && document.querySelector('.cli-turn-extras:not(.cli-turn-asks-before)') === window.__cliExtraEl,
    sets: window.__switchEvents.filter(e => e.type === 'set'),
    scrolls: window.__switchEvents.filter(e => e.type === 'scroll'),
    stats: window.__jitter.stats(),
    roLoops: window.__roLoopErrors.slice(),
  }));
  assert.equal(cliBottom.sameBefore, true, 'CLI renderTurnBeforeConclusion tore down DOM during group updates');
  assert.equal(cliBottom.sameExtra, true, 'CLI renderTurnExtras tore down DOM during group updates');
  assert.equal(cliBottom.sets.length, 0, `Unchanged-height CLI updates at bottom triggered redundant scrollTop writes: ${JSON.stringify(cliBottom.sets)}`);
  for (let i = 1; i < cliBottom.scrolls.length; i++) {
    assert.ok(cliBottom.scrolls[i].top >= cliBottom.scrolls[i - 1].top - 0.01, `CLI bottom wheel reversed scrollTop: ${cliBottom.scrolls[i - 1].top} -> ${cliBottom.scrolls[i].top}`);
  }
  assert.equal(cliBottom.stats.isAtBottom, true, 'CLI bottom wheel did not land at bottom');
  assert.deepEqual(cliBottom.roLoops, [], `ResizeObserver loop errors occurred: ${JSON.stringify(cliBottom.roLoops)}`);

  // 10. CLI worldline bottom bounce regression A:
  //     When compositor wheel advances scrollTop to physical bottom between back-to-back CLI
  //     updates (before main-thread onScroll runs), stale readingAnchor must NEVER yank
  //     scrollTop backward up from the bottom, and stickToBottom must re-engage cleanly.
  await page.mouse.wheel(0, -260);
  await settle();
  const detachedBeforeRace = await page.evaluate(() => window.__jitter.stats());
  assert.equal(detachedBeforeRace.stick, false, 'Upward wheel should detach stick before compositor bottom race');
  const raceResult = await page.evaluate(async () => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    window.__switchEvents.length = 0;
    // Update #1 while scrolled up ~260px captures readingAnchor and schedules rAF(layout).
    window.__jitter.pushFoldedToolToLast();
    await new Promise(r => setTimeout(r, 0));
    // Compositor wheel reaches physical bottom ahead of main-thread scroll event.
    nativeDesc.set.call(host, host.scrollHeight);
    const bottomReached = nativeDesc.get.call(host);
    // Update #2 arrives before onScroll; must not pull scrollTop back to the pre-wheel anchor.
    window.__jitter.pushFoldedToolToLast();
    await new Promise(r => setTimeout(r, 0));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return {
      bottomReached,
      events: window.__switchEvents.slice(),
      stats: window.__jitter.stats(),
    };
  });
  const backwardSets = raceResult.events.filter(e => e.type === 'set' && e.after < e.before - 0.5);
  assert.equal(backwardSets.length, 0, `Stale readingAnchor yanked bottom wheel scroll backward: ${JSON.stringify(backwardSets)}`);
  assert.ok(raceResult.stats.top >= raceResult.bottomReached - 0.5, `Scroll bounced upward after reaching bottom: ${raceResult.bottomReached} -> ${raceResult.stats.top}`);
  assert.equal(raceResult.stats.isAtBottom, true, 'Compositor bottom arrival should remain at bottom');
  assert.equal(raceResult.stats.stick, true, 'Compositor bottom arrival should re-engage stickToBottom');

  // 11. CLI worldline bottom bounce regression B & C:
  //     - Bottom turn growth via HtmlTranscript's pre-paint ResizeObserver/layout must commit row
  //       height + 16px BOTTOM padding atomically in ONE scrollTop write (never overshooting to
  //       0px bottom gap then snapping 16px back up on a later frame).
  //     - Scrolling down into unmeasured shorter tail turns that clamp onto the real bottom must
  //       synchronize both internal keepBottom and parent stickToBottom without split-brain.
  const atomicGrow = await page.evaluate(async () => {
    window.__switchEvents.length = 0;
    window.__jitter.growClosedLastAssistant('\n\n新增底部段落一，检查单次原子钉底无 16px 二次回弹。\n\n新增底部段落二。');
    await new Promise(r => requestAnimationFrame(() => setTimeout(r, 0)));
    const afterFirstPaint = window.__jitter.stats();
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return {
      sets: window.__switchEvents.filter(e => e.type === 'set'),
      afterFirstPaint,
      afterSettle: window.__jitter.stats(),
    };
  });
  assert.equal(atomicGrow.sets.length, 1, `Bottom turn growth wrote scrollTop ${atomicGrow.sets.length} times (double-snap bounce): ${JSON.stringify(atomicGrow.sets)}`);
  assert.ok(Math.abs(atomicGrow.afterFirstPaint.rowBottomRel - atomicGrow.afterSettle.rowBottomRel) <= 1, `Bottom row bounced vertically across frames: ${atomicGrow.afterFirstPaint.rowBottomRel} -> ${atomicGrow.afterSettle.rowBottomRel}`);

  // Scroll to top, append short unmeasured turns while offscreen, then fast-scroll into bottom clamp.
  await page.mouse.wheel(0, -500);
  await settle();
  await page.evaluate(() => {
    const host = document.querySelector('.html-transcript');
    Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop').set.call(host, 0);
  });
  await settle();
  await page.evaluate(() => window.__jitter.appendShortTailGroups(4));
  await settle();
  const shrinkClamp = await page.evaluate(async () => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    nativeDesc.set.call(host, Math.max(0, host.scrollHeight - host.clientHeight - 40));
    host.dispatchEvent(new Event('scroll'));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    const landed = window.__jitter.stats();
    window.__jitter.growClosedLastAssistant('\n\n收缩钳位到底后继续追加内容仍保持吸底。');
    await new Promise(r => setTimeout(r, 0));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return { landed, afterFollow: window.__jitter.stats() };
  });
  assert.equal(shrinkClamp.landed.isAtBottom, true, 'Clamping onto shorter tail turns must land at bottom');
  assert.equal(shrinkClamp.landed.stick, true, 'Clamping onto shorter tail turns must re-engage stickToBottom');
  assert.equal(shrinkClamp.afterFollow.isAtBottom, true, 'Subsequent growth after bottom shrink clamp must stay pinned');

  // 12. CLI worldline streaming upward-scroll lock:
  //     - Once user scrolls UP during streaming (large wheel, subtle 1.5px upward wheel/LongMarkdown,
  //       or 1.6px upward scrollbar drag right after pinToBottom without wheel), auto-stick MUST stay OFF.
  //     - Scrolling partway down MUST NOT re-engage auto-stick.
  //     - Only scrolling all the way back to bottom re-engages auto-stick.
  await page.evaluate(() => {
    window.__jitter.setMode('cli');
    window.__jitter.switchThread('t4-cli-stream-up', 18);
    window.__jitter.scrollToBottom();
  });
  await settle();
  // (12a) Immediate upward scrollbar drag (-1.6px, no wheel event) right after pinToBottom sets expectedTop.
  const noWheelDrag = await page.evaluate(async () => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    window.__jitter.growClosedLastAssistant('\n\n触发钉底设置 expectedTop。');
    await new Promise(r => requestAnimationFrame(() => setTimeout(r, 0)));
    const pinnedTop = nativeDesc.get.call(host);
    nativeDesc.set.call(host, pinnedTop - 1.6);
    host.dispatchEvent(new Event('scroll'));
    await Promise.resolve();
    const afterDrag = window.__jitter.stats();
    window.__jitter.growClosedLastAssistant('\n\n' + Array.from({ length: 6 }, (_, i) => '上拖滚动条后的新流式段落 ' + i).join('\n\n'));
    await new Promise(r => setTimeout(r, 0));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return { pinnedTop, afterDrag, afterStream: window.__jitter.stats() };
  });
  assert.equal(noWheelDrag.afterDrag.stick, false, '1.6px upward scrollbar drag right after pinToBottom must detach stickToBottom');
  assert.equal(noWheelDrag.afterStream.stick, false, 'Streaming after 1.6px upward scrollbar drag must not re-engage stickToBottom');
  assert.ok(Math.abs(noWheelDrag.afterStream.top - noWheelDrag.afterDrag.top) <= 1, `Streaming yanked upward-dragged scrollTop: ${noWheelDrag.afterDrag.top} -> ${noWheelDrag.afterStream.top}`);

  // (12b) Large upward wheel -> stream -> partial downward wheel (still off-bottom) -> stream -> full wheel back to bottom -> stream.
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  await page.mouse.move(560, 320);
  await page.mouse.wheel(0, -360);
  await settle();
  const up360 = await page.evaluate(() => window.__jitter.stats());
  assert.equal(up360.stick, false, 'Upward wheel during CLI streaming must detach stickToBottom');
  await page.evaluate(() => window.__jitter.growClosedLastAssistant('\n\n' + Array.from({ length: 5 }, (_, i) => '上滚后的流式段落 ' + i).join('\n\n')));
  await settle();
  const afterStreamUp = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterStreamUp.stick, false, 'Streaming while scrolled up must keep stickToBottom off');
  assert.ok(Math.abs(afterStreamUp.top - up360.top) <= 1, `Streaming while scrolled up moved scrollTop: ${up360.top} -> ${afterStreamUp.top}`);

  // Partial downward wheel (+140px, still well above bottom) must NOT re-engage stickToBottom.
  await page.mouse.wheel(0, 140);
  await settle();
  const partialDown = await page.evaluate(() => window.__jitter.stats());
  assert.equal(partialDown.stick, false, 'Partial downward wheel away from bottom must not re-engage stickToBottom');
  await page.evaluate(() => window.__jitter.growClosedLastAssistant('\n\n' + Array.from({ length: 5 }, (_, i) => '半途下滚后的流式段落 ' + i).join('\n\n')));
  await settle();
  const afterStreamPartial = await page.evaluate(() => window.__jitter.stats());
  assert.equal(afterStreamPartial.stick, false, 'Streaming after partial downward wheel must keep stickToBottom off');
  assert.ok(Math.abs(afterStreamPartial.top - partialDown.top) <= 1, `Streaming after partial downward wheel moved scrollTop: ${partialDown.top} -> ${afterStreamPartial.top}`);

  // Wheeling all the way back to bottom MUST re-engage auto-stick.
  for (let i = 0; i < 12; i++) {
    await page.mouse.wheel(0, 200);
    await page.waitForTimeout(16);
  }
  await settle();
  const backAtBottom = await page.evaluate(() => window.__jitter.stats());
  assert.equal(backAtBottom.stick, true, 'Wheeling back to bottom must re-engage stickToBottom');
  assert.equal(backAtBottom.isAtBottom, true, 'Wheeling back to bottom must land at bottom');
  await page.evaluate(() => window.__jitter.growClosedLastAssistant('\n\n' + Array.from({ length: 4 }, (_, i) => '滚回底部后恢复自动吸底段落 ' + i).join('\n\n')));
  await settle();
  const followResumed = await page.evaluate(() => window.__jitter.stats());
  assert.equal(followResumed.stick, true, 'Resumed bottom follow must stay active on new output');
  assert.equal(followResumed.isAtBottom, true, 'Resumed bottom follow must track new output to bottom');

  // (12c) LongMarkdown (>32KB) subtle 1.5px upward wheel must not be dragged downward by LongMarkdown bottom-anchor fallback.
  const lmBase = await page.evaluate(() => window.__jitter.startLongMarkdownStream());
  await page.waitForTimeout(180);
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  const lmDetached = await page.evaluate(async () => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    const startTop = nativeDesc.get.call(host);
    host.dispatchEvent(new WheelEvent('wheel', { deltaY: -30, bubbles: true }));
    nativeDesc.set.call(host, startTop - 1.5);
    host.dispatchEvent(new Event('scroll'));
    await new Promise(requestAnimationFrame);
    return window.__jitter.stats();
  });
  assert.equal(lmDetached.stick, false, 'LongMarkdown 1.5px upward wheel must detach stickToBottom');
  await page.evaluate(t => window.__jitter.appendLastAssistant(t + '\n\n## 新增流式章节\n\n' + '上滚后超长 Markdown 流式追加绝不吸回底部。'.repeat(24)), lmBase);
  await page.waitForTimeout(220);
  await settle();
  const lmAfterAppend = await page.evaluate(() => window.__jitter.stats());
  assert.equal(lmAfterAppend.stick, false, 'LongMarkdown streaming after 1.5px upward wheel must keep stickToBottom off');
  assert.ok(Math.abs(lmAfterAppend.top - lmDetached.top) <= 1, `LongMarkdown streaming dragged upward-scrolled viewport down: ${lmDetached.top} -> ${lmAfterAppend.top}`);

  // 13. Shared HtmlTranscript downward wheel stability across stationary bottom, ordinary Lyra
  //     streaming, LongMarkdown streaming, CLI worldline streaming/tools/cards, approaching bottom,
  //     and nested scrollable blocks (using trusted browser `page.mouse.wheel` input pipeline):
  await page.evaluate(() => {
    window.__jitter.setMode('chat');
    window.__jitter.switchThread('t5-lyra-bottom-wheel', 18);
    window.__jitter.setRunning(true);
  });
  await settle();
  const lyraStreamSeed = await page.evaluate(() => {
    const base = '好的，开始普通 Lyra 流式输出：\n\n' + '初始流式内容用于贴底测试。'.repeat(10);
    window.__jitter.appendLastAssistant(base);
    window.__jitter.scrollToBottom();
    return base;
  });
  await settle();

  // (13a) Deterministic subpixel compositor clamp (-0.75px) + pre-RO DOM growth + cancelable downward wheel suppression while pinned.
  const subpixelAndPreRo = await page.evaluate(async (seed) => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    let text = seed + '\n\n第一段流式新增内容，确保触发钉底。';
    window.__jitter.appendLastAssistant(text);
    await new Promise(r => setTimeout(r, 50));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    const pinnedTop = nativeDesc.get.call(host);

    window.__switchEvents.length = 0;
    const cancelableDown = new WheelEvent('wheel', { deltaY: 120, bubbles: true, cancelable: true });
    host.dispatchEvent(cancelableDown);
    const setsInWheel = window.__switchEvents.filter(e => e.type === 'set').length;

    // Non-cancelable in-flight compositor subpixel clamp (-0.75px) still stays protected:
    nativeDesc.set.call(host, pinnedTop - 0.75);
    host.dispatchEvent(new Event('scroll'));
    await Promise.resolve();
    const afterSubpixelClamp = window.__jitter.stats();

    // Streaming DOM growing +48px ahead of ResizeObserver while downward scroll advances +10px:
    const lastRow = [...host.querySelectorAll('.html-transcript-row[data-group-index]')].at(-1);
    const preRoGrow = document.createElement('div');
    preRoGrow.style.height = '48px';
    lastRow.appendChild(preRoGrow);
    const preTop = nativeDesc.get.call(host);
    host.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
    nativeDesc.set.call(host, preTop + 10);
    host.dispatchEvent(new Event('scroll'));
    preRoGrow.remove();
    await new Promise(requestAnimationFrame);
    const afterPreRoDownScroll = window.__jitter.stats();

    text += '\n\n' + '继续流式输出验证吸底未丢失。'.repeat(12);
    window.__jitter.appendLastAssistant(text);
    await new Promise(r => setTimeout(r, 70));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return {
      defaultPrevented: cancelableDown.defaultPrevented,
      setsInWheel,
      afterSubpixelClamp,
      afterPreRoDownScroll,
      afterMoreStream: window.__jitter.stats(),
    };
  }, lyraStreamSeed);
  assert.equal(subpixelAndPreRo.defaultPrevented, true, 'Downward wheel while already pinned must preventDefault to avoid useless native boundary scroll');
  assert.equal(subpixelAndPreRo.setsInWheel, 0, 'Downward wheel while already pinned must not write scrollTop inside wheel listener');
  assert.equal(subpixelAndPreRo.afterSubpixelClamp.stick, true, 'Compositor subpixel clamp on downward wheel falsely detached stickToBottom');
  assert.equal(subpixelAndPreRo.afterPreRoDownScroll.stick, true, 'Downward wheel while streaming DOM grew ahead of ResizeObserver falsely detached stickToBottom');
  assert.equal(subpixelAndPreRo.afterMoreStream.stick, true, 'Subsequent Lyra streaming after downward wheel lost stickToBottom');
  assert.equal(subpixelAndPreRo.afterMoreStream.isAtBottom, true, 'Subsequent Lyra streaming after downward wheel ended off-bottom');

  // Helper to record frame-by-frame painted scroll positions, programmatic scrollTop sets, and trusted wheel events.
  // Optional `afterSampleTick(now)` runs in the post-paint macrotask *after* sampling the just-painted frame,
  // matching real Tauri IPC macrotask delivery without polluting the painted-frame sample before BeginMainFrame.
  await page.evaluate(() => {
    window.__installWheelProbe = (afterSampleTick) => {
      const host = document.querySelector('.html-transcript');
      const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
      const state = { frames: [], sets: [], wheels: [], active: true };
      const onWheel = (e) => {
        if (!state.active) return;
        state.wheels.push({
          deltaX: e.deltaX,
          deltaY: e.deltaY,
          isTrusted: e.isTrusted,
          cancelable: e.cancelable,
          defaultPrevented: e.defaultPrevented,
        });
      };
      host.addEventListener('wheel', onWheel, { passive: true });
      const prevDesc = Object.getOwnPropertyDescriptor(host, 'scrollTop');
      Object.defineProperty(host, 'scrollTop', {
        get() { return desc.get.call(this); },
        set(v) {
          const before = desc.get.call(this);
          if (prevDesc?.set) prevDesc.set.call(this, v);
          else desc.set.call(this, v);
          const after = desc.get.call(this);
          if (state.active) {
            const s = window.__jitter.stats();
            state.sets.push({ before, after, max: s.max, rowBottomRel: s.rowBottomRel });
          }
        },
        configurable: true,
      });
      const ch = new MessageChannel();
      ch.port1.onmessage = () => {
        if (!state.active) return;
        state.frames.push(window.__jitter.stats());
        afterSampleTick?.(performance.now());
      };
      const tick = () => {
        if (!state.active) return;
        ch.port2.postMessage(0);
        requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
      window.__stopWheelProbe = () => {
        state.active = false;
        host.removeEventListener('wheel', onWheel);
        if (prevDesc) Object.defineProperty(host, 'scrollTop', prevDesc);
        else delete host.scrollTop;
        return { frames: state.frames, sets: state.sets, wheels: state.wheels, finalStats: window.__jitter.stats() };
      };
    };
  });

  const center = await page.evaluate(() => window.__jitter.hostCenter());
  await page.mouse.move(center.x, center.y);

  // (13b) Stationary bottom + 20 trusted downward mouse wheel events: zero scrollTop writes, zero reversals, stays stuck.
  await page.evaluate(() => {
    window.__jitter.setRunning(false);
    window.__jitter.scrollToBottom();
  });
  await settle();
  await page.evaluate(() => window.__installWheelProbe());
  for (let i = 0; i < 20; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(16);
  }
  await settle();
  const assertPinnedRowBottomStable = (frames, label) => {
    const valid = frames.filter(f => f.rowBottomRel !== null);
    assert.ok(valid.length > 0, `${label}: expected painted frame samples with rowBottomRel`);
    const badGap = valid.find(f => f.rowBottomRel > -12.5 || f.rowBottomRel < -19.5);
    assert.equal(badGap, undefined, `${label}: painted frame deviated from -16px bottom padding: ${JSON.stringify(badGap)}`);
    let flips = 0, prevDir = 0;
    for (let i = 1; i < valid.length; i++) {
      const d = valid[i].rowBottomRel - valid[i - 1].rowBottomRel;
      if (Math.abs(d) > 2) {
        const dir = d > 0 ? 1 : -1;
        if (prevDir !== 0 && dir !== prevDir) flips++;
        prevDir = dir;
      }
    }
    assert.equal(flips, 0, `${label}: painted rowBottomRel oscillated ${flips} times`);
  };

  const idleWheel = await page.evaluate(() => window.__stopWheelProbe());
  assert.equal(idleWheel.wheels.length, 20, 'Expected 20 wheel events on stationary bottom');
  assert.ok(idleWheel.wheels.every(w => w.isTrusted && (!w.cancelable || w.defaultPrevented)) && idleWheel.wheels.some(w => w.cancelable && w.defaultPrevented), `Stationary bottom downward wheels must be trusted & cancelable ones prevented: ${JSON.stringify(idleWheel.wheels.slice(0, 3))}`);
  assert.equal(idleWheel.sets.length, 0, `Stationary bottom downward wheel triggered redundant scrollTop writes: ${idleWheel.sets.length}`);
  assert.ok(idleWheel.frames.every(f => f.stick), 'Stationary bottom downward wheel dropped stickToBottom');
  assertPinnedRowBottomStable(idleWheel.frames, 'Stationary bottom downward wheel');

  // (13c) Live ordinary Lyra 60fps Markdown streaming + 28 trusted downward mouse wheel events (no synthetic scrollBy!).
  await page.evaluate(() => {
    window.__jitter.setMode('chat');
    window.__jitter.setRunning(true);
    let cur = '普通 Lyra 实时流式输出开始：\n\n' + '初始段落内容用于撑满首屏。'.repeat(12);
    window.__jitter.appendLastAssistant(cur);
    window.__jitter.scrollToBottom();
    let step = 0;
    window.__lyraTimer = setInterval(() => {
      step++;
      cur += step % 2 === 0
        ? `\n第 ${step} 行普通 Lyra 实时流式文本，自动折行持续推高底部高度。`
        : ` 词元增量${step}`;
      window.__jitter.appendLastAssistant(cur);
    }, 28);
  });
  await page.waitForTimeout(90);
  await page.evaluate(() => window.__installWheelProbe());
  for (let i = 0; i < 28; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(140);
  const lyraLiveWheel = await page.evaluate(() => {
    clearInterval(window.__lyraTimer);
    return window.__stopWheelProbe();
  });
  await settle();
  assert.ok(lyraLiveWheel.wheels.every(w => w.isTrusted && (!w.cancelable || w.defaultPrevented)) && lyraLiveWheel.wheels.some(w => w.cancelable && w.defaultPrevented), 'Pinned Lyra streaming cancelable downward wheels must be prevented');
  for (let i = 1; i < lyraLiveWheel.frames.length; i++) {
    assert.ok(
      lyraLiveWheel.frames[i].top >= lyraLiveWheel.frames[i - 1].top - 0.5,
      `Lyra streaming bottom downward wheel reversed scrollTop: ${lyraLiveWheel.frames[i - 1].top} -> ${lyraLiveWheel.frames[i].top}`,
    );
  }
  assert.ok(lyraLiveWheel.frames.every(f => f.stick), 'Lyra streaming bottom downward wheel dropped stickToBottom');
  const lyraZeroGapSets = lyraLiveWheel.sets.filter(s => s.rowBottomRel !== null && s.rowBottomRel > -4);
  assert.equal(lyraZeroGapSets.length, 0, `Lyra streaming wrote premature 0px-gap scrollTop before measurement: ${JSON.stringify(lyraZeroGapSets.slice(0, 4))}`);
  assertPinnedRowBottomStable(lyraLiveWheel.frames, 'Lyra live streaming bottom downward wheel');
  assert.equal(lyraLiveWheel.finalStats.stick, true, 'Lyra streaming downward wheel must end stuck');
  assert.equal(lyraLiveWheel.finalStats.isAtBottom, true, 'Lyra streaming downward wheel must end at bottom');

  // Also check LongMarkdown (>32KB) chunk streaming + trusted downward mouse wheel at bottom:
  const lmStreamSeed = await page.evaluate(() => window.__jitter.startLongMarkdownStream());
  await page.waitForTimeout(160);
  await page.evaluate(() => window.__jitter.scrollToBottom());
  await settle();
  await page.evaluate((base) => {
    let cur = base;
    let step = 0;
    window.__lmTimer = setInterval(() => {
      step++;
      cur += `\n\n### 追加小节 ${step}\n\n` + '超长 Markdown 分块流式追加与滚轮并发测试内容。'.repeat(6);
      window.__jitter.appendLastAssistant(cur);
    }, 45);
    window.__installWheelProbe();
  }, lmStreamSeed);
  for (let i = 0; i < 16; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(25);
  }
  await page.waitForTimeout(140);
  const lmLiveWheel = await page.evaluate(() => {
    clearInterval(window.__lmTimer);
    return window.__stopWheelProbe();
  });
  await settle();
  for (let i = 1; i < lmLiveWheel.frames.length; i++) {
    assert.ok(
      lmLiveWheel.frames[i].top >= lmLiveWheel.frames[i - 1].top - 0.5,
      `LongMarkdown streaming downward wheel reversed scrollTop: ${lmLiveWheel.frames[i - 1].top} -> ${lmLiveWheel.frames[i].top}`,
    );
  }
  assert.ok(lmLiveWheel.frames.every(f => f.stick), 'LongMarkdown streaming downward wheel dropped stickToBottom');
  assertPinnedRowBottomStable(lmLiveWheel.frames, 'LongMarkdown streaming bottom downward wheel');
  assert.equal(lmLiveWheel.finalStats.isAtBottom, true, 'LongMarkdown streaming downward wheel ended off-bottom');

  // (13d) CLI Worldline (`mode = 'cli'`, `running = true`) live streaming + dynamic tool rows & extra card height toggles + 24 trusted downward wheel events.
  await page.evaluate(() => {
    window.__jitter.setMode('cli');
    window.__jitter.switchThread('t6-cli-worldline-wheel', 18);
    window.__jitter.setRunning(true);
    const cur = 'CLI 世界线流式输出与工具卡片并发：\n\n' + '初始回复正文。'.repeat(10);
    window.__cliSeed = cur;
    window.__jitter.appendLastAssistant(cur);
    window.__jitter.scrollToBottom();
  });
  await page.waitForTimeout(90);
  await settle();
  await page.evaluate(() => {
    let cur = window.__cliSeed;
    let step = 0;
    let lastAt = 0;
    window.__installWheelProbe((now) => {
      if (now - lastAt < 30) return;
      lastAt = now;
      step++;
      if (step % 3 === 0) window.__jitter.pushFoldedToolToLast();
      if (step % 5 === 0) window.__jitter.setCliExtraTall(v => !v);
      cur += `\nCLI 世界线实时增量第 ${step} 行，检验工具与额外插槽动态高度下滚稳定性。`;
      window.__jitter.appendLastAssistant(cur);
    });
  });
  for (let i = 0; i < 24; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(140);
  const cliLiveWheel = await page.evaluate(() => {
    const out = window.__stopWheelProbe();
    window.__jitter.setCliExtraTall(false);
    return out;
  });
  await settle();
  for (let i = 1; i < cliLiveWheel.frames.length; i++) {
    if (cliLiveWheel.frames[i].max >= cliLiveWheel.frames[i - 1].max) {
      assert.ok(
        cliLiveWheel.frames[i].top >= cliLiveWheel.frames[i - 1].top - 0.5,
        `CLI worldline streaming downward wheel reversed scrollTop without shrink: ${cliLiveWheel.frames[i - 1].top} -> ${cliLiveWheel.frames[i].top}`,
      );
    }
  }
  assert.ok(cliLiveWheel.frames.every(f => f.stick), 'CLI worldline streaming downward wheel dropped stickToBottom');
  assertPinnedRowBottomStable(cliLiveWheel.frames, 'CLI worldline streaming bottom downward wheel');
  assert.equal(cliLiveWheel.finalStats.isAtBottom, true, 'CLI worldline streaming downward wheel ended off-bottom');

  // (13e) Approaching bottom from ~100px above during active streaming via trusted downward wheel, then continuing to wheel at bottom:
  //       First settle the seed content at bottom, then scroll up ~100px and verify real starting distance before streaming + wheeling down.
  await page.evaluate(() => {
    const seed = '从底部上方自然滚回底部的持续流式文本：\n\n' + '填充段落内容确保高度充足。'.repeat(16);
    window.__approachSeed = seed;
    window.__jitter.appendLastAssistant(seed);
    window.__jitter.scrollToBottom();
  });
  await page.waitForTimeout(90);
  await settle();
  await page.mouse.wheel(0, -100);
  await settle();
  const beforeApproach = await page.evaluate(() => window.__jitter.stats());
  const approachStartGap = beforeApproach.max - beforeApproach.top;
  assert.equal(beforeApproach.stick, false, '100px upward wheel before approach test must detach stick');
  assert.ok(approachStartGap >= 60 && approachStartGap <= 150, `Approach test must start ~100px above bottom, got gap=${approachStartGap}`);
  await page.evaluate(() => {
    let cur = window.__approachSeed;
    let step = 0;
    window.__approachTimer = setInterval(() => {
      step++;
      cur += `\n接近底部流式追加第 ${step} 行。`;
      window.__jitter.appendLastAssistant(cur);
    }, 35);
    window.__installWheelProbe();
  });
  for (let i = 0; i < 18; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(140);
  const approachWheel = await page.evaluate(() => {
    clearInterval(window.__approachTimer);
    return window.__stopWheelProbe();
  });
  await settle();
  let stickDropAfterReengage = false;
  let seenFreeBeforeReengage = false;
  let firstReengageFrame = null;
  const postReengageFrames = [];
  for (const f of approachWheel.frames) {
    if (!f.stick) {
      if (!firstReengageFrame) seenFreeBeforeReengage = true;
      else stickDropAfterReengage = true;
    } else {
      if (!firstReengageFrame) firstReengageFrame = f;
      postReengageFrames.push(f);
    }
  }
  assert.equal(seenFreeBeforeReengage, true, 'Approach test must observe free-browsing frames before reaching bottom');
  assert.ok(firstReengageFrame !== null, 'Trusted downward wheel from ~100px above bottom must re-engage stickToBottom');
  assert.ok(firstReengageFrame.max - firstReengageFrame.top <= 2.5, `stickToBottom re-engaged prematurely before reaching bottom (gap=${firstReengageFrame.max - firstReengageFrame.top})`);
  assert.equal(stickDropAfterReengage, false, 'Approaching bottom via downward wheel oscillated stickToBottom back to false');
  assertPinnedRowBottomStable(postReengageFrames, 'Post-reengage frames after approaching bottom');
  for (let i = 1; i < approachWheel.frames.length; i++) {
    assert.ok(
      approachWheel.frames[i].top >= approachWheel.frames[i - 1].top - 0.5,
      `Approaching bottom via downward wheel reversed scrollTop: ${approachWheel.frames[i - 1].top} -> ${approachWheel.frames[i].top}`,
    );
  }

  // (13f) Immediate upward wheel after continuous downward wheel detaches immediately; partial downward wheel stays detached;
  //       nested `.ht-tool-output` vertical wheel and `<pre>` horizontal wheel remain native and unblocked.
  await page.mouse.wheel(0, -360);
  await settle();
  const lyraUp = await page.evaluate(() => window.__jitter.stats());
  assert.equal(lyraUp.stick, false, 'Upward wheel right after downward wheel must detach stickToBottom immediately');
  await page.mouse.wheel(0, 120);
  await settle();
  const lyraPartialDown = await page.evaluate(() => window.__jitter.stats());
  assert.equal(lyraPartialDown.stick, false, 'Partial downward wheel well above bottom must not re-engage stickToBottom');

  await page.evaluate(() => {
    window.__jitter.setMode('chat');
    window.__jitter.mountNestedScrollTurn();
    window.__jitter.scrollToBottom();
  });
  await settle();
  await page.evaluate(() => {
    const pre = document.querySelector('.codeblock pre');
    pre.style.whiteSpace = 'pre';
    pre.style.overflowWrap = 'normal';
    window.__jitter.scrollToBottom();
  });
  await settle();
  const nestedTargets = await page.evaluate(() => {
    const toolOut = document.querySelector('.ht-tool-output');
    const pre = document.querySelector('.codeblock pre');
    const tr = toolOut.getBoundingClientRect();
    const pr = pre.getBoundingClientRect();
    window.__installWheelProbe();
    return {
      tool: { x: Math.round(tr.left + tr.width / 2), y: Math.round(tr.top + tr.height / 2), sh: toolOut.scrollHeight, ch: toolOut.clientHeight },
      pre: { x: Math.round(pr.left + pr.width / 2), y: Math.round(pr.top + pr.height / 2), sw: pre.scrollWidth, cw: pre.clientWidth },
    };
  });
  assert.ok(nestedTargets.tool.sh > nestedTargets.tool.ch + 20, 'Nested .ht-tool-output fixture must overflow vertically');
  assert.ok(nestedTargets.pre.sw > nestedTargets.pre.cw + 20, 'Nested codeblock <pre> fixture must overflow horizontally');

  await page.mouse.move(nestedTargets.tool.x, nestedTargets.tool.y);
  await page.mouse.wheel(0, 140);
  await settle();
  const innerAfterDown = await page.evaluate(() => document.querySelector('.ht-tool-output').scrollTop);
  assert.ok(innerAfterDown > 20, `Nested .ht-tool-output downward wheel was blocked (scrollTop=${innerAfterDown})`);
  await page.mouse.wheel(0, -60);
  await settle();
  const innerAfterUp = await page.evaluate(() => document.querySelector('.ht-tool-output').scrollTop);
  assert.ok(innerAfterUp < innerAfterDown, `Nested .ht-tool-output upward wheel did not scroll inner container (${innerAfterDown} -> ${innerAfterUp})`);

  await page.mouse.move(nestedTargets.pre.x, nestedTargets.pre.y);
  await page.mouse.wheel(120, 0);
  await settle();
  const nestedProbe = await page.evaluate(() => ({
    preLeft: document.querySelector('.codeblock pre').scrollLeft,
    probe: window.__stopWheelProbe(),
  }));
  assert.ok(nestedProbe.preLeft > 10, `Horizontal wheel on codeblock <pre> was blocked (scrollLeft=${nestedProbe.preLeft})`);
  assert.ok(nestedProbe.probe.wheels.every(w => !w.defaultPrevented), 'Nested tool output & horizontal codeblock wheel events must not be preventDefaulted by HtmlTranscript');
  assert.equal(nestedProbe.probe.finalStats.stick, true, 'Scrolling inside nested .ht-tool-output or horizontal <pre> must preserve outer stickToBottom');

  // (13g) Repeated passive <-> non-passive wheel listener mode transitions:
  //       pinned (cancelable & prevented) -> upward detach -> free browse down (cancelable === false) ->
  //       scroll to bottom re-engage -> pinned down (cancelable & prevented) -> second upward detach ->
  //       free browse down again (cancelable === false, zero leaked blocking listener).
  await page.evaluate(() => {
    window.__jitter.switchThread('t7-wheel-mode-cycle', 22);
    window.__jitter.scrollToBottom();
  });
  await settle();
  const c2 = await page.evaluate(() => window.__jitter.hostCenter());
  await page.mouse.move(c2.x, c2.y);
  await page.waitForTimeout(160);

  const captureSingleWheel = async (dx, dy) => {
    await page.evaluate(() => {
      window.__singleWheel = null;
      window.__singleWheelFn = e => {
        window.__singleWheel = { cancelable: e.cancelable, defaultPrevented: e.defaultPrevented, isTrusted: e.isTrusted };
      };
      window.addEventListener('wheel', window.__singleWheelFn, { passive: true });
    });
    await page.mouse.wheel(dx, dy);
    await settle();
    await page.waitForTimeout(150);
    return page.evaluate(() => {
      window.removeEventListener('wheel', window.__singleWheelFn);
      return { wheel: window.__singleWheel, stats: window.__jitter.stats() };
    });
  };

  const step1Pinned = await captureSingleWheel(0, 120);
  assert.equal(step1Pinned.wheel?.cancelable, true, 'Pinned bottom must attach cancelable wheel listener');
  assert.equal(step1Pinned.wheel?.defaultPrevented, true, 'Pinned bottom downward wheel must be prevented');
  assert.equal(step1Pinned.stats.stick, true);

  await page.mouse.wheel(0, -480);
  await settle();
  await page.waitForTimeout(150);
  const step2Free = await captureSingleWheel(0, 120);
  assert.equal(step2Free.stats.stick, false, 'Free browsing partway down must stay detached');
  assert.equal(step2Free.wheel?.cancelable, false, 'Free browsing after 1st detach must restore passive wheel fast-path (cancelable === false)');

  for (let i = 0; i < 8; i++) {
    await page.mouse.wheel(0, 200);
    await page.waitForTimeout(20);
  }
  await settle();
  await page.waitForTimeout(160);
  const step3Reengaged = await captureSingleWheel(0, 120);
  assert.equal(step3Reengaged.stats.stick, true, 'Scrolling to bottom must re-engage stick');
  assert.equal(step3Reengaged.wheel?.cancelable, true, 'Re-engaged bottom must re-attach cancelable wheel listener');
  assert.equal(step3Reengaged.wheel?.defaultPrevented, true, 'Re-engaged bottom downward wheel must be prevented');

  await page.mouse.wheel(0, -480);
  await settle();
  await page.waitForTimeout(150);
  const step4FreeAgain = await captureSingleWheel(0, 120);
  assert.equal(step4FreeAgain.stats.stick, false, '2nd upward wheel must detach stick');
  assert.equal(step4FreeAgain.wheel?.cancelable, false, 'Free browsing after 2nd detach must have zero leaked blocking wheel listener (cancelable === false)');

  // 14. Expanded thought process bottom scroll stability (both live streaming <32KB with file refs
  //     and >32KB LongMarkdown expanded thought above conclusion):
  // (14a) Desktop live streaming with expanded thought + file references: wheeling down from scrolled-up
  //       position into bottom and continuing to wheel at bottom must have zero scrollTop reversals.
  await page.evaluate(() => {
    window.__jitter.mountExpandedThoughtTurn({ tid: 't9-live-thought', paragraphs: 18, live: true, preExpand: true });
    window.__jitter.scrollToBottom();
  });
  await page.waitForTimeout(90);
  await settle();
  const cThought = await page.evaluate(() => window.__jitter.hostCenter());
  await page.mouse.move(cThought.x, cThought.y);
  await page.mouse.wheel(0, -260);
  await settle();
  const beforeThoughtWheel = await page.evaluate(() => window.__jitter.stats());
  assert.equal(beforeThoughtWheel.stick, false, 'Upward wheel on expanded live thought must detach stick');
  await page.evaluate(() => {
    let step = 0, lastAt = 0;
    window.__installWheelProbe((now) => {
      if (now - lastAt < 32) return;
      lastAt = now;
      step++;
      window.__jitter.appendLastThoughtDelta(
        step % 2 === 0
          ? `\n\n新增思考步骤 ${step}：核查 src/components/HtmlTurn.tsx 展开态流式渲染与行高稳定。`
          : ` 补充推理词元 ${step}，持续增长底部高度。`,
      );
    });
  });
  for (let i = 0; i < 22; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(140);
  const liveThoughtOut = await page.evaluate(() => window.__stopWheelProbe());
  await settle();
  for (let i = 1; i < liveThoughtOut.frames.length; i++) {
    assert.ok(
      liveThoughtOut.frames[i].top >= liveThoughtOut.frames[i - 1].top - 0.5,
      `Live expanded thought downward wheel reversed scrollTop: ${liveThoughtOut.frames[i - 1].top} -> ${liveThoughtOut.frames[i].top}`,
    );
  }
  const pinnedThoughtFrames = liveThoughtOut.frames.filter(f => f.stick && f.isAtBottom);
  assert.ok(pinnedThoughtFrames.length > 0, 'Downward wheel on live expanded thought must reach and re-engage bottom');
  assertPinnedRowBottomStable(pinnedThoughtFrames, 'Live expanded thought pinned bottom frames');
  assert.equal(liveThoughtOut.finalStats.stick, true, 'Live expanded thought downward wheel must end stuck');
  assert.equal(liveThoughtOut.finalStats.isAtBottom, true, 'Live expanded thought downward wheel must end at bottom');

  // (14b) Finished >32KB LongMarkdown thought expanded at top of turn (with conclusion below it),
  //       scrolled/dragged near bottom (max - 700) then wheeled down into bottom: zero backward yanks.
  await page.evaluate(() => {
    window.__jitter.mountExpandedThoughtTurn({ tid: 't10-long-thought', paragraphs: 300, live: false, withConclusion: true, preExpand: false });
    window.__jitter.scrollToBottom();
  });
  await settle();
  await page.mouse.wheel(0, -600);
  await settle();
  await page.locator('.ht-turn-fold').last().click();
  await settle();
  const procFold14 = page.locator('.ht-process-fold').last();
  if ((await procFold14.getAttribute('aria-expanded')) === 'false') { await procFold14.click(); await settle(); }
  const thoughtFold14 = page.locator('.ht-thought-fold').last();
  if ((await thoughtFold14.getAttribute('aria-expanded')) === 'false') { await thoughtFold14.click(); await settle(); }
  const hasLongThoughtVirtual = await page.evaluate(() => document.querySelectorAll('.ht-thought-body [data-markdown-virtual]').length);
  assert.equal(hasLongThoughtVirtual, 1, 'Expected >32KB expanded thought to mount LongMarkdown');
  await page.mouse.move(cThought.x, cThought.y);
  await page.evaluate(() => {
    window.__installWheelProbe();
    const host = document.querySelector('.html-transcript');
    const max = Math.max(0, host.scrollHeight - host.clientHeight);
    host.scrollTop = Math.max(0, max - 700);
    host.dispatchEvent(new Event('scroll'));
  });
  for (let i = 0; i < 14; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(26);
  }
  await settle();
  const longThoughtOut = await page.evaluate(() => window.__stopWheelProbe());
  for (let i = 1; i < longThoughtOut.frames.length; i++) {
    const a = longThoughtOut.frames[i - 1], b = longThoughtOut.frames[i];
    if (b.max >= a.max) {
      assert.ok(
        b.top >= a.top - 0.5,
        `Expanded >32KB thought downward wheel near bottom reversed scrollTop without shrink: ${a.top} -> ${b.top}`,
      );
    }
    const gapA = a.max - a.top, gapB = b.max - b.top;
    assert.ok(
      gapB <= gapA + 1,
      `Expanded >32KB thought downward wheel bounced away from bottom (gap ${gapA} -> ${gapB})`,
    );
    if (a.rowBottomRel !== null && b.rowBottomRel !== null) {
      assert.ok(
        b.rowBottomRel <= a.rowBottomRel + 1,
        `Expanded >32KB thought downward wheel bounced visual row downward (${a.rowBottomRel} -> ${b.rowBottomRel})`,
      );
    }
  }
  assert.equal(longThoughtOut.finalStats.stick, true, 'Expanded >32KB thought downward wheel must re-engage stick');
  assert.equal(longThoughtOut.finalStats.isAtBottom, true, 'Expanded >32KB thought downward wheel must land at bottom');

  // (13h) Real mounted TerminalSessionView end-to-end:
  //       - Trusted downward wheel at bottom while `terminal:agy-turns` streams stays pinned without reversals or rowBottomRel bounce.
  //       - Upward wheel detaches reading position, and AUTOMATIC queue delivery (`dispatchTerminalQueuedPrompt(..., { auto: true })`)
  //         plus subsequent turn streaming MUST NOT yank the user's scrolled-up reading position back to bottom.
  //       - Explicit user prompt submit via TerminalComposer (`Enter`) MUST re-engage bottom follow and scroll to bottom.
  await page.evaluate(() => window.__jitter.mountRealTerminalSession('t8-real-cli'));
  await page.waitForTimeout(300);
  await settle();
  assert.deepEqual(errors, [], `Page errors when mounting TerminalSessionView: ${JSON.stringify(errors)}`);
  const initialRealCli = await page.evaluate(() => {
    const host = document.querySelector('.html-transcript');
    return host ? { ...window.__jitter.realCliStats(), ch: host.clientHeight, sh: host.scrollHeight } : null;
  });
  assert.ok(initialRealCli && initialRealCli.top > 200, `Expected real TerminalSessionView to scroll to bottom, got ${JSON.stringify(initialRealCli)}`);
  const c3 = await page.evaluate(() => window.__jitter.hostCenter());
  await page.mouse.move(c3.x, c3.y);

  // Stream real terminal:agy-turns updates while rolling trusted downward wheel on real TerminalSessionView:
  await page.evaluate(() => {
    let step = 0;
    let lastAt = 0;
    window.__realCliFrames = [];
    window.__realCliSampling = true;
    const ch = new MessageChannel();
    ch.port1.onmessage = () => {
      if (!window.__realCliSampling) return;
      window.__realCliFrames.push(window.__jitter.realCliStats());
      const now = performance.now();
      if (now - lastAt >= 30) {
        lastAt = now;
        step++;
        window.__jitter.emitRealCliTurns(turns => {
          const last = turns[turns.length - 1];
          if (step % 3 === 0) {
            last.processItems.push({ id: 'rs-' + step, stepIndex: step, itemType: 'tool', kind: 'read', title: 'Read file #' + step, status: 'completed' });
          }
          last.response += `\n真实 TerminalSessionView 世界线流式追加第 ${step} 行内容。`;
        });
      }
    };
    const tick = () => {
      if (!window.__realCliSampling) return;
      ch.port2.postMessage(0);
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  for (let i = 0; i < 20; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(120);
  const realCliStreamOut = await page.evaluate(() => {
    window.__realCliSampling = false;
    return { frames: window.__realCliFrames, final: window.__jitter.realCliStats() };
  });
  await settle();
  for (let i = 1; i < realCliStreamOut.frames.length; i++) {
    assert.ok(
      realCliStreamOut.frames[i].top >= realCliStreamOut.frames[i - 1].top - 0.5,
      `Real TerminalSessionView downward wheel reversed scrollTop: ${realCliStreamOut.frames[i - 1].top} -> ${realCliStreamOut.frames[i].top}`,
    );
  }
  assertPinnedRowBottomStable(realCliStreamOut.frames, 'Real TerminalSessionView streaming downward wheel');
  assert.equal(realCliStreamOut.final.isAtBottom, true, 'Real TerminalSessionView downward wheel must stay at bottom');

  // Scroll UP in real TerminalSessionView to inspect history, then trigger AUTO queue dispatch + new turn streaming:
  await page.mouse.wheel(0, -420);
  await settle();
  const realCliReading = await page.evaluate(() => window.__jitter.realCliStats());
  assert.equal(realCliReading.isAtBottom, false, 'Upward wheel on real TerminalSessionView must leave bottom');

  await page.evaluate(() => {
    // Queue prompt while Turn 1 is still running, then finish Turn 1 so terminalPromptQueue's
    // real reactive scheduler auto-dispatches it (`dispatchTerminalQueuedPrompt(..., { auto: true })`).
    window.__jitter.enqueueRealCliPrompt('自动队列投递的下一轮提示词');
    window.__jitter.setRealCliRunning(false);
  });
  await page.waitForFunction(
    () => window.__jitter.realCliStats().sentPrompts.some(p => p.text.includes('自动队列投递的下一轮提示词')),
    null,
    { timeout: 5000 },
  );
  await page.evaluate(() => {
    window.__jitter.setRealCliRunning(true);
    window.__jitter.emitRealCliTurns(turns => {
      turns.push({
        index: turns.length,
        prompt: '自动队列投递的下一轮提示词',
        promptTimestamp: Date.now(),
        response: '新轮流式回复开始：\n\n' + '自动投递后流式输出绝不能抢走用户上滚的阅读位置。'.repeat(10),
        processItems: [{ id: 'auto-s1', stepIndex: 0, itemType: 'tool', kind: 'search', title: 'Search workspace', status: 'in_progress' }],
        asks: [],
      });
    });
  });
  await page.waitForTimeout(120);
  await settle();
  const afterAutoDispatch = await page.evaluate(() => window.__jitter.realCliStats());
  assert.equal(afterAutoDispatch.isAtBottom, false, 'CLI auto-queued turn dispatch must NOT steal user reading position back to bottom');
  assert.ok(
    Math.abs(afterAutoDispatch.top - realCliReading.top) <= 1,
    `CLI auto-queued turn dispatch shifted scrolled-up reading position: ${realCliReading.top} -> ${afterAutoDispatch.top}`,
  );

  // Now user explicitly submits a prompt via TerminalComposer -> MUST scroll back to bottom!
  await page.evaluate(() => {
    window.__jitter.setRealCliRunning(false);
  });
  await settle();
  const cliTa = page.locator('textarea.composer-input');
  await cliTa.click();
  await cliTa.fill('用户主动按回车发送的新消息');
  await cliTa.press('Enter');
  await page.waitForTimeout(120);
  await settle();
  const afterExplicitUserSend = await page.evaluate(() => window.__jitter.realCliStats());
  assert.ok(
    afterExplicitUserSend.sentPrompts.some(p => p.text.includes('用户主动按回车发送的新消息')),
    'Explicit Enter in TerminalComposer must send prompt to terminal',
  );
  assert.equal(afterExplicitUserSend.isAtBottom, true, 'Explicit user prompt submission in TerminalSessionView must return to bottom');

  // (14c) Real TerminalSessionView with expanded CLI thought process streaming + downward wheel to bottom:
  await page.evaluate(() => {
    window.__jitter.setRealCliRunning(true);
    window.__jitter.emitRealCliTurns(turns => {
      turns.push({
        index: turns.length,
        prompt: '用户主动按回车发送的新消息',
        promptTimestamp: Date.now(),
        response: '',
        processItems: [
          {
            id: 'cli-th-1',
            stepIndex: 0,
            itemType: 'thought',
            title: Array.from({ length: 16 }, (_, k) => `CLI 世界线思考步骤 ${k + 1}：检查 src/components/HtmlTranscript.tsx 展开思考流式吸底。`.repeat(2)).join('\n\n'),
          },
        ],
        asks: [],
      });
    });
  });
  await page.waitForTimeout(100);
  await settle();
  await page.mouse.wheel(0, -180);
  await settle();
  const cliProcFold = page.locator('.ht-process-fold').last();
  if ((await cliProcFold.getAttribute('aria-expanded')) === 'false') { await cliProcFold.click(); await settle(); }
  const cliThoughtFold = page.locator('.ht-thought-fold').last();
  if ((await cliThoughtFold.getAttribute('aria-expanded')) === 'false') { await cliThoughtFold.click(); await settle(); }
  await page.mouse.move(c3.x, c3.y);
  await page.mouse.wheel(0, -240);
  await settle();
  await page.evaluate(() => {
    let step = 0, lastAt = 0;
    window.__cliThoughtFrames = [];
    window.__cliThoughtSampling = true;
    const ch = new MessageChannel();
    ch.port1.onmessage = () => {
      if (!window.__cliThoughtSampling) return;
      window.__cliThoughtFrames.push(window.__jitter.realCliStats());
      const now = performance.now();
      if (now - lastAt >= 32) {
        lastAt = now;
        step++;
        window.__jitter.emitRealCliTurns(turns => {
          const last = turns[turns.length - 1];
          const th = last.processItems.find(p => p.itemType === 'thought');
          if (th) th.title += `\n\n新增 CLI 思考推理 ${step}：验证 src/components/HtmlTurn.tsx 展开态无回退抽搐。`;
        });
      }
    };
    const tick = () => {
      if (!window.__cliThoughtSampling) return;
      ch.port2.postMessage(0);
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  for (let i = 0; i < 20; i++) {
    await page.mouse.wheel(0, 120);
    await page.waitForTimeout(24);
  }
  await page.waitForTimeout(140);
  const cliThoughtOut = await page.evaluate(() => {
    window.__cliThoughtSampling = false;
    return { frames: window.__cliThoughtFrames, final: window.__jitter.realCliStats() };
  });
  await settle();
  for (let i = 1; i < cliThoughtOut.frames.length; i++) {
    assert.ok(
      cliThoughtOut.frames[i].top >= cliThoughtOut.frames[i - 1].top - 0.5,
      `Real TerminalSessionView expanded thought downward wheel reversed scrollTop: ${cliThoughtOut.frames[i - 1].top} -> ${cliThoughtOut.frames[i].top}`,
    );
  }
  assert.equal(cliThoughtOut.final.isAtBottom, true, 'Real TerminalSessionView expanded thought downward wheel must land at bottom');

  assert.deepEqual(errors, [], `Uncaught page errors: ${JSON.stringify(errors)}`);
  console.log('chat jitter regression checks passed (Composer backspace/IME, TerminalComposer typing, bottom-clamp stick, LongMarkdown 1.25x DPI streaming, compositor downward wheel scroll, switch downward wheel stability, CLI slot identity, zero RO loops, zero bottom bounce, upward-scroll detach lock, Lyra/CLI trusted bottom downward wheel, nested scroll passthrough & expanded thought bottom stability)');
} finally {
  await browser.close();
  server.close();
}
