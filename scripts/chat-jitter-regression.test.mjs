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
import { createSignal, createEffect, Show } from 'solid-js';
import { HtmlTranscript } from './src/components/HtmlTranscript';
import { Composer } from './src/components/Composer';
import { TerminalComposer } from './src/components/TerminalComposer';
import { state, setState } from './src/store';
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
let handle;
let lastScrollTop = 0;
let userScrollEvents = 0;

window.__jitter = {
  setMode,
  setShowPanel,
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
      next[next.length - 1] = {
        ...last,
        turn: undefined,
        body: [{ ...last.body[0], text }],
      };
      return next;
    });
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
  createEffect(() => {
    const g = groups();
    const last = g[g.length - 1];
    return [g.length, last?.body?.length ?? 0, last?.body?.at(-1)?.text?.length ?? 0];
  }, () => {
    queueMicrotask(() => {
      if (stick()) handle?.scrollToBottom();
    });
  });

  return (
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
                  <div class="cli-turn-extras" data-extra-rev={cliSlotRev()}>after-extra</div>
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
    window.__TAURI_INTERNALS__ = { invoke: async () => null, transformCallback: () => 0, convertFileSrc: (p) => p };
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
  //     - Bottom turn growth via parent microtask scrollToBottom() must commit row height + 16px
  //       BOTTOM padding atomically in ONE scrollTop write (never overshooting to 0px bottom gap
  //       then snapping 16px back up on layout()).
  //     - Scrolling down into unmeasured shorter tail turns that clamp onto the real bottom must
  //       synchronize both internal keepBottom and parent stickToBottom without split-brain.
  const atomicGrow = await page.evaluate(async () => {
    window.__switchEvents.length = 0;
    window.__jitter.growClosedLastAssistant('\n\n新增底部段落一，检查单次原子钉底无 16px 二次回弹。\n\n新增底部段落二。');
    await new Promise(r => setTimeout(r, 0));
    const afterMicrotask = window.__jitter.stats();
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return {
      sets: window.__switchEvents.filter(e => e.type === 'set'),
      afterMicrotask,
      afterSettle: window.__jitter.stats(),
    };
  });
  assert.equal(atomicGrow.sets.length, 1, `Bottom turn growth wrote scrollTop ${atomicGrow.sets.length} times (double-snap bounce): ${JSON.stringify(atomicGrow.sets)}`);
  assert.ok(Math.abs(atomicGrow.afterMicrotask.rowBottomRel - atomicGrow.afterSettle.rowBottomRel) <= 1, `Bottom row bounced vertically between microtask and layout: ${atomicGrow.afterMicrotask.rowBottomRel} -> ${atomicGrow.afterSettle.rowBottomRel}`);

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
    await new Promise(r => setTimeout(r, 0));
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

  // 13. Ordinary Lyra live streaming + downward mouse wheel at bottom:
  //     - Continuous downward wheel at bottom during active 60fps Markdown streaming must NEVER
  //       oscillate or drop stickToBottom (including when compositor subpixel max clamps ~0.6-0.8px
  //       below main-thread integer max or when streaming DOM grows ahead of ResizeObserver).
  //     - Smooth downward wheel within one wheel notch of bottom during active streaming must lock
  //       cleanly onto bottom without repeated up/down rowBottomRel twitching.
  //     - Explicit upward wheel still detaches immediately, and partial downward wheel well above
  //       bottom keeps stickToBottom off.
  await page.evaluate(() => {
    window.__jitter.setMode('chat');
    window.__jitter.switchThread('t5-lyra-bottom-wheel', 18);
  });
  await settle();
  const lyraStreamSeed = await page.evaluate(() => {
    const base = '好的，开始普通 Lyra 流式输出：\n\n' + '初始流式内容用于贴底测试。'.repeat(10);
    window.__jitter.appendLastAssistant(base);
    return base;
  });
  // Turn running=true for active Lyra Markdown rAF reveal
  await page.evaluate(() => {
    window.__jitter.scrollToBottom();
  });
  await settle();

  // (13a) Subpixel compositor clamp (-0.75px) on downward wheel + pre-RO DOM growth during downward wheel while pinned.
  const subpixelAndPreRo = await page.evaluate(async (seed) => {
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
    let text = seed + '\n\n第一段流式新增内容，确保触发钉底。';
    window.__jitter.appendLastAssistant(text);
    await new Promise(r => setTimeout(r, 40));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    const pinnedTop = nativeDesc.get.call(host);

    // Simulate downward wheel where compositor physical-pixel max sits 0.75px below main-thread pinnedTop:
    host.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
    nativeDesc.set.call(host, pinnedTop - 0.75);
    host.dispatchEvent(new Event('scroll'));
    await Promise.resolve();
    const afterSubpixelClamp = window.__jitter.stats();

    // Simulate streaming DOM growing +48px ahead of ResizeObserver while downward wheel advances scrollTop +10px:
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
    await new Promise(r => setTimeout(r, 60));
    await new Promise(requestAnimationFrame);
    await new Promise(requestAnimationFrame);
    return { afterSubpixelClamp, afterPreRoDownScroll, afterMoreStream: window.__jitter.stats(), text };
  }, lyraStreamSeed);
  assert.equal(subpixelAndPreRo.afterSubpixelClamp.stick, true, 'Compositor subpixel clamp on downward wheel falsely detached stickToBottom');
  assert.equal(subpixelAndPreRo.afterPreRoDownScroll.stick, true, 'Downward wheel while streaming DOM grew ahead of ResizeObserver falsely detached stickToBottom');
  assert.equal(subpixelAndPreRo.afterMoreStream.stick, true, 'Subsequent Lyra streaming after downward wheel lost stickToBottom');
  assert.equal(subpixelAndPreRo.afterMoreStream.isAtBottom, true, 'Subsequent Lyra streaming after downward wheel ended off-bottom');

  // (13b) Continuous live Lyra streaming + smooth downward wheel near/at bottom must not twitch back and forth.
  const liveWheelResult = await page.evaluate(async () => {
    const base = window.__jitter.startLongMarkdownStream().slice(0, 2400);
    window.__jitter.appendLastAssistant(base);
    window.__jitter.scrollToBottom();
    await new Promise(r => setTimeout(r, 60));
    await new Promise(requestAnimationFrame);
    const host = document.querySelector('.html-transcript');
    const nativeDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');

    // Start live Lyra streaming chunks every 35ms (triggers Markdown live rAF reveal)
    let cur = base;
    let step = 0;
    const timer = setInterval(() => {
      step++;
      cur += `\n第 ${step} 行普通 Lyra 实时流式输出内容，自动折行持续推高底部高度。`;
      window.__jitter.appendLastAssistant(cur);
    }, 35);
    await new Promise(r => setTimeout(r, 180));

    // Nudge 18px above bottom (inside bottom region), then roll smooth downward wheel notches continuously!
    host.dispatchEvent(new WheelEvent('wheel', { deltaY: -24, bubbles: true }));
    nativeDesc.set.call(host, nativeDesc.get.call(host) - 18);
    host.dispatchEvent(new Event('scroll'));
    await new Promise(r => setTimeout(r, 20));

    const paintedRowBots = [];
    const paintedTops = [];
    let sampling = true;
    const ch = new MessageChannel();
    ch.port1.onmessage = () => {
      if (!sampling) return;
      const s = window.__jitter.stats();
      paintedTops.push(s.top);
      if (s.rowBottomRel !== null) paintedRowBots.push(s.rowBottomRel);
    };
    const sampleTick = () => {
      if (!sampling) return;
      ch.port2.postMessage(0);
      requestAnimationFrame(sampleTick);
    };
    requestAnimationFrame(sampleTick);

    for (let i = 0; i < 8; i++) {
      host.dispatchEvent(new WheelEvent('wheel', { deltaY: 120, bubbles: true }));
      host.scrollBy({ top: 120, behavior: 'smooth' });
      await new Promise(r => setTimeout(r, 45));
    }
    await new Promise(r => setTimeout(r, 160));
    clearInterval(timer);
    sampling = false;
    await new Promise(requestAnimationFrame);
    return { paintedTops, paintedRowBots, finalStats: window.__jitter.stats() };
  });
  for (let i = 1; i < liveWheelResult.paintedTops.length; i++) {
    assert.ok(
      liveWheelResult.paintedTops[i] >= liveWheelResult.paintedTops[i - 1] - 0.5,
      `Lyra streaming bottom downward wheel reversed scrollTop: ${liveWheelResult.paintedTops[i - 1]} -> ${liveWheelResult.paintedTops[i]}`,
    );
  }
  let rowBotFlips = 0, prevBotDir = 0;
  for (let i = 1; i < liveWheelResult.paintedRowBots.length; i++) {
    const d = liveWheelResult.paintedRowBots[i] - liveWheelResult.paintedRowBots[i - 1];
    if (Math.abs(d) > 2) {
      const dir = d > 0 ? 1 : -1;
      if (prevBotDir !== 0 && dir !== prevBotDir) rowBotFlips++;
      prevBotDir = dir;
    }
  }
  assert.equal(rowBotFlips, 0, `Lyra streaming bottom downward wheel twitched rowBottomRel ${rowBotFlips} times: ${JSON.stringify(liveWheelResult.paintedRowBots)}`);
  assert.equal(liveWheelResult.finalStats.stick, true, 'Lyra streaming bottom downward wheel failed to stay pinned');
  assert.equal(liveWheelResult.finalStats.isAtBottom, true, 'Lyra streaming bottom downward wheel ended off-bottom');

  // (13c) While running=true, upward wheel (-360px) detaches immediately and partial downward wheel (+120px) well above bottom stays detached.
  await page.mouse.move(560, 320);
  await page.mouse.wheel(0, -360);
  await settle();
  const lyraUp = await page.evaluate(() => window.__jitter.stats());
  assert.equal(lyraUp.stick, false, 'Upward wheel during live Lyra streaming must detach stickToBottom');
  await page.mouse.wheel(0, 120);
  await settle();
  const lyraPartialDown = await page.evaluate(() => window.__jitter.stats());
  assert.equal(lyraPartialDown.stick, false, 'Partial downward wheel well above bottom during live Lyra streaming must not re-engage stickToBottom');

  assert.deepEqual(errors, [], `Uncaught page errors: ${JSON.stringify(errors)}`);
  console.log('chat jitter regression checks passed (Composer backspace/IME, TerminalComposer typing, bottom-clamp stick, LongMarkdown 1.25x DPI streaming, compositor downward wheel scroll, switch downward wheel stability, CLI slot identity, zero RO loops, zero bottom bounce, upward-scroll detach lock & Lyra live streaming bottom downward wheel stability)');
} finally {
  await browser.close();
  server.close();
}
