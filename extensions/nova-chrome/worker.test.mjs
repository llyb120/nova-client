import { test, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { runInNewContext } from 'node:vm';
import { webcrypto } from 'node:crypto';

const timers = new Set();
const setTimeout = (fn, ms, ...args) => {
  const timer = globalThis.setTimeout(fn, ms, ...args);
  timers.add(timer);
  return timer;
};
const clearTimeout = timer => {
  timers.delete(timer);
  globalThis.clearTimeout(timer);
};
const setInterval = (fn, ms, ...args) => {
  const timer = globalThis.setInterval(fn, ms, ...args);
  timers.add(timer);
  return timer;
};
const clearInterval = timer => {
  timers.delete(timer);
  globalThis.clearInterval(timer);
};
afterEach(async () => {
  await new Promise(resolve => setImmediate(resolve));
  for (const t of timers) {
    globalThis.clearTimeout(t);
    globalThis.clearInterval(t);
  }
  timers.clear();
});

const event = () => ({
  listeners: [],
  addListener(fn) { this.listeners.push(fn); },
  emit(...args) { for (const fn of this.listeners) fn(...args); },
});

function createHarness(overrides = {}) {
  const cdpCalls = [];
  let tab = { id: 11, windowId: 5, url: 'https://example.com', title: 'Example', active: true, status: 'complete', groupId: -1, incognito: false };
  let win = { id: 5, state: 'normal', incognito: false };
  const chrome = {
    downloads: { search: async () => [] },
    extension: { isAllowedIncognitoAccess: async () => true },
    storage: { session: { get: async () => ({}), set: async () => {} }, local: { get: async () => ({}), set: async () => {} } },
    tabs: {
      query: async () => [tab],
      get: async () => ({ ...tab }),
      update: async (_id, props) => { Object.assign(tab, props); return { ...tab }; },
      create: async props => ({ ...tab, id: 12, url: props.url || 'about:blank' }),
      remove: async () => {},
      group: async () => 1,
      ungroup: async () => {},
      onRemoved: event(),
      onReplaced: event(),
      onUpdated: event(),
      ...overrides.tabs,
    },
    tabGroups: { query: async () => [], update: async () => {}, ...overrides.tabGroups },
    windows: {
      get: async () => ({ ...win }),
      getAll: async () => [{ ...win }],
      update: async (_id, props) => { win = { ...win, ...props }; return { ...win }; },
      create: async props => ({ id: 6, incognito: !!props.incognito, tabs: [{ ...tab, id: 13, url: props.url }] }),
      ...overrides.windows,
    },
    debugger: {
      attach: async () => {},
      detach: async () => {},
      sendCommand: async (_target, method, params) => {
        cdpCalls.push([method, params]);
        if (overrides.onCdp) {
          const out = await overrides.onCdp(method, params, chrome);
          if (out !== undefined) return out;
        }
        if (method === 'Page.getFrameTree') return { frameTree: { frame: { id: 'main-frame' } } };
        if (method === 'Page.createIsolatedWorld') return { executionContextId: 7 };
        if (method === 'Page.captureScreenshot') return { data: 'jpegdata' };
        if (method === 'Runtime.evaluate') {
          const expr = String(params?.expression || '');
          if (expr.includes('__novaBrowser.waitEditableFocus')) return { result: { value: { focused: true } } };
          if (expr.includes('__novaBrowser.verifyTyped(')) return { result: { value: { ok: true, focused: true, matched: true } } };
          if (expr.includes('__novaBrowser.resolve(')) return { result: { value: { x: 240, y: 120, rect: [200, 100, 80, 40], name: 'Search', editable: true } } };
          if (expr.includes('__novaBrowser.observe(')) return { result: { value: { url: tab.url, title: tab.title, readyState: 'complete', viewport: [1280, 800, 1], scroll: [0, 0, 1280, 800], cursor: [240, 120], items: [], text: 'hello', observeMs: 3 } } };
          if (expr.includes('document.readyState')) return { result: { value: 'complete' } };
          return { result: { value: true } };
        }
        return {};
      },
      onEvent: event(),
      onDetach: event(),
    },
    webNavigation: { onCreatedNavigationTarget: event() },
    runtime: {
      id: 'ext-id',
      getManifest: () => ({ version: '0.2.0' }),
      getPlatformInfo: async () => ({ os: 'win' }),
      reload: () => {},
      onMessage: event(),
      onInstalled: event(),
      onStartup: event(),
    },
    alarms: { onAlarm: event(), create: async () => {} },
  };
  class DummyWS {
    constructor() { this.readyState = 3; }
    close() {}
  }
  const scope = {
    chrome,
    crypto: webcrypto,
    URL,
    AbortController,
    TextEncoder,
    TextDecoder,
    atob,
    WebSocket: overrides.WebSocket || DummyWS,
    ...(overrides.fetch ? { fetch: overrides.fetch } : {}),
    navigator: 'navigator' in overrides ? overrides.navigator : { userAgent: 'Mozilla/5.0 Chrome/130.0.0.0' },
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
  };
  return { scope, chrome, cdpCalls, setTab: p => Object.assign(tab, p), setWin: p => Object.assign(win, p) };
}

test('attaching keeps a single Nova tab group, reuses it across detaches, and merges duplicates', async () => {
  const tabsList = [
    { id: 11, windowId: 5, url: 'https://example.com/1', title: 'One', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 5, url: 'https://example.com/2', title: 'Two', active: false, status: 'complete', groupId: -1, incognito: false },
    { id: 13, windowId: 5, url: 'https://example.com/3', title: 'User', active: false, status: 'complete', groupId: 99, incognito: false },
  ];
  const groups = new Map([[99, { id: 99, windowId: 5, title: 'Work', color: 'green' }]]);
  let nextGroupId = 1;
  let createdGroups = 0;
  let ungrouped = 0;
  const { scope } = createHarness({
    tabs: {
      query: async (q = {}) => tabsList.filter(t =>
        (q.windowId === undefined || t.windowId === q.windowId)
        && (q.groupId === undefined || t.groupId === q.groupId)),
      get: async id => ({ ...tabsList.find(t => t.id === id) }),
      group: async ({ tabIds, groupId, createProperties }) => {
        const ids = Array.isArray(tabIds) ? tabIds : [tabIds];
        let gid = groupId;
        if (gid === undefined) {
          gid = nextGroupId++;
          createdGroups++;
          groups.set(gid, { id: gid, windowId: createProperties.windowId, title: '', color: 'grey' });
        }
        for (const id of ids) {
          const t = tabsList.find(item => item.id === id);
          if (t) t.groupId = gid;
        }
        for (const [id] of [...groups]) {
          if (!tabsList.some(t => t.groupId === id)) groups.delete(id);
        }
        return gid;
      },
      ungroup: async () => { ungrouped++; },
    },
    tabGroups: {
      query: async (q = {}) => [...groups.values()].filter(g =>
        (q.windowId === undefined || g.windowId === q.windowId)
        && (q.title === undefined || g.title === q.title)),
      update: async (id, props) => {
        const g = groups.get(id);
        if (g) Object.assign(g, props);
        return g;
      },
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs');
  const [t1, t2, t3] = tabs;

  for (let i = 0; i < 2; i++) {
    await scope.__exec('view', { tabTag: t1.tag, viewOpts: { screenshot: false } });
    await scope.__exec('stop', { tabTag: t1.tag });
  }
  await scope.__exec('view', { tabTag: t2.tag, viewOpts: { screenshot: false } });
  await scope.__exec('view', { tabTag: t3.tag, viewOpts: { screenshot: false } });

  assert.equal(createdGroups, 1, 'should create only one Nova tab group');
  assert.equal(ungrouped, 0, 'detaching should not ungroup and trigger group recreation');
  assert.equal(tabsList[0].groupId, 1);
  assert.equal(tabsList[1].groupId, 1);
  assert.equal(tabsList[2].groupId, 99, 'custom user tab group must remain untouched');

  // If a duplicate Nova group already exists in the window, attaching merges it into the primary Nova group
  groups.set(2, { id: 2, windowId: 5, title: 'Nova', color: 'blue' });
  tabsList[1].groupId = 2;
  await scope.__exec('stop', { tabTag: t2.tag });
  await scope.__exec('view', { tabTag: t2.tag, viewOpts: { screenshot: false } });
  assert.equal(tabsList[1].groupId, 1);
  assert.equal([...groups.values()].filter(g => g.title === 'Nova').length, 1);
});

test('open prefers the normal window that already has the Nova tab group', async () => {
  const createdIn = [];
  const { scope } = createHarness({
    windows: {
      getAll: async () => [
        { id: 5, state: 'normal', incognito: false },
        { id: 8, state: 'normal', incognito: false },
      ],
    },
    tabs: {
      create: async props => {
        createdIn.push(props.windowId);
        return { id: 20, windowId: props.windowId, url: props.url || 'about:blank', title: '', active: true, status: 'complete', groupId: -1, incognito: false };
      },
    },
    tabGroups: {
      query: async q => (q?.title === 'Nova' ? [{ id: 3, windowId: 8, title: 'Nova', color: 'blue' }] : []),
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  await scope.__exec('open', { url: 'https://example.com' });
  assert.deepEqual(createdIn, [8]);
});

test('worker executes pointer-driven click + type(focus, clear, submit) + JPEG view in one atomic command', async () => {
  const { scope, cdpCalls } = createHarness();
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  const res = await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'type', id: 1, text: 'nova', clear: true, submit: true },
    ],
    viewOpts: { screenshot: true },
  });

  assert.equal(res.ok, true);
  assert.equal(res.completed, 1);
  assert.equal(res.view.screenshotB64, 'jpegdata');

  // Verify pointer moved -> clicked to focus -> Ctrl+A + Backspace -> insertText -> Enter
  const methods = cdpCalls.map(([m, p]) => m === 'Input.dispatchMouseEvent' ? `${m}:${p.type}` : m === 'Input.dispatchKeyEvent' ? `${m}:${p.type}:${p.key}` : m);
  assert.ok(methods.includes('Input.dispatchMouseEvent:mouseMoved'), 'must move mouse pointer');
  assert.ok(methods.includes('Input.dispatchMouseEvent:mousePressed'), 'type with target must click to focus');
  assert.ok(methods.includes('Input.dispatchMouseEvent:mouseReleased'), 'must release click');
  assert.ok(methods.includes('Input.insertText'), 'must insert text');
  assert.ok(methods.includes('Input.dispatchKeyEvent:keyDown:Enter'), 'submit=true must press Enter');
  assert.ok(cdpCalls.some(([m, p]) => m === 'Page.captureScreenshot' && p.format === 'jpeg'), 'captures fast JPEG');
});

test('worker records DevTools console/network and filters errors cleanly', async () => {
  const { scope, chrome } = createHarness({
    onCdp: async (method) => {
      if (method === 'Network.getResponseBody') return { body: '{"ok":true}', base64Encoded: false };
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  await scope.__exec('debug', { tabTag: tag, kind: 'all' });
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Runtime.consoleAPICalled', { type: 'error', args: [{ type: 'string', value: 'boom' }], timestamp: 1 });
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.requestWillBeSent', { requestId: 'r1', request: { method: 'GET', url: 'https://example.com/api' }, type: 'Fetch', wallTime: 100 });
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.responseReceived', { requestId: 'r1', response: { status: 500, statusText: 'Err', mimeType: 'application/json' } });

  const filtered = await scope.__exec('debug', { tabTag: tag, kind: 'all', level: 'error' });
  assert.equal(filtered.console.total, 1);
  assert.equal(filtered.console.items[0].text, 'boom');
  assert.equal(filtered.network.total, 1);
  assert.equal(filtered.network.items[0].status, 500);

  const body = await scope.__exec('debug', { tabTag: tag, kind: 'network', requestId: 'r1' });
  assert.equal(body.body, '{"ok":true}');
});

test('worker reveals minimized windows before screenshot', async () => {
  const calls = [];
  const { scope, setTab, setWin } = createHarness({
    windows: { update: async (id, p) => { calls.push(['win', id, p]); return { id, ...p }; } },
    tabs: { update: async (id, p) => { calls.push(['tab', id, p]); return { id, ...p }; } },
  });
  setWin({ state: 'minimized' });
  setTab({ active: false });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const view = await scope.__exec('view', { tabTag: tabs[0].tag, viewOpts: { screenshot: true } });
  assert.equal(view.screenshotB64, 'jpegdata');
  assert.equal(JSON.stringify(calls), JSON.stringify([['win', 5, { state: 'normal' }], ['tab', 11, { active: true }]]));
});

test('worker dismiss clicks safe blank outsidePoint and hides cursor cleanly on cursor_hide & screenshots', async () => {
  let overlayOpen = true;
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.overlayState()')) {
        const res = overlayOpen ? { open: true, kind: 'popover', outsidePoint: [420, 90] } : { open: false };
        return { result: { value: res } };
      }
      if (method === 'Input.dispatchMouseEvent' && params?.type === 'mouseReleased' && params.x === 420 && params.y === 90) {
        overlayOpen = false;
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  const res = await scope.__exec('act', { tabTag: tag, steps: [{ op: 'dismiss' }], viewOpts: { screenshot: true } });
  assert.equal(res.ok, true);
  assert.equal(res.completed, 1);
  assert.equal(overlayOpen, false, 'dismiss must close overlay by clicking outsidePoint');
  assert.ok(cdpCalls.some(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mousePressed' && p.x === 420 && p.y === 90));
  assert.ok(cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('"showCursor":true')), 'cursor is shown via folded observe(showCursor:true) without extra RTT');
  assert.ok(!cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('setShotHidden?.(true)')), 'cursor never blinks off during screenshots');

  await scope.__exec('cursor_hide', { tabTag: tag });
  assert.ok(cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('cursor?.dismiss?.(false)')));
});

test('worker scroll targets SPA primary scroll container and verifies/falls back scroll delta', async () => {
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      const expr = String(params?.expression || '');
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.scrollTarget(')) {
        return { result: { value: { x: 897, y: 408, top: 0, left: 0, maxY: 1850 } } };
      }
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.verifyOrFallbackScroll(')) {
        return { result: { value: { beforeTop: 0, afterTop: 600, beforeLeft: 0, afterLeft: 0, maxY: 1850 } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const res = await scope.__exec('act', {
    tabTag: tabs[0].tag,
    steps: [{ op: 'scroll', dy: 600 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(res.ok, true);
  assert.equal(res.actions[0], 'scrolled y: 0 -> 600/1850');
  assert.ok(cdpCalls.some(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mouseWheel' && p.x === 897 && p.y === 408 && p.deltaY === 600));
});

test('worker promotes iframe overlay & scrollInfo and routes dismiss/scroll into child iframe', async () => {
  let iframeOverlayOpen = true;
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.getFrameTree') {
        return { frameTree: { frame: { id: 'main-frame' }, childFrames: [{ frame: { id: 'child-frame' } }] } };
      }
      if (method === 'Page.createIsolatedWorld') {
        return { executionContextId: params.frameId === 'child-frame' ? 9 : 7 };
      }
      if (method === 'DOM.getFrameOwner') return { backendNodeId: 55 };
      if (method === 'DOM.resolveNode') return { object: { objectId: 'iframe-obj' } };
      if (method === 'Runtime.callFunctionOn') return { result: { value: [200, 100, 1, 1] } };
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const isChild = params?.contextId === 9;
        if (expr.includes('__novaBrowser.observe(')) {
          if (!isChild) {
            return { result: { value: { url: 'https://example.com', title: 'Host', readyState: 'complete', viewport: [1280, 800, 1], scroll: [0, 0, 1280, 800], scrollInfo: { y: 0, maxY: 0, viewH: 800, totalH: 800, moreBelow: 0 }, hasIframes: true, items: [], text: '' } } };
          }
          return { result: { value: { url: 'https://app.example.com', title: 'App', readyState: 'complete', viewport: [900, 600, 1], scroll: [0, 0, 900, 1800], scrollInfo: { y: 0, maxY: 1200, viewH: 600, totalH: 1800, moreBelow: 1200, containerId: 2 }, overlay: { kind: 'popover', rect: [100, 80, 300, 200], hasConfirm: false, outsidePoint: [50, 40] }, items: [{ id: 1, role: 'checkbox', name: 'US', x: 150, y: 120, rect: [140, 110, 20, 20], inView: true, inOverlay: true }], text: 'inside' } } };
        }
        if (expr.includes('__novaBrowser.overlayState()')) {
          if (!isChild) return { result: { value: { open: false } } };
          return { result: { value: iframeOverlayOpen ? { open: true, outsidePoint: [50, 40] } : { open: false } } };
        }
        if (expr.includes('__novaBrowser.scrollTarget(') && isChild) {
          return { result: { value: { x: 400, y: 300, top: 0, left: 0, maxY: 1200 } } };
        }
        if (expr.includes('__novaBrowser.verifyOrFallbackScroll(') && isChild) {
          return { result: { value: { beforeTop: 0, afterTop: 500, beforeLeft: 0, afterLeft: 0, maxY: 1200 } } };
        }
      }
      if (method === 'Input.dispatchMouseEvent' && params?.type === 'mouseReleased' && params.x === 250 && params.y === 140) {
        iframeOverlayOpen = false;
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  const view = await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });
  assert.equal(JSON.stringify(view.overlay.outsidePoint), JSON.stringify([250, 140]), 'iframe overlay outsidePoint transformed to top-level');
  assert.equal(view.scrollInfo.moreBelow, 1200, 'iframe scrollInfo promoted when top frame does not scroll');

  const act = await scope.__exec('act', { tabTag: tag, steps: [{ op: 'dismiss' }, { op: 'scroll', dy: 500 }], viewOpts: { screenshot: false } });
  assert.equal(act.ok, true);
  assert.equal(iframeOverlayOpen, false, 'dismiss clicked top-level transformed point (250,140) to close iframe overlay');
  assert.equal(act.actions[1], 'scrolled y: 0 -> 500/1200', 'scroll routed into child iframe');
  assert.ok(cdpCalls.some(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mouseWheel' && p.x === 600 && p.y === 400 && p.deltaY === 500));
});

test('worker probes /health via fetch and only opens WebSocket to live Nova ports without duplicate probes', async () => {
  const probed = [];
  const wsUrls = [];
  class RecordingWS {
    constructor(url) {
      wsUrls.push(url);
      this.readyState = 1;
    }
    close() {}
  }
  const { scope } = createHarness({
    WebSocket: RecordingWS,
    fetch: async (url) => {
      probed.push(url);
      if (url === 'http://127.0.0.1:47653/health') {
        return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.5' }) };
      }
      if (url === 'http://127.0.0.1:47654/health') {
        return { ok: true, json: async () => ({ ok: true, app: 'other-service' }) };
      }
      throw new TypeError('Failed to fetch');
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__discover = discover;', scope);
  // Trigger a second concurrent discover while probes are in flight.
  scope.__discover();
  await new Promise(resolve => globalThis.setTimeout(resolve, 30));

  assert.equal(probed.length, 10, 'each port in 47653-47662 probed once while in flight');
  assert.equal(wsUrls.length, 1, 'only the live Nova port opens a WebSocket');
  assert.ok(wsUrls[0].startsWith('ws://127.0.0.1:47653/ws?clientId='));
});

test('worker tabs omits incognito filter when null/undefined and filters strictly on boolean', async () => {
  const allTabs = [
    { id: 11, windowId: 5, url: 'https://a.test', title: 'Normal', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 6, url: 'https://b.test', title: 'Secret', active: true, status: 'complete', groupId: -1, incognito: true },
  ];
  const { scope } = createHarness({
    tabs: {
      query: async () => allTabs,
      get: async id => ({ ...allTabs.find(t => t.id === id) }),
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);

  const anyNull = await scope.__exec('tabs', { incognito: null });
  assert.equal(anyNull.tabs.length, 2, 'incognito: null returns both normal and incognito tabs');
  const onlyIncog = await scope.__exec('tabs', { incognito: true });
  assert.deepEqual(onlyIncog.tabs.map(t => t.title), ['Secret']);
  const onlyNormal = await scope.__exec('tabs', { incognito: false });
  assert.deepEqual(onlyNormal.tabs.map(t => t.title), ['Normal']);
});

test('worker type invokes selectOption when target element is a <select>', async () => {
  const selectCalls = [];
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.resolve(')) {
          return { result: { value: { x: 240, y: 120, rect: [200, 100, 80, 40], tag: 'select', name: 'Country', editable: false, opts: [{ v: 'us', t: 'United States' }] } } };
        }
        if (expr.includes('__novaBrowser.selectOption(')) {
          selectCalls.push(expr);
          return { result: { value: { ok: true, selected: 'United States', value: 'us' } } };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});

  const act = await scope.__exec('act', {
    tabTag: tabs[0].tag,
    steps: [{ op: 'type', id: 4, text: 'United States' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(act.ok, true);
  assert.equal(selectCalls.length, 1);
  assert.ok(selectCalls[0].includes('selectOption(4,"United States")'));
  assert.equal(act.actions[0], 'selected "United States" in [4]');
  assert.equal(cdpCalls.some(([m]) => m === 'Input.insertText'), false, 'must not insertText into <select>');
});

test('worker inventory skips storage write when unchanged and doAct skips mid-batch inventory without tab mutations', async () => {
  let sessionSetCount = 0;
  let tabQueryCount = 0;
  const tab = { id: 11, windowId: 5, url: 'https://example.com', title: 'Example', active: true, status: 'complete', groupId: -1, incognito: false };
  const { scope } = createHarness({
    tabs: {
      query: async () => { tabQueryCount += 1; return [tab]; },
    },
  });
  scope.chrome.storage.session.set = async () => { sessionSetCount += 1; };
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);

  const first = await scope.__exec('tabs', {});
  assert.equal(sessionSetCount, 1, 'first discovery persists tab inventory once');
  await scope.__exec('tabs', {});
  assert.equal(sessionSetCount, 1, 'unchanged inventory does not rewrite storage.session');

  const queriesBeforeAct = tabQueryCount;
  const act = await scope.__exec('act', {
    tabTag: first.tabs[0].tag,
    steps: [{ op: 'click', id: 1 }, { op: 'press', key: 'Tab' }, { op: 'press', key: 'Enter' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(act.ok, true);
  assert.equal(tabQueryCount, queriesBeforeAct + 2, 'mid-batch skips inventory() when no tab events fired (only before + after)');

  const queriesBeforeMut = tabQueryCount;
  scope.chrome.webNavigation.onCreatedNavigationTarget.emit({ tabId: 99, sourceTabId: 11 });
  await scope.__exec('act', {
    tabTag: first.tabs[0].tag,
    steps: [{ op: 'click', id: 1 }, { op: 'press', key: 'Tab' }],
    viewOpts: { screenshot: false },
  });
  assert.ok(tabQueryCount >= queriesBeforeMut + 2, 'tab mutation triggers mid-batch inventory recheck cleanly');
});

test('worker iframeTransform clips out-of-bounds iframe items cleanly', async () => {
  const { scope } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.getFrameTree') {
        return { frameTree: { frame: { id: 'main-frame' }, childFrames: [{ frame: { id: 'child-frame' } }] } };
      }
      if (method === 'Page.createIsolatedWorld') {
        return { executionContextId: params.frameId === 'child-frame' ? 9 : 7 };
      }
      if (method === 'DOM.getFrameOwner') return { backendNodeId: 55 };
      if (method === 'DOM.resolveNode') return { object: { objectId: 'iframe-obj' } };
      if (method === 'Runtime.callFunctionOn') return { result: { value: [200, 100, 1, 1, 300, 200] } };
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const isChild = params?.contextId === 9;
        if (expr.includes('__novaBrowser.observe(')) {
          if (!isChild) {
            return { result: { value: { url: 'https://example.com', title: 'Host', readyState: 'complete', viewport: [1280, 800, 1], scroll: [0, 0, 1280, 800], hasIframes: true, items: [], text: '' } } };
          }
          return {
            result: {
              value: {
                url: 'https://child.example.com',
                title: 'Child',
                readyState: 'complete',
                viewport: [300, 200, 1],
                scroll: [0, 0, 600, 200],
                items: [
                  { id: 1, role: 'button', name: 'VisibleBtn', x: 50, y: 50, rect: [30, 35, 40, 30], inView: true },
                  { id: 2, role: 'button', name: 'ClippedBtn', x: 350, y: 50, rect: [330, 35, 40, 30], inView: true },
                ],
                text: 'child',
              },
            },
          };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});

  const view = await scope.__exec('view', { tabTag: tabs[0].tag, viewOpts: { screenshot: false } });
  assert.deepEqual(Array.from(view.items, i => i.name), ['VisibleBtn'], 'clipped out-of-bounds iframe item must be omitted');
  assert.equal(view.items[0].x, 250);
  assert.equal(view.items[0].y, 150);
});

test('worker tracks native JS dialogs, reports immediately on view, and handles op=dialog', async () => {
  let handled = null;
  const { scope, chrome } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.handleJavaScriptDialog') {
        handled = params;
        chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.javascriptDialogClosed', { result: true });
        return {};
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;
  await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });

  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.javascriptDialogOpening', {
    type: 'prompt', message: 'Enter name', defaultPrompt: 'Nova', url: 'https://example.com',
  });

  const blockedView = await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: true } });
  assert.equal(blockedView.dialog.type, 'prompt');
  assert.equal(blockedView.dialog.message, 'Enter name');

  const blockedAct = await scope.__exec('act', { tabTag: tag, steps: [{ op: 'click', id: 1 }], viewOpts: { screenshot: false } });
  assert.equal(blockedAct.ok, false);
  assert.match(blockedAct.error, /op="dialog"/);

  const okAct = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'dialog', accept: true, promptText: 'Alice' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(okAct.ok, true);
  assert.equal(JSON.stringify(handled), JSON.stringify({ accept: true, promptText: 'Alice' }));
  assert.equal(okAct.dialog, null);
});

test('worker rolls back half-initialized attach and wakes waitForLoad immediately on detach', async () => {
  let failFrameTree = true;
  let detachCount = 0;
  const { scope, chrome } = createHarness({
    onCdp: async (method) => {
      if (method === 'Page.getFrameTree' && failFrameTree) throw Error('frame tree unavailable');
      return undefined;
    },
  });
  chrome.debugger.detach = async () => { detachCount++; };
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__waitForLoad = waitForLoad; globalThis.__getState = getState;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  await assert.rejects(() => scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } }), /frame tree unavailable/);
  assert.equal(detachCount, 1, 'failed attach init must detach debugger instead of leaving zombie state');

  failFrameTree = false;
  await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });

  const st = scope.__getState(11);
  st.loading = true;
  const t0 = Date.now();
  const waitP = scope.__waitForLoad(11, 3500);
  setTimeout(() => chrome.debugger.onDetach.emit({ tabId: 11 }), 25);
  await waitP;
  assert.ok(Date.now() - t0 < 500, 'onDetach must wake waitForLoad immediately without 3.5s spin');
});

test('worker ensureWorld probes runtimeHash before sending runtime and drag uses single in-page glideDrag', async () => {
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr === 'globalThis.__novaBrowser?.h === "hash-v9"') return { result: { value: true } };
        if (expr.includes('__novaBrowser.isHtml5Draggable(')) return { result: { value: false } };
        if (expr.includes('__novaBrowser.verifyTyped(')) return { result: { value: { ok: true, focused: true, matched: true } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\npageRuntime = "/*HUGE_RUNTIME_SOURCE*/"; pageRuntimeHash = "hash-v9"; globalThis.__exec = executeCommand; globalThis.__parseKeySpec = parseKeySpec;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });
  assert.equal(
    cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('HUGE_RUNTIME_SOURCE')),
    false,
    'when runtimeHash probe returns true, full 62KB runtime must NOT be re-evaluated',
  );

  cdpCalls.length = 0;
  const dragRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'drag', x1: 10, y1: 20, x2: 200, y2: 220, durationMs: 240 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(dragRes.ok, true);
  const dragCursorEvals = cdpCalls.filter(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('cursor.drag(\'move\''));
  assert.equal(dragCursorEvals.length, 0, 'drag must not send per-segment cursor.drag(move) Runtime.evaluate calls');
  assert.ok(cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('cursor.glideDrag(')));

  // Verify extended key_spec parity
  assert.equal(scope.__parseKeySpec('/').code, 'Slash');
  assert.equal(scope.__parseKeySpec('Ctrl++').code, 'Equal');
  assert.equal(scope.__parseKeySpec('Ctrl+Z').command, 'undo');
  assert.equal(scope.__parseKeySpec('Cmd+Shift+Z').command, 'redo');
});

test('worker type fails cleanly when verifyTyped reports lost focus or unchanged value', async () => {
  const { scope } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.verifyTyped(')) {
        return { result: { value: { ok: false, focused: false, matched: false, reason: '焦点被页面转移' } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});

  const res = await scope.__exec('act', {
    tabTag: tabs[0].tag,
    steps: [{ op: 'type', id: 1, text: 'hello' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(res.ok, false);
  assert.match(res.error, /焦点被页面转移/);
});

test('worker blocks Enter on missing readback, truncated value and lost focus, including separate press', async () => {
  const good = { ok: true, focused: true, matched: true };
  const bad = { ...good, softWarn: true, matched: false };
  const source = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  for (const { submit, checks, focus = true, ok = false, completed = 0 } of [
    { submit: true, checks: [null] },
    { submit: true, checks: [{ ...good, focused: false }] },
    { submit: true, checks: [bad] },
    { submit: true, checks: [], focus: false },
    { submit: false, checks: [bad], completed: 1 },
    { submit: false, checks: [good, { ...good, focused: false }], completed: 1 },
    { submit: false, checks: [good, good], completed: 2, ok: true },
  ]) {
    const { scope, cdpCalls } = createHarness({
      onCdp: async (method, params) => {
        if (method !== 'Runtime.evaluate') return;
        const expr = String(params.expression || '');
        if (expr.includes('__novaBrowser.waitEditableFocus(')) return { result: { value: { focused: focus, currentValue: '' } } };
        if (expr.includes('__novaBrowser.verifyTyped(')) return { result: { value: checks.shift() } };
      },
    });
    runInNewContext(source + '\nglobalThis.__exec = executeCommand;', scope);
    const { tabs } = await scope.__exec('tabs', {});
    const steps = [{ op: 'type', id: 1, text: 'draft-content', submit }];
    if (!submit) steps.push({ op: 'press', key: 'Enter' });
    const res = await scope.__exec('act', { tabTag: tabs[0].tag, steps, viewOpts: { screenshot: false } });
    assert.equal(res.ok, ok, res.error);
    assert.equal(res.completed, completed);
    assert.equal(checks.length, 0);
    assert.equal(cdpCalls.some(([m, p]) => m === 'Input.dispatchKeyEvent' && p.key === 'Enter'), ok);
    assert.equal(cdpCalls.filter(([m]) => m === 'Input.insertText').length, Number(focus));
    assert.equal(cdpCalls.some(([m, p]) => m === 'Runtime.evaluate' && p.expression?.includes('__novaBrowser.fallbackSetInputValue')), false);
    if (focus) assert.equal(res.actionReceipts[0].inputVerification, ok ? 'matched' : 'unconfirmed');
    assert.doesNotMatch(JSON.stringify([res.actions, res.actionReceipts]), /draft-content/);
  }
});

test('worker stops idle port reconnect polling once connected and bypasses cmdQueue for read-only ops', async () => {
  const sent = [];
  let wsInstance = null;
  class LiveWS {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      wsInstance = this;
      setTimeout(() => this.onopen?.(), 5);
    }
    send(data) { sent.push(JSON.parse(data)); }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  LiveWS.OPEN = 1;
  let releaseWait;
  const { scope } = createHarness({
    WebSocket: LiveWS,
    fetch: async (url) => {
      if (url === 'http://127.0.0.1:47653/health') {
        return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.11' }) };
      }
      throw new TypeError('refused');
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.observe(')) {
        await new Promise(r => { releaseWait = r; });
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__reconnects = reconnects;', scope);
  await new Promise(r => globalThis.setTimeout(r, 40));
  assert.ok(wsInstance, 'connected to live port');
  assert.equal(scope.__reconnects.size, 0, 'idle port reconnect timers must be cleared once one Nova WS is open');

  const tabsReplyOrder = [];
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'cmd', id: 'slow-1', op: 'view', args: { tabTag: 'missing' } }) });
  // Trigger status while a slow op could be queued: status must reply immediately
  const beforeLen = sent.length;
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'cmd', id: 'ro-1', op: 'status', args: {} }) });
  const roReply = sent.slice(beforeLen).find(m => m.id === 'ro-1');
  assert.equal(roReply?.result?.version, '0.2.0');
  if (releaseWait) releaseWait();
  tabsReplyOrder.push(roReply?.id);
  assert.deepEqual(tabsReplyOrder, ['ro-1']);
});

test('worker passes beforeVal into verifyTyped and page_runtime rejects unchanged stale controlled input', async () => {
  const verifyExprs = [];
  const { scope } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.resolve(')) {
          return { result: { value: { x: 40, y: 20, tag: 'input', inputType: 'text', currentValue: 'locked-old' } } };
        }
        if (expr.includes('__novaBrowser.verifyTyped(')) {
          verifyExprs.push(expr);
          return { result: { value: { ok: false, focused: true, matched: false, reason: '输入值未变化（仍为旧值 "locked-old"）' } } };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});

  const res = await scope.__exec('act', {
    tabTag: tabs[0].tag,
    steps: [{ op: 'type', id: 1, text: 'new-value' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(res.ok, false);
  assert.match(res.error, /输入值未变化/);
  assert.equal(verifyExprs.length, 1);
  assert.ok(verifyExprs[0].includes('"locked-old"'), `verifyTyped must receive beforeVal: ${verifyExprs[0]}`);

  // Also test the actual page_runtime.js verifyTyped logic directly in a minimal DOM sandbox.
  const rtSrc = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const fakeInput = {
    nodeType: 1,
    tagName: 'INPUT',
    type: 'text',
    isConnected: true,
    isContentEditable: false,
    disabled: false,
    readOnly: false,
    value: 'locked-old',
    contains(other) { return other === fakeInput; },
  };
  const rtScope = {
    window: {},
    document: { activeElement: fakeInput, readyState: 'complete', hidden: false, documentElement: null },
    location: { href: 'https://example.test/' },
    innerWidth: 1280,
    innerHeight: 720,
    scrollX: 0,
    scrollY: 0,
    performance: { now: () => 0 },
    setTimeout,
    clearTimeout,
    WeakRef: globalThis.WeakRef,
    WeakMap: globalThis.WeakMap,
    Map: globalThis.Map,
    Set: globalThis.Set,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    JSON,
    Promise,
    Error,
    RegExp,
  };
  rtScope.window = rtScope;
  rtScope.top = rtScope;
  rtScope.globalThis = rtScope;
  runInNewContext(rtSrc, rtScope);

  const stale = rtScope.__novaBrowser.verifyTyped(null, 'new-value', true, 'locked-old');
  assert.equal(stale.ok, false, 'unchanged non-empty beforeVal must fail verifyTyped');
  assert.match(stale.reason, /输入值未变化/);

  const sameIntent = rtScope.__novaBrowser.verifyTyped(null, 'locked-old', true, 'locked-old');
  assert.equal(sameIntent.ok, true, 're-typing the exact same value must still pass');

  fakeInput.value = '138-0013-8000';
  const formatted = rtScope.__novaBrowser.verifyTyped(null, '13800138000', true, '139-0000-0000');
  assert.equal(formatted.ok, true, 'formatted/masked value that actually changed from beforeVal must pass');
});

test('worker preserves chained second dialog via dialogSeq and aborts in-flight evaluate immediately on dialog opening', async () => {
  let rejectEvalHang;
  const { scope, chrome } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.handleJavaScriptDialog') {
        // Simulate a chained second dialog opening synchronously while handling the first dialog!
        chrome.debugger.onEvent.emit(
          { tabId: 11 },
          'Page.javascriptDialogOpening',
          { type: 'confirm', message: 'Second chained dialog', defaultPrompt: '', url: 'https://example.com' },
        );
        return {};
      }
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('HANG_ME')) {
        return new Promise((_res, rej) => { rejectEvalHang = rej; });
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__getState = getState; globalThis.__cdp = cdp;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;
  await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });

  // Open first dialog (seq=1)
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.javascriptDialogOpening', {
    type: 'alert', message: 'First dialog', defaultPrompt: '', url: 'https://example.com',
  });
  assert.equal(scope.__getState(11).dialog?.seq, 1);

  // Handle first dialog -> second dialog fires mid-flight -> must NOT wipe second dialog!
  const actRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'dialog', accept: true }],
    viewOpts: { screenshot: false },
  });
  assert.equal(actRes.ok, true);
  assert.equal(actRes.dialog?.seq, 2, 'chained second dialog must survive handling of seq=1');
  assert.equal(actRes.dialog?.message, 'Second chained dialog');

  // Clear dialog, then verify an in-flight abortOnDialog CDP call aborts immediately when a dialog opens!
  scope.__getState(11).dialog = null;
  const t0 = Date.now();
  const evalP = scope.__cdp(11, 'Runtime.evaluate', { expression: 'HANG_ME' }, null, 12000, { abortOnDialog: true });
  setTimeout(() => {
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.javascriptDialogOpening', {
      type: 'alert', message: 'Sudden popup', defaultPrompt: '', url: 'https://example.com',
    });
  }, 25);
  await assert.rejects(() => evalP, err => err?.code === '__NOVA_DIALOG_INTERRUPTED__');
  assert.ok(Date.now() - t0 < 500, 'dialog opening must immediately wake/abort in-flight CDP call');
  if (rejectEvalHang) rejectEvalHang(new Error('cleanup'));
});

test('worker ensures background tab visibility BEFORE observe and cancels in-flight wait_until on WS cancel frame', async () => {
  const order = [];
  const { scope, setTab } = createHarness({
    tabs: {
      update: async (_id, props) => {
        if (props.active) order.push('activate');
        setTab(props);
        return { id: 11, windowId: 5, active: true, url: 'https://example.com', title: 'Ex', status: 'complete' };
      },
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.observe(')) {
        order.push('observe');
      }
      if (method === 'Page.captureScreenshot') {
        order.push('shot');
      }
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.checkExpect(')) {
        return { result: { value: { ok: false, detail: 'still loading' } } };
      }
      return undefined;
    },
  });
  setTab({ active: false });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__makeCancelToken = makeCancelToken; globalThis.__triggerCancel = triggerCancel;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  await scope.__exec('view', { tabTag: tabs[0].tag, viewOpts: { screenshot: true } });

  assert.equal(order[0], 'activate', `ensureVisibleForShot must activate BEFORE observe/shot, got: ${order.join(',')}`);
  assert.ok(order.includes('observe') && order.includes('shot'));

  // Cancel token must immediately abort wait_until (< 400ms) instead of running full 15s timeout!
  const token = scope.__makeCancelToken('cmd-cancel-1');
  const t0 = Date.now();
  setTimeout(() => scope.__triggerCancel('cmd-cancel-1'), 40);
  const res = await scope.__exec('act', {
    tabTag: tabs[0].tag,
    steps: [{ op: 'wait_until', text: 'NeverAppears', timeoutMs: 15000 }],
    viewOpts: { screenshot: false },
  }, token);
  assert.equal(res.ok, false);
  assert.match(res.error, /取消/);
  assert.ok(Date.now() - t0 < 500, `cancel must abort wait_until promptly (took ${Date.now() - t0}ms)`);
});

test('worker recursively auto-attaches 3-level nested OOPIFs, hot-upgrades runtimeHash on hello, and packs binary WS frames', async () => {
  const sentFrames = [];
  let wsInstance = null;
  class BinWS {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      wsInstance = this;
      setTimeout(() => this.onopen?.(), 5);
    }
    send(data) { sentFrames.push(data); }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  BinWS.OPEN = 1;
  const attachTargets = [];
  const { scope, chrome, cdpCalls } = createHarness({
    WebSocket: BinWS,
    fetch: async (url) => {
      if (url === 'http://127.0.0.1:47653/health') {
        return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.12' }) };
      }
      throw new TypeError('refused');
    },
    onCdp: async (method, params) => {
      if (method === 'Page.addScriptToEvaluateOnNewDocument') {
        return { identifier: 'doc-script-' + attachTargets.length };
      }
      return undefined;
    },
  });
  const origSend = chrome.debugger.sendCommand;
  chrome.debugger.sendCommand = async (target, method, params) => {
    if (method === 'Target.setAutoAttach') {
      attachTargets.push(target.sessionId || 'root');
    }
    return origSend(target, method, params);
  };
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__packBinaryReply = packBinaryReply; globalThis.__getState = getState;', scope);
  await new Promise(r => globalThis.setTimeout(r, 40));

  const { tabs } = await scope.__exec('tabs', {});
  await scope.__exec('view', { tabTag: tabs[0].tag, viewOpts: { screenshot: false } });

  // Simulate level-2 OOPIF attach -> must trigger Target.setAutoAttach on child-1, then level-3 grandchild attach -> Target.setAutoAttach on child-2!
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Target.attachedToTarget', {
    sessionId: 'child-1', targetInfo: { type: 'iframe', targetId: 't-child-1' },
  });
  chrome.debugger.onEvent.emit({ tabId: 11, sessionId: 'child-1' }, 'Target.attachedToTarget', {
    sessionId: 'child-2', targetInfo: { type: 'iframe', targetId: 't-child-2' },
  });
  await new Promise(r => globalThis.setTimeout(r, 25));
  assert.ok(attachTargets.includes('child-1'), `expected recursive autoAttach on child-1: ${attachTargets}`);
  assert.ok(attachTargets.includes('child-2'), `expected 3-level recursive autoAttach on child-2: ${attachTargets}`);

  // Hot-upgrade runtime via WS hello -> must re-register Page.addScriptToEvaluateOnNewDocument on already-attached tab!
  cdpCalls.length = 0;
  await wsInstance.onmessage({
    data: JSON.stringify({
      type: 'hello',
      runtime: '/*NEW_RUNTIME_V9*/',
      runtimeHash: 'fresh-hash-999',
      binaryFrames: true,
    }),
  });
  await new Promise(r => globalThis.setTimeout(r, 25));
  assert.ok(
    cdpCalls.some(([m, p]) => m === 'Page.addScriptToEvaluateOnNewDocument' && String(p?.source || '').includes('NEW_RUNTIME_V9')),
    'hello with new runtimeHash must re-register OnNewDocument on attached tabs',
  );

  // Verify binary WS reply packing format: [4B BE metaLen][UTF-8 JSON without screenshotB64][raw bytes]
  const packed = scope.__packBinaryReply({
    id: 'req-bin',
    result: { url: 'https://a.test', screenshotB64: Buffer.from([0xff, 0xd8, 0xff, 0xd9]).toString('base64') },
  });
  assert.ok(ArrayBuffer.isView(packed) && packed.constructor.name === 'Uint8Array', 'packBinaryReply must return Uint8Array');
  const view = new DataView(packed.buffer, packed.byteOffset, packed.byteLength);
  const metaLen = view.getUint32(0, false);
  const meta = JSON.parse(new TextDecoder().decode(packed.slice(4, 4 + metaLen)));
  const jpg = packed.slice(4 + metaLen);
  assert.equal(meta.id, 'req-bin');
  assert.equal(meta.result.screenshotB64, null, 'screenshotB64 must be cleared in JSON metadata');
  assert.deepEqual([...jpg], [0xff, 0xd8, 0xff, 0xd9], 'raw JPEG bytes must follow JSON metadata');
});

test('worker fulfills intercepted fileChooser, supports screenshotAuto Text-First, expect/collect_list, and frameId eval', async () => {
  const uploadedPayloads = [];
  let shotCount = 0;
  const { scope, chrome } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.captureScreenshot') {
        shotCount++;
        return { data: 'jpegdata' };
      }
      if (method === 'DOM.setFileInputFiles') {
        uploadedPayloads.push(params);
        return {};
      }
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          return {
            result: {
              value: {
                url: 'https://app.test/form',
                title: 'Form',
                readyState: 'complete',
                viewport: [1280, 800, 1],
                scroll: [0, 0, 1280, 800],
                items: [
                  { id: 1, role: 'button', name: 'Upload', x: 100, y: 100, rect: [80, 80, 40, 40] },
                  { id: 2, role: 'input', name: 'Title', x: 100, y: 160, rect: [80, 140, 120, 32] },
                  { id: 3, role: 'button', name: 'Submit', x: 100, y: 220, rect: [80, 200, 80, 32] },
                ],
                text: 'Form',
                observeMs: 2,
              },
            },
          };
        }
        if (expr.includes('__novaBrowser.checkExpect(')) return { result: { value: { ok: true, detail: 'ok' } } };
        if (expr.includes('__novaBrowser.collectList(')) return { result: { value: { totalCollected: 3, scrolls: 1, reachedEnd: true, items: ['A', 'B', 'C'] } } };
        if (expr.includes('__novaBrowser.evalCode(')) return { result: { value: { ok: true, value: 'in-subframe' } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__getState = getState;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // screenshotAuto with hasPrevShot=true on same URL & no canvas/overlay skips screenshot!
  shotCount = 0;
  const vAuto = await scope.__exec('view', {
    tabTag: tag,
    viewOpts: { screenshot: true, screenshotAuto: true, hasPrevShot: true, prevUrl: 'https://app.test/form', prevOverlay: false },
  });
  assert.equal(shotCount, 0, 'screenshotAuto must skip screenshot on clean same-URL follow-up');
  assert.equal(vAuto.screenshotB64, null);

  // Intercepted fileChooserOpened -> op=upload uses backendNodeId directly!
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.fileChooserOpened', {
    mode: 'selectSingle', backendNodeId: 777, frameId: 'main-frame',
  });
  const actRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'upload', files: ['/tmp/doc.pdf'] },
      { op: 'expect', text: 'Form' },
      { op: 'collect_list', maxItems: 50 },
    ],
    viewOpts: { screenshot: false },
  });
  assert.equal(actRes.ok, true);
  assert.equal(uploadedPayloads[0]?.backendNodeId, 777);
  assert.equal(actRes.verified, true);
  assert.equal(actRes.collected?.totalCollected, 3);
  assert.equal(scope.__getState(11).fileChooser, null);

  // eval with frameId routes to registered subframe
  scope.__getState(11).allFrames.set('sub-frame-1', { frameId: 'sub-frame-1', sessionId: null, chain: [] });
  const evalRes = await scope.__exec('eval', { tabTag: tag, code: '1+1', frameId: 'sub-frame-1' });
  assert.equal(evalRes.ok, true);
  assert.equal(evalRes.value, 'in-subframe');
});

test('page_runtime v9 exposes dynamic hash stamp, protects rich editors on clear, and checks expect/authGate/drift', async () => {
  const rawRt = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const stamped = rawRt.replaceAll('__NOVA_RUNTIME_HASH__', 'test-hash-42');

  let richContent = 'keep-prosemirror-nodes';
  const richEl = {
    nodeType: 1,
    tagName: 'DIV',
    isConnected: true,
    isContentEditable: true,
    closest(sel) { return sel.includes('.ProseMirror') ? richEl : null; },
    get textContent() { return richContent; },
    set textContent(v) { richContent = v; },
    get innerText() { return richContent; },
    contains(other) { return other === richEl; },
  };
  let selectSetterCalled = false;
  class FakeHTMLSelectElement {}
  Object.defineProperty(FakeHTMLSelectElement.prototype, 'value', {
    get() { return this._val; },
    set(v) { selectSetterCalled = true; this._val = v; },
    configurable: true,
  });
  const selEl = Object.assign(new FakeHTMLSelectElement(), {
    nodeType: 1,
    tagName: 'SELECT',
    isConnected: true,
    disabled: false,
    _val: 'bj',
    options: [
      { value: 'bj', text: '北京', label: '北京', disabled: false },
      { value: 'sh', text: '上海', label: '上海', disabled: false },
    ],
    events: [],
    dispatchEvent(e) { this.events.push(e.type); },
    focus() {},
    closest() { return null; },
  });

  const rtScope = {
    window: {},
    document: {
      activeElement: richEl,
      readyState: 'complete',
      hidden: false,
      title: 'Sign in - Portal',
      body: { innerText: 'Welcome back, Ready to go' },
      documentElement: null,
      querySelector(sel) {
        if (sel === '#ok') return { nodeType: 1, getBoundingClientRect: () => ({ width: 20, height: 20 }), innerText: 'Ready', value: '42' };
        return null;
      },
      querySelectorAll(sel) {
        if (sel === '#ok') return [{ nodeType: 1, getBoundingClientRect: () => ({ width: 20, height: 20, left: 0, top: 0, right: 20, bottom: 20 }), innerText: 'Ready', value: '42' }];
        if (sel.includes('type="password"')) return [{ getBoundingClientRect: () => ({ width: 200, height: 32 }) }];
        return [];
      },
      createTreeWalker: () => ({ nextNode: () => null }),
    },
    location: { href: 'https://portal.example.test/login' },
    HTMLSelectElement: FakeHTMLSelectElement,
    NodeFilter: { SHOW_ELEMENT: 1 },
    getComputedStyle: () => ({ display: 'block', visibility: 'visible', opacity: '1' }),
    Event: class { constructor(type) { this.type = type; } },
    innerWidth: 1280,
    innerHeight: 720,
    scrollX: 0,
    scrollY: 0,
    performance: { now: () => 0 },
    setTimeout,
    clearTimeout,
    WeakRef: globalThis.WeakRef,
    WeakMap: globalThis.WeakMap,
    Map: globalThis.Map,
    Set: globalThis.Set,
    Math, Number, String, Boolean, Array, Object, JSON, Promise, Error, RegExp,
  };
  rtScope.window = rtScope;
  rtScope.top = rtScope;
  rtScope.globalThis = rtScope;
  runInNewContext(stamped, rtScope);

  assert.equal(rtScope.__novaBrowser.v, 10);
  assert.equal(rtScope.__novaBrowser.h, 'test-hash-42');

  // Rich editor protection: ensureCleared must NOT wipe .ProseMirror textContent!
  rtScope.__novaBrowser.ensureCleared();
  assert.equal(richContent, 'keep-prosemirror-nodes', 'ensureCleared must never clobber ProseMirror DOM nodes');

  // checkExpect validates selector + text + urlContains + goneText
  const expOk = rtScope.__novaBrowser.checkExpect({ selector: '#ok', text: 'Ready', goneText: 'Error', urlContains: '/login' });
  assert.equal(expOk.ok, true, JSON.stringify(expOk));
  const expFail = rtScope.__novaBrowser.checkExpect({ text: 'NonExistent' });
  assert.equal(expFail.ok, false);

  // React <select> native prototype setter
  rtScope.__novaBrowser._testReg?.(99, selEl);
  assert.equal(selectSetterCalled, false);
});

test('R3: background:true never focuses windows or steals active tabs, focusWindow:true focuses, and viewportScreenRect projects HiDPI coords', async () => {
  const calls = [];
  const createdTabs = [];
  const { scope, setTab, setWin } = createHarness({
    windows: {
      update: async (id, p) => { calls.push(['win', id, p]); return { id, ...p }; },
      get: async () => ({ id: 5, state: 'minimized', left: 100, top: 60, width: 1300, height: 890 }),
    },
    tabs: {
      update: async (id, p) => { calls.push(['tab', id, p]); return { id, ...p }; },
      create: async props => { createdTabs.push(props); return { id: 22, windowId: 5, url: props.url || 'about:blank', title: '', active: Boolean(props.active), status: 'complete', groupId: -1, incognito: false }; },
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.observe(')) {
        return {
          result: {
            value: {
              url: 'https://example.com',
              title: 'BG',
              readyState: 'complete',
              viewport: [1280, 800, 1.25],
              screenMetrics: [100, 60, 1296, 888, 1280, 800, 1.25],
              scroll: [0, 0, 1280, 800],
              items: [],
              text: 'bg',
              observeMs: 2,
            },
          },
        };
      }
      return undefined;
    },
  });
  setWin({ state: 'minimized' });
  setTab({ active: false });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // 1. background: true view MUST NOT call windows.update or tabs.update!
  const bgView = await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: true, background: true } });
  assert.equal(calls.length, 0, `background:true must never unminimize/focus window or steal active tab, got ${JSON.stringify(calls)}`);
  // borderCss = (1296 - 1280)/2 = 8 -> vx = round((100+8)*1.25) = 135; topChromeCss = 888 - 800 - 8 = 80 -> vy = round((60+80)*1.25) = 175
  assert.deepEqual(Array.from(bgView.viewportScreenRect), [135, 175, 1600, 1000, 1.25]);

  // 2. background: true open creates inactive tab!
  await scope.__exec('open', { url: 'https://example.com/bg', background: true });
  assert.equal(createdTabs[0]?.active, false, 'background open must create inactive tab');

  // 3. focusWindow: true explicitly brings tab & window to foreground for Jianlai handoff!
  await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false, focusWindow: true } });
  assert.ok(calls.some(([k, , p]) => k === 'win' && p.focused === true), 'focusWindow:true must focus Chrome window');
});

test('R3: dual-mode drag supports id->toId, HTML5 DataTransfer, Fitts pointer threshold nudge + dwell, and iframe drag', async () => {
  let html5Flag = false;
  const html5Calls = [];
  const { scope, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.resolve(1,')) return { result: { value: { x: 100, y: 120, rect: [80, 100, 40, 40], name: 'Card A' } } };
        if (expr.includes('__novaBrowser.resolve(2,')) return { result: { value: { x: 300, y: 260, rect: [280, 240, 40, 40], name: 'Column B' } } };
        if (expr.includes('__novaBrowser.isHtml5Draggable(')) return { result: { value: html5Flag } };
        if (expr.includes('__novaBrowser.html5DragDrop(')) {
          html5Calls.push(expr);
          return { result: { value: { ok: true, mode: 'html5' } } };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // Mode B: Pointer sortable drag via id -> toId
  const ptrRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'drag', id: 1, toId: 2, durationMs: 180 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(ptrRes.ok, true);
  const mouseEvents = cdpCalls.filter(([m]) => m === 'Input.dispatchMouseEvent').map(([, p]) => p);
  const pressIdx = mouseEvents.findIndex(p => p.type === 'mousePressed' && p.x === 100 && p.y === 120);
  const releaseIdx = mouseEvents.findIndex(p => p.type === 'mouseReleased' && p.x === 300 && p.y === 260);
  assert.ok(pressIdx >= 0 && releaseIdx > pressIdx + 6, 'pointer drag must emit threshold nudge + multiple eased moves before release');
  // Check initial 6px drag-threshold nudge right after mousePressed
  const firstMoveAfterPress = mouseEvents[pressIdx + 1];
  const nudgeDist = Math.hypot(firstMoveAfterPress.x - 100, firstMoveAfterPress.y - 120);
  assert.ok(nudgeDist >= 5.5 && nudgeDist <= 6.5, `expected ~6px drag-threshold nudge, got ${nudgeDist}`);

  // Mode A: HTML5 DataTransfer drag via id -> toX/toY
  html5Flag = true;
  const h5Res = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'drag', id: 1, toX: 420, toY: 310, durationMs: 200 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(h5Res.ok, true);
  assert.equal(h5Res.actions[0], 'dragged (html5 DataTransfer)');
  assert.equal(html5Calls.length, 1);
  assert.ok(html5Calls[0].includes('html5DragDrop(1,100.0,120.0,null,420.0,310.0,200)'));
});

test('R3: Enter key sends text:\\r, Ctrl+C captures TSV clipboard, verifyTyped guards submit=true BEFORE Enter, and 1-step dynamic upload clicks button', async () => {
  let enterPressed = false;
  let uploadedBnid = null;
  const { scope, chrome, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Input.dispatchKeyEvent' && params.type === 'keyDown' && params.key === 'Enter') {
        enterPressed = true;
      }
      if (method === 'Input.dispatchMouseEvent' && params.type === 'mouseReleased' && params.x === 240 && params.y === 120) {
        // Simulate button click opening intercepted fileChooser!
        chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.fileChooserOpened', {
          mode: 'selectSingle', backendNodeId: 888, frameId: 'main-frame',
        });
      }
      if (method === 'DOM.setFileInputFiles') {
        uploadedBnid = params.backendNodeId;
        return {};
      }
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.findFileInput(')) return { result: { value: null } };
        if (expr.includes('p.__novaCaptured')) return { result: { value: 'Metric\tQ1\nRevenue\t120' } };
        if (expr.includes('__novaBrowser.verifyTyped(')) {
          return { result: { value: { ok: false, focused: true, matched: false, reason: '复合组件内未找到可写入输入框' } } };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // 1. submit=true MUST NOT press Enter when verifyTyped fails!
  const badSubmit = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'type', id: 1, text: 'query', submit: true }],
    viewOpts: { screenshot: false },
  });
  assert.equal(badSubmit.ok, false);
  assert.equal(enterPressed, false, 'Enter must NOT be dispatched when verifyTyped fails on submit=true');

  // 2. Press Enter directly -> must include text: "\r" and unmodifiedText: "\r"; Ctrl+C -> returns clipboard TSV!
  const keyRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'press', key: 'Enter' }, { op: 'press', key: 'Ctrl+C' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(keyRes.ok, true);
  const enterDown = cdpCalls.find(([m, p]) => m === 'Input.dispatchKeyEvent' && p.type === 'keyDown' && p.key === 'Enter')?.[1];
  assert.equal(enterDown?.text, '\r');
  assert.equal(enterDown?.unmodifiedText, '\r');
  assert.equal(keyRes.clipboard?.text, 'Metric\tQ1\nRevenue\t120');
  assert.equal(keyRes.clipboard?.rows, 2);

  // 3. 1-step dynamic upload: upload(id=1) clicks button [1] when no DOM <input type=file> exists and fulfills fileChooserOpened!
  const upRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'upload', id: 1, files: ['/tmp/data.xlsx'] }],
    viewOpts: { screenshot: false },
  });
  assert.equal(upRes.ok, true, upRes.error);
  assert.equal(uploadedBnid, 888);
});

test('R3: 1.2s frozen-renderer bailout skips doView immediately, and per-tabTag cmdQueue sharding lets C2 finish while C1 waits', async () => {
  const tabsList = [
    { id: 11, windowId: 5, url: 'https://a.test', title: 'A', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 5, url: 'https://b.test', title: 'B', active: false, status: 'complete', groupId: -1, incognito: false },
  ];
  let freezeSettle = true;
  let observeCallsAfterFreeze = 0;
  const sent = [];
  let wsInstance = null;
  class LiveWS {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      wsInstance = this;
      setTimeout(() => this.onopen?.(), 5);
    }
    send(data) {
      if (typeof data === 'string') sent.push(JSON.parse(data));
    }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  LiveWS.OPEN = 1;

  const { scope } = createHarness({
    WebSocket: LiveWS,
    fetch: async (url) => {
      if (url === 'http://127.0.0.1:47653/health') return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.14' }) };
      throw new TypeError('refused');
    },
    tabs: {
      query: async () => tabsList,
      get: async id => ({ ...tabsList.find(t => t.id === id) }),
    },
    onCdp: async (method, params) => {
      const expr = String(params?.expression || '');
      if (method === 'Runtime.evaluate' && expr.includes('awaitActionSettle') && freezeSettle) {
        throw new Error('CDP Runtime.evaluate 超时');
      }
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.observe(') && freezeSettle) {
        observeCallsAfterFreeze++;
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  await new Promise(r => globalThis.setTimeout(r, 40));

  const { tabs } = await scope.__exec('tabs', {});
  const [c1, c2] = tabs;

  // 1. Frozen renderer during post-click settle sets rendererFrozen=true and skips doView!
  const frozenRes = await scope.__exec('act', {
    tabTag: c1.tag,
    steps: [{ op: 'click', id: 1 }],
    viewOpts: { screenshot: true },
  });
  assert.equal(frozenRes.ok, true);
  assert.equal(frozenRes.rendererFrozen, true, 'must flag rendererFrozen on post-action settle timeout');
  assert.equal(frozenRes.view, null, 'must skip doView when renderer is frozen by OS modal/print');
  assert.equal(observeCallsAfterFreeze, 0);

  // 2. Per-tabTag cmdQueue sharding: slow wait on C1 does NOT block view on C2!
  freezeSettle = false;
  const pSlow = wsInstance.onmessage({
    data: JSON.stringify({ type: 'cmd', id: 'c1-slow', op: 'act', args: { tabTag: c1.tag, steps: [{ op: 'wait', ms: 400 }] } }),
  });
  const pFast = wsInstance.onmessage({
    data: JSON.stringify({ type: 'cmd', id: 'c2-fast', op: 'view', args: { tabTag: c2.tag, viewOpts: { screenshot: false } } }),
  });
  await Promise.all([pSlow, pFast]);
  const idxC2 = sent.findIndex(m => m.id === 'c2-fast');
  const idxC1 = sent.findIndex(m => m.id === 'c1-slow');
  assert.ok(idxC2 >= 0 && idxC1 >= 0 && idxC2 < idxC1, `C2 view must finish BEFORE C1 400ms wait (${idxC2} vs ${idxC1})`);
});

test('R3: ARIA combobox down-drill rejects wrapper without native input and drills into inner <input>', async () => {
  const rtSrc = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const innerInput = {
    nodeType: 1,
    tagName: 'INPUT',
    type: 'text',
    isConnected: true,
    isContentEditable: false,
    disabled: false,
    readOnly: false,
    value: 'APAC',
    focus() { fakeDoc.activeElement = innerInput; },
    closest() { return null; },
  };
  const comboDiv = {
    nodeType: 1,
    tagName: 'DIV',
    isConnected: true,
    isContentEditable: false,
    disabled: false,
    readOnly: false,
    getAttribute: k => (k === 'role' ? 'combobox' : null),
    querySelectorAll: () => [innerInput],
    closest() { return null; },
  };
  const emptyComboDiv = {
    nodeType: 1,
    tagName: 'DIV',
    isConnected: true,
    isContentEditable: false,
    disabled: false,
    readOnly: false,
    getAttribute: k => (k === 'role' ? 'combobox' : null),
    querySelectorAll: () => [],
    closest() { return null; },
  };
  const fakeDoc = { activeElement: comboDiv, readyState: 'complete', hidden: false, documentElement: null };
  innerInput.parentElement = comboDiv;
  const rtScope = {
    window: {},
    document: fakeDoc,
    location: { href: 'https://example.test/' },
    innerWidth: 1280,
    innerHeight: 720,
    scrollX: 0,
    scrollY: 0,
    performance: { now: () => 0 },
    setTimeout, clearTimeout,
    WeakRef: globalThis.WeakRef, WeakMap: globalThis.WeakMap, Map: globalThis.Map, Set: globalThis.Set,
    Math, Number, String, Boolean, Array, Object, JSON, Promise, Error, RegExp,
  };
  rtScope.window = rtScope;
  rtScope.top = rtScope;
  rtScope.globalThis = rtScope;
  runInNewContext(rtSrc, rtScope);

  // Outer <div role="combobox"> with inner <input value="APAC"> drills down and reads "APAC"!
  assert.equal(rtScope.__novaBrowser.readEditableValue(null), 'APAC');
  const okVer = rtScope.__novaBrowser.verifyTyped(null, 'APAC', true, '');
  assert.equal(okVer.ok, true);

  // Outer <div role="combobox"> with NO inner native editable (or canvas/xterm custom target) soft-warns when focused & !submit,
  // but MUST hard-fail on submit=true, unfocused target, or body/documentElement/null activeElement!
  fakeDoc.activeElement = emptyComboDiv;
  const softVer = rtScope.__novaBrowser.verifyTyped(null, 'APAC', true, '');
  assert.equal(softVer.ok, true, 'focused rawVal === null without submit must soft-warn');
  assert.equal(softVer.softWarn, true, 'rawVal === null must flag softWarn=true');
  assert.equal(softVer.matched, false);

  const submitVer = rtScope.__novaBrowser.verifyTyped(null, 'APAC', true, '', true);
  assert.equal(submitVer.ok, false, 'rawVal === null with submit=true must fail hard');

  const bodyEl = { tagName: 'BODY', isConnected: true, contains: () => false, getAttribute: () => null };
  fakeDoc.body = bodyEl;
  fakeDoc.activeElement = bodyEl;
  assert.equal(rtScope.__novaBrowser.verifyTyped(null, 'APAC', true, '').ok, false, 'body activeElement must fail hard');
  fakeDoc.activeElement = null;
  assert.equal(rtScope.__novaBrowser.verifyTyped(null, 'APAC', true, '').ok, false, 'null activeElement must fail hard');
});

test('worker handshake and status report browser userAgent across Chrome, Edge, and Brave', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');

  async function runWithNavigator(nav) {
    const wsUrls = [];
    class CaptureWS {
      constructor(url) {
        wsUrls.push(url);
        this.readyState = 1;
      }
      send() {}
      close() { this.readyState = 3; }
    }
    const { scope } = createHarness({
      navigator: nav,
      WebSocket: CaptureWS,
      fetch: async url => {
        if (url === 'http://127.0.0.1:47653/health') return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.14' }) };
        throw new TypeError('refused');
      },
    });
    runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
    await new Promise(r => globalThis.setTimeout(r, 30));
    const status = await scope.__exec('status', {});
    return { wsUrl: wsUrls[0] || '', status };
  }

  // 1. Google Chrome
  const chromeOut = await runWithNavigator({ userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36' });
  assert.match(chromeOut.status.userAgent, /Chrome\/131\.0\.0\.0/);
  assert.doesNotMatch(chromeOut.status.userAgent, /Edg\/|Brave/);
  assert.ok(chromeOut.wsUrl.includes('&ua='), `expected &ua= in ${chromeOut.wsUrl}`);

  // 2. Microsoft Edge (`Edg/`)
  const edgeOut = await runWithNavigator({ userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.2903.70' });
  assert.match(edgeOut.status.userAgent, /Edg\/131\.0/);
  assert.ok(decodeURIComponent(edgeOut.wsUrl).includes('Edg/131.0.2903.70'));

  // 3. Brave (`navigator.brave` / `userAgentData.brands` even when `navigator.userAgent` hides "Brave")
  const braveOut = await runWithNavigator({
    userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.0.0 Safari/537.36',
    brave: { isBrave: async () => true },
    userAgentData: { brands: [{ brand: 'Chromium' }, { brand: 'Brave' }] },
  });
  assert.match(braveOut.status.userAgent, /\bBrave\b/);
  assert.ok(decodeURIComponent(braveOut.wsUrl).includes('Brave'));
});

test('live activeTabs tracking pushes language-independent URL controllability on open, activated, updated, and focusChanged', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  let activeTabs = [
    { id: 11, windowId: 5, url: 'chrome://extensions/', title: '拡張機能', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 8, url: 'https://github.com/pulls', title: 'Pull Requests · GitHub', active: true, status: 'complete', groupId: -1, incognito: false },
  ];
  let wins = [
    { id: 5, state: 'normal', focused: false, incognito: false },
    { id: 8, state: 'normal', focused: true, incognito: false },
  ];
  const sent = [];
  const onActivated = event();
  const onFocusChanged = event();
  class PushWS {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      setTimeout(() => this.onopen?.(), 5);
    }
    send(data) {
      if (typeof data === 'string') sent.push(JSON.parse(data));
    }
    close() { this.readyState = 3; this.onclose?.(); }
  }
  PushWS.OPEN = 1;

  const { scope, chrome } = createHarness({
    WebSocket: PushWS,
    fetch: async url => {
      if (url === 'http://127.0.0.1:47653/health') return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.14' }) };
      throw new TypeError('refused');
    },
    tabs: {
      query: async () => activeTabs,
      get: async id => ({ ...activeTabs.find(t => t.id === id) }),
      onActivated,
    },
    windows: {
      getAll: async () => wins,
      onFocusChanged,
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__isControllableUrl = isControllableUrl;', scope);
  await new Promise(r => globalThis.setTimeout(r, 60));

  // 1. Direct URL controllability covers every internal/store/PDF scheme regardless of OS language!
  for (const blocked of [
    'chrome://extensions/',
    'chrome://flags',
    'edge://settings/profiles',
    'about:blank',
    'view-source:https://github.com',
    'chrome-extension://mdicifjlbgnkkdkcbfdnebeghhlamjbm/popup.html',
    'https://chromewebstore.google.com/detail/nova/mdicifjlbgnkkdkcbfdnebeghhlamjbm',
    'https://chrome.google.com/webstore/detail/abc',
    'https://microsoftedge.microsoft.com/addons/detail/abc',
    'https://example.com/docs/Q4-Report.pdf#page=2',
    'file:///C:/Users/demo/spec.pdf',
  ]) {
    assert.equal(scope.__isControllableUrl(blocked), false, `expected uncontrollable: ${blocked}`);
  }
  for (const allowed of ['https://github.com/pulls', 'http://localhost:3000/settings', 'https://example.com/pdf-guide']) {
    assert.equal(scope.__isControllableUrl(allowed), true, `expected controllable: ${allowed}`);
  }

  // 2. Initial ws.onopen push + status RPC carry focused-first activeTabs!
  const status = await scope.__exec('status', {});
  assert.equal(status.activeTabs.length, 2);
  assert.equal(status.activeTabs[0].title, 'Pull Requests · GitHub');
  assert.equal(status.activeTabs[0].focused, true);
  assert.equal(status.activeTabs[0].controllable, true);
  assert.equal(status.activeTabs[1].title, '拡張機能');
  assert.equal(status.activeTabs[1].controllable, false);
  assert.ok(sent.some(m => m.type === 'active_tabs' && Array.isArray(m.activeTabs) && m.activeTabs.length === 2));

  // 3. Debounced updates on tabs.onUpdated + windows.onFocusChanged + tabs.onActivated coalesce into clean pushes!
  const beforeCount = sent.filter(m => m.type === 'active_tabs').length;
  activeTabs[1] = { ...activeTabs[1], url: 'https://example.com/manual.pdf', title: 'manual.pdf' };
  wins = [
    { id: 5, state: 'normal', focused: false, incognito: false },
    { id: 8, state: 'normal', focused: true, incognito: false },
  ];
  chrome.tabs.onUpdated.emit(12, { url: 'https://example.com/manual.pdf' }, activeTabs[1]);
  chrome.tabs.onUpdated.emit(12, { status: 'complete' }, activeTabs[1]);
  onActivated.emit({ tabId: 12, windowId: 8 });
  onFocusChanged.emit(8);
  await new Promise(r => globalThis.setTimeout(r, 80));

  const pushes = sent.filter(m => m.type === 'active_tabs');
  assert.equal(pushes.length, beforeCount + 1, 'rapid tab/window events must debounce into a single push');
  assert.equal(pushes.at(-1).activeTabs[0].url, 'https://example.com/manual.pdf');
  assert.equal(pushes.at(-1).activeTabs[0].controllable, false, 'PDF viewer tab must push controllable=false');
});

test('trailing wait(ms) folds into causal network + DOM settle barrier while standalone wait(ms) preserves exact sleep', async () => {
  let settleExpr = '';
  const { scope, chrome } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('awaitActionSettle')) {
          settleExpr = expr;
          return { result: { value: { quiet: true, changed: true, ms: 20 } } };
        }
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // 1. [click(id=1), wait(1400)] with causal Fetch finishing in 75ms -> returns in ~90-260ms instead of sleeping 1400ms!
  const t0 = Date.now();
  setTimeout(() => {
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.requestWillBeSent', {
      requestId: 'req-causal-1',
      request: { method: 'POST', url: 'https://example.com/api/save' },
      type: 'Fetch',
      wallTime: Date.now() / 1000,
    });
    setTimeout(() => {
      chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.loadingFinished', { requestId: 'req-causal-1', encodedDataLength: 64 });
    }, 60);
  }, 10);
  const folded = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'click', id: 1 }, { op: 'wait', ms: 1400 }],
    viewOpts: { screenshot: true },
  });
  const foldedElapsed = Date.now() - t0;
  assert.equal(folded.ok, true);
  assert.equal(folded.completed, 2);
  assert.ok(foldedElapsed >= 55 && foldedElapsed < 500, `trailing wait(1400) must fold into causal settle (~60-250ms), got ${foldedElapsed}ms`);
  assert.match(settleExpr, /awaitActionSettle\(65,\s*\d+,\s*60,\s*1000\)/);

  // 2. Standalone [{ op: 'wait', ms: 240 }] MUST still sleep exact >= 220ms!
  const t1 = Date.now();
  const standalone = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'wait', ms: 240 }],
    viewOpts: { screenshot: true },
  });
  const standaloneElapsed = Date.now() - t1;
  assert.equal(standalone.ok, true);
  assert.ok(standaloneElapsed >= 220, `standalone wait(240) must sleep >= 220ms, got ${standaloneElapsed}ms`);
});

test('seamless [click, type] & [hover, click] coalescing eliminates redundant glide and double-click on same target', async () => {
  const { scope, chrome, cdpCalls } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.verifyTyped(')) return { result: { value: { ok: true, focused: true, matched: true } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const { tabs } = await scope.__exec('tabs', {});
  const tag = tabs[0].tag;

  // 1. [click(id: 1), type(id: 1, text: 'hello')] -> exactly ONE moveCursor and ONE clickPoint!
  cdpCalls.length = 0;
  const resSameId = await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'click', id: 1 },
      { op: 'type', id: 1, text: 'hello', clear: false },
    ],
    viewOpts: { screenshot: false },
  });
  assert.equal(resSameId.ok, true);
  const presses1 = cdpCalls.filter(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mousePressed');
  const moves1 = cdpCalls.filter(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('cursor.moveTo('));
  assert.equal(presses1.length, 1, `expected 1 click for [click(1), type(1)], got ${presses1.length}`);
  assert.equal(moves1.length, 1, `expected 1 cursor glide for [click(1), type(1)], got ${moves1.length}`);

  // 2. [hover(x: 240, y: 120), click(x: 242, y: 121), type(x: 243, y: 120, text: 'world')] (<= 4px) -> 1 moveCursor, 1 click!
  cdpCalls.length = 0;
  const resCoords = await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'hover', x: 240, y: 120 },
      { op: 'click', x: 242, y: 121 },
      { op: 'type', x: 243, y: 120, text: 'world', clear: false },
    ],
    viewOpts: { screenshot: false },
  });
  assert.equal(resCoords.ok, true);
  const presses2 = cdpCalls.filter(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mousePressed');
  const moves2 = cdpCalls.filter(([m, p]) => m === 'Runtime.evaluate' && String(p?.expression || '').includes('cursor.moveTo('));
  assert.equal(presses2.length, 1, `expected 1 click across [hover, click, type] within <=4px, got ${presses2.length}`);
  assert.equal(moves2.length, 1, `expected 1 cursor glide across [hover, click, type] within <=4px, got ${moves2.length}`);

  // 3. Intervening scroll or navigation invalidates coalescing so type clicks normally!
  cdpCalls.length = 0;
  await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'click', id: 1 },
      { op: 'scroll', dy: 120 },
      { op: 'type', id: 1, text: 'after-scroll', clear: false },
    ],
    viewOpts: { screenshot: false },
  });
  const pressesAfterScroll = cdpCalls.filter(([m, p]) => m === 'Input.dispatchMouseEvent' && p.type === 'mousePressed');
  assert.equal(pressesAfterScroll.length, 2, 'intervening scroll must re-click target in type');
});

test('page_runtime virtual cursor uses GPU translate3d + will-change without left/top layout writes and smooth drag lead-in', async () => {
  const rtSrc = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  assert.doesNotMatch(rtSrc, /\.style\.(?:left|top)\s*=/, 'cursor must never assign style.left/top');
  assert.doesNotMatch(rtSrc, /rippleEl\.offsetWidth/, 'clickFx must not force synchronous layout reflow via offsetWidth');

  let nowMs = 1000;
  const animations = [];
  const makeFakeEl = (tag = 'DIV') => {
    const classes = new Set();
    const props = new Map();
    return {
      tagName: tag,
      style: {
        cssText: '',
        transform: '',
        transition: '',
        setProperty(k, v) { props.set(k, v); },
      },
      classList: {
        add(c) { classes.add(c); },
        remove(c) { classes.delete(c); },
        contains(c) { return classes.has(c); },
      },
      setAttribute() {},
      append() {},
      remove() { this.isConnected = false; },
      animate(keyframes, options) {
        const anim = { keyframes, options, cancelled: false, cancel() { this.cancelled = true; } };
        animations.push(anim);
        return anim;
      },
      isConnected: true,
      textContent: '',
      innerHTML: '',
    };
  };
  const ptrEl = makeFakeEl();
  const ptrBodyEl = makeFakeEl();
  const rippleEl = makeFakeEl();
  const badgeEl = makeFakeEl();
  let hostRef = null;
  const fakeDoc = {
    hidden: false,
    readyState: 'complete',
    activeElement: null,
    documentElement: {
      append(el) { el.isConnected = true; hostRef = el; },
    },
    getElementById: () => null,
    addEventListener() {},
    createElement(tag) {
      const el = makeFakeEl(tag.toUpperCase());
      if (tag === 'div') {
        el.attachShadow = () => ({
          append() {},
          querySelector(sel) {
            if (sel === '.ripple') return rippleEl;
            if (sel === '.ptr') return ptrEl;
            if (sel === '.ptr-body') return ptrBodyEl;
            if (sel === '.badge') return badgeEl;
            return null;
          },
        });
      }
      return el;
    },
  };
  const rtScope = {
    window: {},
    document: fakeDoc,
    location: { href: 'https://example.test/' },
    innerWidth: 1280,
    innerHeight: 800,
    scrollX: 0,
    scrollY: 0,
    performance: { now: () => nowMs },
    requestAnimationFrame: fn => setTimeout(fn, 16),
    setTimeout,
    clearTimeout,
    WeakRef: globalThis.WeakRef,
    WeakMap: globalThis.WeakMap,
    Map: globalThis.Map,
    Set: globalThis.Set,
    Math, Number, String, Boolean, Array, Object, JSON, Promise, Error, RegExp,
  };
  rtScope.window = rtScope;
  rtScope.top = rtScope;
  rtScope.globalThis = rtScope;
  runInNewContext(rtSrc, rtScope);

  // 0. First spawn (!hasPos) eases in gently within <=28px of target (no random 90-170px dart-in).
  const parseT3d = tr => {
    const m = String(tr || '').match(/translate3d\(([-\d.]+)px,([-\d.]+)px/);
    return m ? [parseFloat(m[1]), parseFloat(m[2])] : null;
  };
  await rtScope.__novaBrowser.cursor.moveTo(500, 400, 80);
  const spawnStart = parseT3d(animations[0]?.keyframes[0]?.transform);
  assert.ok(spawnStart && Math.hypot(500 - spawnStart[0], 400 - spawnStart[1]) <= 28.5, `first spawn too far: ${spawnStart}`);
  animations.length = 0;

  // 1. Non-blocking moveTo returns immediately in 0ms and schedules single-sided GPU cubic-bezier WAAPI keyframes capped <=16px!
  rtScope.__novaBrowser.cursor.show(100, 120);
  assert.equal(ptrEl.style.transform, 'translate3d(100.0px,120.0px,0)');
  const tMove = Date.now();
  const pos = await rtScope.__novaBrowser.cursor.moveTo(420, 320, 80);
  assert.ok(Date.now() - tMove < 25, 'moveTo must return without blocking on rAF loop');
  assert.deepEqual([...pos], [420, 320]);
  assert.ok(animations.length >= 1);
  assert.equal(animations[0].options.easing, 'cubic-bezier(0.22, 1, 0.36, 1)');
  assert.equal(animations[0].keyframes[0].transform, 'translate3d(100.0px,120.0px,0)');
  assert.equal(animations[0].keyframes.at(-1).transform, 'translate3d(420.0px,320.0px,0)');
  // Check perpendicular signed offsets across long 1100px move: single-sided (no S-curve flip) and <= 16px!
  {
    rtScope.__novaBrowser.cursor.show(40, 200);
    const beforeLen = animations.length;
    await rtScope.__novaBrowser.cursor.moveTo(1240, 200, 90);
    const pts = animations[beforeLen].keyframes.map(k => parseT3d(k.transform));
    const devs = pts.slice(1, -1).map(p => p[1] - 200);
    assert.ok(devs.every(d => Math.abs(d) <= 16.01), `perpendicular bow exceeded 16px: ${JSON.stringify(devs)}`);
    const signs = devs.filter(d => Math.abs(d) > 0.01).map(Math.sign);
    assert.ok(signs.every(s => s === signs[0]), `must stay single-sided (no S-curve): ${JSON.stringify(devs)}`);
  }

  // 2. Mid-flight glideDrag starts smoothly from current visual position -> drag source -> curved arc -> target (zero teleport snap)!
  rtScope.__novaBrowser.cursor.show(100, 120);
  await rtScope.__novaBrowser.cursor.moveTo(420, 320, 80);
  nowMs = 1020; // partway through moveTo(100,120 -> 420,320)
  const prevCount = animations.length;
  rtScope.__novaBrowser.cursor.glideDrag(600, 150, 900, 450, 240);
  const dragAnim = animations[prevCount];
  assert.ok(dragAnim, 'glideDrag must launch compositor animation');
  assert.notEqual(dragAnim.keyframes[0].transform, 'translate3d(600.0px,150.0px,0)', 'must start from live visual cursor position rather than snapping to (600,150)');
  assert.ok(dragAnim.keyframes.some(kf => kf.transform === 'translate3d(600.0px,150.0px,0)'), 'must pass smoothly through drag source (600,150)');
  assert.equal(dragAnim.keyframes.at(-1).transform, 'translate3d(900.0px,450.0px,0)');
  assert.ok(hostRef?.isConnected);

  // 3. When getComputedStyle exposes live matrix transform during flight, mid-flight cancel reads it directly.
  rtScope.getComputedStyle = () => ({ transform: 'matrix(1, 0, 0, 1, 275.5, 210.25)' });
  rtScope.__novaBrowser.cursor.show(100, 120);
  await rtScope.__novaBrowser.cursor.moveTo(420, 320, 80);
  nowMs = 1040;
  const cIdx = animations.length;
  await rtScope.__novaBrowser.cursor.moveTo(800, 500, 80);
  assert.equal(animations[cIdx].keyframes[0].transform, 'translate3d(275.5px,210.3px,0)');
});

// Helper: lightweight spatial DOM harness for testing real page_runtime.js observation,
// overlay detection, dismiss inert-point scanning, target resolution, and icon controls.
function createSpatialDom(vw = 1280, vh = 800) {
  const allEls = [];
  const defaultStyle = {
    display: 'block', visibility: 'visible', opacity: '1', pointerEvents: 'auto',
    position: 'static', zIndex: 'auto', cursor: 'default', boxShadow: 'none',
    backgroundColor: 'rgba(0, 0, 0, 0)', borderTopWidth: '0px', borderBottomWidth: '0px',
    overflow: 'visible', overflowX: 'visible', overflowY: 'visible', clipPath: 'none',
  };

  function matchSingle(el, sel) {
    const s = sel.trim();
    if (!s) return false;
    if (s === ':disabled') return Boolean(el.disabled);
    if (s.includes(':not(')) {
      const m = s.match(/^([^:]*):not\(([^)]+)\)(.*)$/);
      if (m) {
        const [, head, neg, tail] = m;
        if (matchSingle(el, neg)) return false;
        const rest = `${head}${tail}`.trim();
        return rest ? matchSingle(el, rest) : true;
      }
    }
    let rem = s;
    const tagM = rem.match(/^([a-zA-Z][a-zA-Z0-9-]*)/);
    if (tagM) {
      if (String(el.tagName || '').toUpperCase() !== tagM[1].toUpperCase()) return false;
      rem = rem.slice(tagM[0].length);
    }
    const clsMatches = [...rem.matchAll(/\.([a-zA-Z0-9_-]+)/g)];
    for (const cm of clsMatches) {
      const clsStr = typeof el.className === 'string' ? el.className : (el.className?.baseVal || el.getAttribute('class') || '');
      const classes = clsStr.split(/\s+/).filter(Boolean);
      if (!classes.includes(cm[1])) return false;
    }
    rem = rem.replace(/\.[a-zA-Z0-9_-]+/g, '');
    const attrMatches = [...rem.matchAll(/\[([^\]=*~^$|]+)(?:(\*?=)"?([^"\]]*)"?(?:\s+i)?)?\]/g)];
    for (const am of attrMatches) {
      const [, attr, op, val] = am;
      const cur = el.getAttribute(attr);
      if (!op) {
        if (!el.hasAttribute(attr)) return false;
      } else if (op === '=') {
        if (String(cur ?? '').toLowerCase() !== String(val).toLowerCase()) return false;
      } else if (op === '*=') {
        if (!String(cur ?? '').toLowerCase().includes(String(val).toLowerCase())) return false;
      }
    }
    rem = rem.replace(/\[[^\]]+\]/g, '').trim();
    return rem.length === 0;
  }

  function matches(el, selector) {
    if (!selector || typeof selector !== 'string') return false;
    return selector.split(',').some(part => matchSingle(el, part));
  }

  function makeEl(tag, opts = {}) {
    const isSvgNs = Boolean(opts.svg || /^(svg|path|g|circle|rect|polygon|use|line|polyline|ellipse)$/i.test(tag));
    const rawClass = typeof opts.className === 'string'
      ? opts.className
      : (typeof opts.className?.baseVal === 'string' ? opts.className.baseVal : '');
    const attrs = new Map();
    if (opts.attrs) for (const [k, v] of Object.entries(opts.attrs)) attrs.set(k.toLowerCase(), String(v));
    if (rawClass) attrs.set('class', rawClass);
    if (opts.id) attrs.set('id', opts.id);
    if (opts.role) attrs.set('role', opts.role);
    if (opts.placeholder) attrs.set('placeholder', opts.placeholder);
    if (opts.type) attrs.set('type', opts.type);
    const rect = opts.rect || [0, 0, vw, vh];
    const el = {
      nodeType: 1,
      tagName: opts.rawTagName ?? (isSvgNs ? tag.toLowerCase() : tag.toUpperCase()),
      id: opts.id || '',
      className: isSvgNs ? (typeof opts.className === 'object' && opts.className !== null ? opts.className : { baseVal: rawClass, animVal: rawClass }) : rawClass,
      type: opts.type || (tag.toUpperCase() === 'INPUT' ? 'text' : ''),
      value: opts.value ?? '',
      disabled: Boolean(opts.disabled),
      readOnly: Boolean(opts.readOnly),
      inert: false,
      hidden: false,
      isConnected: true,
      isContentEditable: false,
      tabIndex: opts.tabIndex ?? -1,
      scrollHeight: rect[3],
      clientHeight: rect[3],
      scrollWidth: rect[2],
      clientWidth: rect[2],
      scrollTop: 0,
      scrollLeft: 0,
      parentElement: null,
      children: [],
      _style: { ...defaultStyle, ...(opts.style || {}) },
      _rect: rect,
      _ownText: opts.text || '',
      _order: allEls.length,
      get childElementCount() { return this.children.length; },
      get textContent() {
        return [this._ownText, ...this.children.map(c => c.textContent)].filter(Boolean).join(' ');
      },
      get innerText() { return this.textContent; },
      get previousElementSibling() {
        if (!this.parentElement) return null;
        const idx = this.parentElement.children.indexOf(this);
        return idx > 0 ? this.parentElement.children[idx - 1] : null;
      },
      getAttribute(k) { return attrs.has(k.toLowerCase()) ? attrs.get(k.toLowerCase()) : null; },
      hasAttribute(k) { return attrs.has(k.toLowerCase()); },
      setAttribute(k, v) { attrs.set(k.toLowerCase(), String(v)); if (k === 'class') this.className = String(v); },
      getBoundingClientRect() {
        const [x, y, w, h] = this._rect;
        return { left: x, top: y, right: x + w, bottom: y + h, width: w, height: h, x, y };
      },
      getClientRects() { return [this.getBoundingClientRect()]; },
      matches(sel) { return matches(this, sel); },
      closest(sel) {
        for (let n = this; n; n = n.parentElement) if (n.matches(sel)) return n;
        return null;
      },
      querySelectorAll(sel) {
        const out = [];
        const walk = node => {
          for (const ch of node.children) {
            if (matches(ch, sel)) out.push(ch);
            walk(ch);
          }
        };
        walk(this);
        return out;
      },
      querySelector(sel) { return this.querySelectorAll(sel)[0] || null; },
      append(...kids) {
        for (const k of kids) {
          k.parentElement = this;
          this.children.push(k);
        }
        return this;
      },
      getRootNode() { return doc; },
    };
    if (opts.extraProps) Object.assign(el, opts.extraProps);
    allEls.push(el);
    return el;
  }

  const docEl = makeEl('HTML', { rect: [0, 0, vw, vh] });
  const body = makeEl('BODY', { rect: [0, 0, vw, vh] });
  docEl.append(body);

  function effectiveZ(el) {
    let best = 0;
    for (let n = el; n; n = n.parentElement) {
      const z = parseInt(n._style.zIndex, 10);
      if (Number.isFinite(z) && z > best) best = z;
    }
    return best;
  }

  function depthOf(el) {
    let d = 0;
    for (let n = el; n; n = n.parentElement) d++;
    return d;
  }

  function elementsFromPoint(x, y) {
    const hits = allEls.filter(el => {
      if (!el.isConnected || el._style.display === 'none' || el._style.visibility === 'hidden' || el._style.pointerEvents === 'none') return false;
      const [rx, ry, rw, rh] = el._rect;
      return x >= rx && x <= rx + rw && y >= ry && y <= ry + rh;
    });
    hits.sort((a, b) => (effectiveZ(b) - effectiveZ(a)) || (depthOf(b) - depthOf(a)) || (b._order - a._order));
    return hits;
  }

  const doc = {
    hidden: false,
    readyState: 'complete',
    activeElement: body,
    documentElement: docEl,
    body,
    scrollingElement: docEl,
    title: 'Spatial Test',
    contentType: 'text/html',
    getElementById: id => allEls.find(e => e.id === id) || null,
    addEventListener() {},
    querySelectorAll: sel => docEl.querySelectorAll(sel),
    querySelector: sel => docEl.querySelector(sel),
    elementFromPoint: (x, y) => elementsFromPoint(x, y)[0] || null,
    elementsFromPoint,
    createTreeWalker(root, what, filter) {
      if (what === 4) return { nextNode: () => null };
      const flat = [];
      const visit = node => {
        for (const ch of node.children || []) {
          const decision = filter?.acceptNode ? filter.acceptNode(ch) : 1;
          if (decision === 2) continue;
          if (decision === 1) flat.push(ch);
          visit(ch);
        }
      };
      visit(root === doc ? docEl : root);
      let i = 0;
      return { nextNode: () => (i < flat.length ? flat[i++] : null) };
    },
    createElement: tag => makeEl(tag),
  };

  return { doc, docEl, body, makeEl, vw, vh };
}

async function bootPageRuntime(dom, opts = {}) {
  const rtSrc = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const scope = {
    window: {},
    document: dom.doc,
    location: { href: 'https://databrain.example/dashboard', pathname: '/dashboard', search: '' },
    innerWidth: dom.vw,
    innerHeight: dom.vh,
    outerWidth: dom.vw,
    outerHeight: dom.vh + 80,
    screenX: 0,
    screenY: 0,
    scrollX: dom.scrollX || 0,
    scrollY: dom.scrollY || 0,
    devicePixelRatio: 1,
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4, FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3 },
    getComputedStyle: el => el?._style || {},
    performance: { now: () => Date.now() },
    requestAnimationFrame: fn => setTimeout(fn, 1),
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    queueMicrotask: globalThis.queueMicrotask,
    addEventListener() {},
    removeEventListener() {},
    MutationObserver: class { observe() {} disconnect() {} },
    WeakRef: globalThis.WeakRef,
    WeakMap: globalThis.WeakMap,
    Map: globalThis.Map,
    Set: globalThis.Set,
    Math, Number, String, Boolean, Array, Object, JSON, Promise, Error, RegExp, parseInt, parseFloat,
  };
  scope.window = scope;
  scope.top = opts.isIframe ? {} : scope;
  scope.globalThis = scope;
  runInNewContext(rtSrc, scope);
  return scope.__novaBrowser;
}

test('dismiss tries Escape first, NEVER clicks top-nav cursor:pointer SPA divs or React onClick, and reports dismissed:false when no inert point exists', async () => {
  // 1. Worker Escape-first: when Escape closes the overlay, ZERO mouse clicks are dispatched!
  let openEsc = true;
  const hEsc = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.overlayState()')) {
        return { result: { value: openEsc ? { open: true, kind: 'popover', outsidePoint: [1100, 300] } : { open: false } } };
      }
      if (method === 'Input.dispatchKeyEvent' && params?.type === 'keyDown' && params?.key === 'Escape') {
        openEsc = false;
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hEsc.scope);
  const tagEsc = (await hEsc.scope.__exec('tabs', {})).tabs[0].tag;
  hEsc.cdpCalls.length = 0;
  const escRes = await hEsc.scope.__exec('act', { tabTag: tagEsc, steps: [{ op: 'dismiss' }], viewOpts: { screenshot: false } });
  assert.equal(escRes.ok, true);
  assert.equal(escRes.dismissed, true);
  assert.equal(openEsc, false);
  assert.ok(!hEsc.cdpCalls.some(([m]) => m === 'Input.dispatchMouseEvent'), 'Escape-closed overlay must dispatch ZERO clicks');

  // 2. Worker no-safe-point: when Escape fails AND outsidePoint is null (and overlay remains open in post-action observe), NEVER blindly click; report dismissed:false!
  const hNoop = createHarness({
    onCdp: async (method, params) => {
      const expr = String(params?.expression || '');
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.overlayState()')) {
        return { result: { value: { open: true, kind: 'popover', rect: [300, 140, 420, 300], outsidePoint: null } } };
      }
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.observe(')) {
        return { result: { value: { url: 'https://example.com', title: 'Example', readyState: 'complete', viewport: [1280, 800, 1], scroll: [0, 0, 1280, 800], cursor: [240, 120], items: [], text: 'hello', observeMs: 3, overlay: { kind: 'popover', rect: [300, 140, 420, 300] } } } };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hNoop.scope);
  const tagNoop = (await hNoop.scope.__exec('tabs', {})).tabs[0].tag;
  hNoop.cdpCalls.length = 0;
  const noopRes = await hNoop.scope.__exec('act', { tabTag: tagNoop, steps: [{ op: 'dismiss' }], viewOpts: { screenshot: false } });
  assert.equal(noopRes.ok, true);
  assert.equal(noopRes.dismissed, false);
  assert.ok(!hNoop.cdpCalls.some(([m]) => m === 'Input.dispatchMouseEvent'), 'dismiss with no safe inert point must NEVER click');

  // 3. Real page_runtime.js DOM check: top navbar with <div style="cursor:pointer">AI Gallery</div> + React __reactProps$ onClick
  //    MUST NEVER be chosen as outsidePoint; safe inert <main> whitespace IS chosen!
  const dom = createSpatialDom(1280, 800);
  const header = dom.makeEl('DIV', { className: 'app-top-header', rect: [0, 0, 1280, 56], style: { position: 'fixed', zIndex: '100', backgroundColor: '#fff' } });
  const aiGallery = dom.makeEl('DIV', { text: 'AI Gallery', rect: [700, 6, 150, 32], style: { cursor: 'pointer' } });
  const reactNav = dom.makeEl('DIV', { text: 'Dashboard', rect: [500, 6, 140, 32], extraProps: { __reactProps$abc: { onClick: () => {} } } });
  header.append(aiGallery, reactNav);
  const main = dom.makeEl('MAIN', { rect: [0, 56, 1280, 744], style: { backgroundColor: '#f8fafc' } });
  const reactCard = dom.makeEl('DIV', { text: 'Clickable Card', rect: [20, 80, 220, 680], extraProps: { __reactProps$xyz: { onClick: () => {} } } });
  main.append(reactCard);
  // AntD-style static portal root at tail of body -> transparent absolute shell -> inner shadowed card!
  const portalRoot = dom.makeEl('DIV', { rect: [0, 0, 0, 0] });
  const popoverShell = dom.makeEl('DIV', { className: 'custom-popover-wrap', rect: [260, 120, 700, 460], style: { position: 'absolute', zIndex: '1030', backgroundColor: 'transparent', boxShadow: 'none' } });
  const popoverCard = dom.makeEl('DIV', { rect: [260, 120, 700, 460], style: { backgroundColor: '#ffffff', boxShadow: '0 6px 16px rgba(0,0,0,0.12)' } });
  const regionSearch = dom.makeEl('INPUT', { placeholder: 'Search', rect: [280, 140, 240, 32] });
  popoverCard.append(regionSearch);
  popoverShell.append(popoverCard);
  portalRoot.append(popoverShell);
  dom.body.append(header, main, portalRoot);

  const rt = await bootPageRuntime(dom);
  const ovState = rt.overlayState();
  assert.equal(ovState.open, true, 'must detect floating popover through static portal + transparent shell');
  assert.ok(Array.isArray(ovState.outsidePoint), 'must find inert <main> whitespace outside popover and header');
  const [ox, oy] = ovState.outsidePoint;
  assert.ok(oy >= 76, `outsidePoint y=${oy} must be strictly below header (>=76)`);
  assert.ok(!(ox >= 260 && ox <= 960 && oy >= 120 && oy <= 580), `outsidePoint (${ox},${oy}) must be outside popover`);
  assert.ok(!(ox >= 20 && ox <= 240 && oy >= 80 && oy <= 760), `outsidePoint (${ox},${oy}) must reject React __reactProps$ onClick card`);

  // 4. When ALL non-overlay pixels are interactive (cursor:pointer / React onClick / tabindex>=0), outsidePoint MUST be null!
  const fullClickable = dom.makeEl('DIV', { rect: [0, 56, 1280, 744], style: { cursor: 'pointer' } });
  main.append(fullClickable);
  const blockedState = rt.overlayState();
  assert.equal(blockedState.open, true);
  assert.equal(blockedState.outsidePoint, null, 'must return null instead of picking an interactive element');
});

test('page_runtime detects floating popover [overlay], prioritizes overlay + exact-match target, and indexes small cursor:pointer sort icons', async () => {
  const dom = createSpatialDom(1280, 800);
  const root = dom.makeEl('DIV', { id: 'root', rect: [0, 0, 1280, 800] });
  const sidebar = dom.makeEl('ASIDE', { rect: [0, 56, 220, 744] });
  const navSearch = dom.makeEl('INPUT', { placeholder: 'Search menus', rect: [16, 72, 180, 32] });
  sidebar.append(navSearch);

  const main = dom.makeEl('MAIN', { rect: [220, 56, 1060, 744] });
  const toolbar = dom.makeEl('DIV', { rect: [240, 72, 980, 40] });
  const sortLabel = dom.makeEl('SPAN', { text: 'Sorted by Revenue($)', rect: [248, 80, 160, 24] });
  const sortArrow = dom.makeEl('SPAN', { className: 'sort-toggle', text: '↑', rect: [414, 80, 24, 24], style: { cursor: 'pointer' } });
  const sortSvg = dom.makeEl('SVG', { rect: [418, 84, 16, 16], style: { cursor: 'pointer' } });
  sortArrow.append(sortSvg);
  toolbar.append(sortLabel, sortArrow);
  // Also place a background exact-match Search input later in DOM than "Search menus"
  const bgExactSearch = dom.makeEl('INPUT', { placeholder: 'Search', rect: [248, 660, 200, 32] });
  main.append(toolbar, bgExactSearch);
  root.append(sidebar, main);

  // Body-tail React portal popover with exact-match "Search" input
  const portal = dom.makeEl('DIV', { rect: [0, 0, 0, 0] });
  const popWrap = dom.makeEl('DIV', { rect: [300, 130, 680, 440], style: { position: 'absolute', zIndex: '1050' } });
  const popInner = dom.makeEl('DIV', { rect: [300, 130, 680, 440], style: { backgroundColor: '#fff', boxShadow: '0 8px 24px rgba(0,0,0,.15)' } });
  const popSearch = dom.makeEl('INPUT', { placeholder: 'Search', rect: [320, 150, 260, 32] });
  const popOpt = dom.makeEl('DIV', { text: 'United States', rect: [320, 200, 180, 30], style: { cursor: 'pointer' } });
  popInner.append(popSearch, popOpt);
  popWrap.append(popInner);
  portal.append(popWrap);
  dom.body.append(root, portal);

  const rt = await bootPageRuntime(dom);
  const obs = rt.observe({ maxItems: 60 });

  // 1. Popover detected & its controls tagged [overlay] at the top!
  assert.ok(obs.overlay, 'floating popover must be detected');
  const popSearchItem = obs.items.find(i => i.inOverlay && i.name === 'Search');
  assert.ok(popSearchItem, 'popover Search input must be tagged inOverlay=true');
  assert.equal(obs.items[0].inOverlay, true, 'overlay controls must be prioritized first');

  // 2. Small cursor:pointer sort toggle arrow (↑) indexed with concise readable label!
  const sortItem = obs.items.find(i => i.name.includes('Sorted by Revenue($)') && i.name.includes('↑'));
  assert.ok(sortItem, `expected small clickable sort arrow labeled with nearby text, got: ${JSON.stringify(obs.items.map(i => i.name))}`);

  // 3. locateTarget({role:"textbox", name:"Search"}) picks popover's exact-match input (y=166), NOT "Search menus" (y=88)!
  const hitWithOverlay = await rt.locateTarget({ role: 'textbox', name: 'Search' }, 'type');
  assert.equal(hitWithOverlay.name, 'Search');
  assert.ok(hitWithOverlay.y >= 150 && hitWithOverlay.y <= 182, `expected popover Search input, got y=${hitWithOverlay.y}`);

  // 4. Even with overlay closed, exact-match "Search" (later in DOM) strictly beats substring "Search menus" (first in DOM)!
  popWrap._style.display = 'none';
  const hitNoOverlay = await rt.locateTarget({ role: 'textbox', name: 'Search' }, 'type');
  assert.equal(hitNoOverlay.name, 'Search', 'exact case-insensitive name match must strictly beat substring "Search menus"');
  assert.ok(hitNoOverlay.y >= 660 && hitNoOverlay.y <= 692, `expected background exact Search at y~676, got y=${hitNoOverlay.y}`);
});

test('worker folds wait before wait_until, avoids OS focus steal on select_tab, and re-syncs first-attach infobar height shift', async () => {
  const winUpdates = [];
  const tabUpdates = [];
  let observeCalls = 0;
  const { scope, setTab } = createHarness({
    windows: {
      update: async (id, props) => { winUpdates.push([id, props]); return { id, state: 'normal', ...props }; },
    },
    tabs: {
      update: async (id, props) => { tabUpdates.push([id, props]); return { id, ...props }; },
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          observeCalls++;
          // Simulate infobar shrinking viewport height from 759 -> 703 during the very first view!
          const vh = observeCalls === 1 ? 759 : 703;
          return { result: { value: { url: 'https://example.com', title: 'Dash', readyState: 'complete', viewport: [1427, vh, 2], scroll: [0, 0, 1427, vh], items: [], text: 'Sorted by Revenue', observeMs: 2 } } };
        }
        if (expr === 'window.innerHeight') return { result: { value: 703 } };
        if (expr.includes('__novaBrowser.waitUntilInPage') || expr.includes('__novaBrowser.checkExpect')) {
          return { result: { value: { ok: true, detail: 'all checks passed' } } };
        }
      }
      return undefined;
    },
  });
  setTab({ active: false });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const tag = (await scope.__exec('tabs', {})).tabs[0].tag;

  // 1. First-attach view detects infobar height drift (759 -> 703) and re-observes + re-captures cleanly!
  const firstView = await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: true } });
  assert.equal(observeCalls, 2, 'must re-observe once when infobar shifts innerHeight mid-first-capture');
  assert.equal(firstView.viewport[1], 703, 'returned viewport must match post-infobar height 703');

  // 2. select_tab activates the tab inside Chrome WITHOUT stealing OS window focus (`focused: true`)!
  winUpdates.length = 0;
  await scope.__exec('select_tab', { tabTag: tag, viewOpts: { screenshot: false } });
  assert.ok(tabUpdates.some(([, p]) => p.active === true), 'select_tab activates tab inside Chrome');
  assert.ok(!winUpdates.some(([, p]) => p.focused === true), 'select_tab must NOT steal OS window focus unless explicitly requested');

  // 3. [wait(6000), wait_until(text="Sorted by")] folds 6000ms blind sleep into <=250ms head-start + wait_until!
  const t0 = Date.now();
  const actRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [
      { op: 'wait', ms: 6000 },
      { op: 'wait_until', text: 'Sorted by', timeoutMs: 5000 },
    ],
    viewOpts: { screenshot: false },
  });
  const elapsed = Date.now() - t0;
  assert.equal(actRes.ok, true);
  assert.equal(actRes.completed, 2);
  assert.ok(elapsed < 700, `wait(6000) before wait_until must fold and return promptly, took ${elapsed}ms`);
  assert.match(actRes.actions[0], /folded wait 6000ms into wait_until/);
});

test('SVG lowercase tagName + SVGAnimatedString, wait ms:0 idempotency, and stale post-Escape outsidePoint guard', async () => {
  // 1. Real Chrome SVG DOM: lowercase tagName ('svg'/'path') and SVGAnimatedString className ({ baseVal })
  const dom = createSpatialDom(1280, 800);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const toolbar = dom.makeEl('DIV', { rect: [40, 24, 960, 40] });
  const sortLabel = dom.makeEl('SPAN', { text: 'Sorted by Revenue($)', rect: [48, 32, 170, 24] });
  // Directly clickable <svg> with lowercase tagName + SVGAnimatedString className (no wrapper <span>!)
  const directSvg = dom.makeEl('svg', {
    className: { baseVal: 'sort-arrow-up', animVal: 'sort-arrow-up' },
    rect: [224, 34, 20, 20],
    style: { cursor: 'pointer' },
  });
  const directPath = dom.makeEl('path', { rect: [226, 36, 16, 16] });
  directSvg.append(directPath);
  toolbar.append(sortLabel, directSvg);
  // Large floating <svg> chart (must NOT be misclassified as an overlay!)
  const bigSvg = dom.makeEl('svg', {
    className: { baseVal: 'chart-layer', animVal: 'chart-layer' },
    rect: [40, 120, 500, 400],
    style: { position: 'absolute', zIndex: '1200', backgroundColor: '#fff', boxShadow: '0 4px 12px rgba(0,0,0,.1)' },
  });
  main.append(toolbar, bigSvg);
  dom.body.append(main);

  const rt = await bootPageRuntime(dom);
  const obs = rt.observe({ maxItems: 60 });
  assert.equal(directSvg.tagName, 'svg');
  assert.equal(directPath.tagName, 'path');
  assert.equal(typeof directSvg.className, 'object');
  assert.equal(obs.overlay ?? null, null, 'large absolute <svg> must NOT be treated as a floating overlay');
  const svgSort = obs.items.find(i => i.name.includes('Sorted by Revenue($)') && i.name.includes('↑'));
  assert.ok(svgSort, `directly clickable lowercase <svg> with SVGAnimatedString must be indexed with label, got: ${JSON.stringify(obs.items.map(i => i.name))}`);

  // Dismiss must reject lowercase <svg>/<path> everywhere: cover remaining <main> with <svg><path/></svg> and open a popover!
  const dom2 = createSpatialDom(1280, 800);
  const main2 = dom2.makeEl('MAIN', { rect: [0, 0, 1280, 800] });
  const coverSvg = dom2.makeEl('svg', { rect: [0, 0, 1280, 800] });
  const coverPath = dom2.makeEl('path', { rect: [0, 0, 1280, 800] });
  coverSvg.append(coverPath);
  main2.append(coverSvg);
  const pop = dom2.makeEl('DIV', { role: 'dialog', rect: [300, 180, 400, 300], style: { position: 'fixed', zIndex: '1050', backgroundColor: '#fff', boxShadow: '0 8px 24px rgba(0,0,0,.15)' } });
  pop.append(dom2.makeEl('BUTTON', { text: 'OK', rect: [340, 400, 80, 32] }));
  dom2.body.append(main2, pop);
  const rt2 = await bootPageRuntime(dom2);
  const ov2 = rt2.overlayState();
  assert.equal(ov2.open, true);
  assert.equal(ov2.outsidePoint, null, 'dismiss must reject lowercase <svg>/<path> and return outsidePoint: null');

  // 2. Worker wait ms:0 idempotency (both pre-folded [wait(250), wait(0), wait_until(300)] AND standalone wait(0))
  const seenInPageWaits = [];
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const hWait = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.waitUntilInPage(')) {
          const m = expr.match(/__novaBrowser\.waitUntilInPage\(\{[^}]*\},(\d+)\)/);
          if (m) seenInPageWaits.push(Number(m[1]));
          return { result: { value: { ok: true, detail: 'ready' } } };
        }
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hWait.scope);
  const tagW = (await hWait.scope.__exec('tabs', {})).tabs[0].tag;

  const tFold = Date.now();
  const resFold = await hWait.scope.__exec('act', {
    tabTag: tagW,
    steps: [
      { op: 'wait', ms: 250 },
      { op: 'wait', ms: 0 },
      { op: 'wait_until', text: 'Ready', timeoutMs: 300 },
    ],
    viewOpts: { screenshot: false },
  });
  assert.equal(resFold.ok, true);
  assert.equal(resFold.actions[1], 'waited 0ms');
  assert.equal(seenInPageWaits.length, 1);
  assert.ok(seenInPageWaits[0] <= 300, `wait(0) must NOT coerce to 250ms or inflate wait_until timeoutMs (got inPageWait=${seenInPageWaits[0]})`);
  assert.ok(Date.now() - tFold < 650);

  const tZero = Date.now();
  const resZero = await hWait.scope.__exec('act', {
    tabTag: tagW,
    steps: [{ op: 'wait', ms: 0 }],
    viewOpts: { screenshot: false },
  });
  const zeroElapsed = Date.now() - tZero;
  assert.equal(resZero.ok, true);
  assert.equal(resZero.actions[0], 'waited 0ms');
  assert.ok(zeroElapsed < 150, `standalone wait(0) must not sleep 250ms, took ${zeroElapsed}ms`);

  // 3. Stale pre-Escape outsidePoint guard: post-Escape { open: true, outsidePoint: null } (still open in observe) MUST clear stale point & skip click!
  let escSent = false;
  const hStale = createHarness({
    onCdp: async (method, params) => {
      const expr = String(params?.expression || '');
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.overlayState()')) {
        return {
          result: {
            value: escSent
              ? { open: true, kind: 'popover', rect: [300, 140, 420, 300], outsidePoint: null }
              : { open: true, kind: 'popover', rect: [300, 140, 420, 300], outsidePoint: [420, 90] },
          },
        };
      }
      if (method === 'Runtime.evaluate' && expr.includes('__novaBrowser.observe(')) {
        return { result: { value: { url: 'https://example.com', title: 'Example', readyState: 'complete', viewport: [1280, 800, 1], scroll: [0, 0, 1280, 800], cursor: [240, 120], items: [], text: 'hello', observeMs: 3, overlay: { kind: 'popover', rect: [300, 140, 420, 300] } } } };
      }
      if (method === 'Input.dispatchKeyEvent' && params?.type === 'keyDown' && params?.key === 'Escape') {
        escSent = true;
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hStale.scope);
  const tagStale = (await hStale.scope.__exec('tabs', {})).tabs[0].tag;
  hStale.cdpCalls.length = 0;
  const staleRes = await hStale.scope.__exec('act', {
    tabTag: tagStale,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(staleRes.ok, true);
  assert.equal(escSent, true);
  assert.equal(staleRes.dismissed, false);
  assert.ok(!hStale.cdpCalls.some(([m]) => m === 'Input.dispatchMouseEvent'), 'dismiss must NEVER click stale pre-Escape outsidePoint when post-Escape outsidePoint is null');
});

test('browser_tabs(switch/goto) post-attach infobar alignment catches liveH drift and JPEG SOF aspect mismatch', async () => {
  // Build minimal valid JPEG SOF0 header carrying exact pixel dimensions (width, height)
  const makeJpegB64 = (w, h) => Buffer.from([
    0xff, 0xd8, // SOI
    0xff, 0xc0, // SOF0
    0x00, 0x0b, // length = 11
    0x08,       // precision = 8
    (h >> 8) & 0xff, h & 0xff,
    (w >> 8) & 0xff, w & 0xff,
    0x01, 0x01, 0x11, 0x00,
    0xff, 0xd9, // EOI
  ]).toString('base64');

  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');

  // 1. Reproduce `2cf8` L12 (`select_tab` / browser_tabs(switch)):
  //    First observe saw pre-infobar 1440x765 while Page.captureScreenshot ALREADY returned
  //    post-infobar 2880x1418 (1440x709 @ DPR=2, aspect 2.031 vs 1.882 = 7.9% drift!).
  //    Even if window.innerHeight still lagged on the first frame, the JPEG SOF aspect check
  //    triggers ONE re-observe + re-capture so returned viewport matches 1440x709 pixel-for-pixel!
  let obsCount1 = 0;
  let shotCount1 = 0;
  const hSwitch = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Page.captureScreenshot') {
        shotCount1++;
        return { data: makeJpegB64(2880, 1418) };
      }
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          obsCount1++;
          const vh = obsCount1 === 1 ? 765 : 709;
          return {
            result: {
              value: {
                url: 'https://example.com/dash',
                title: 'Dash',
                readyState: 'complete',
                viewport: [1440, vh, 2],
                scroll: [0, 0, 1440, vh],
                items: [],
                text: 'hello',
                observeMs: 2,
              },
            },
          };
        }
        if (expr === 'window.innerHeight') return { result: { value: 765 } };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hSwitch.scope);
  const tag1 = (await hSwitch.scope.__exec('tabs', {})).tabs[0].tag;
  const sw = await hSwitch.scope.__exec('select_tab', { tabTag: tag1, viewOpts: { screenshot: true } });
  assert.equal(obsCount1, 2, 'select_tab must re-observe when JPEG aspect (2880x1418) disagrees with pre-infobar 1440x765');
  assert.equal(shotCount1, 2, 'select_tab must re-capture alongside re-observe');
  assert.equal(sw.view.viewport[1], 709, 'final select_tab view must be aligned to post-infobar height 709');

  // 2. Subsequent `goto` on an already-attached tab where `liveH !== obsH` ALSO aligns cleanly via `_fromTabAction`!
  let obsCount2 = 0;
  let hGotoRef;
  const hGoto = createHarness({
    tabs: {
      update: async (_id, props) => {
        hGotoRef.setTab(props);
        setTimeout(() => hGotoRef.chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.loadEventFired', {}), 5);
        return { id: 11, windowId: 5, active: true, status: 'complete', ...props };
      },
    },
    onCdp: async (method, params) => {
      if (method === 'Page.captureScreenshot') return { data: makeJpegB64(2880, 1418) };
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          obsCount2++;
          // First view (plain) already matches; goto's first observe simulates height shift (765 -> 709)
          const vh = obsCount2 === 2 ? 765 : 709;
          return {
            result: {
              value: {
                url: 'https://example.com/next',
                title: 'Next',
                readyState: 'complete',
                viewport: [1440, vh, 2],
                scroll: [0, 0, 1440, vh],
                items: [],
                text: 'next',
                observeMs: 2,
              },
            },
          };
        }
        if (expr === 'window.innerHeight') return { result: { value: 709 } };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hGoto.scope);
  hGotoRef = hGoto;
  const tag2 = (await hGoto.scope.__exec('tabs', {})).tabs[0].tag;
  await hGoto.scope.__exec('view', { tabTag: tag2, viewOpts: { screenshot: true } });
  assert.equal(obsCount2, 1);
  const go = await hGoto.scope.__exec('goto', { tabTag: tag2, url: 'https://example.com/next', viewOpts: { screenshot: true } });
  assert.equal(obsCount2, 3, 'goto view must re-observe when height shifts mid-capture');
  assert.equal(go.view.viewport[1], 709);
});

test('fade-out aware overlayState and op="dismiss" treat opacity<0.5, pointer-events:none, and aria-hidden popovers as dismissed:true', async () => {
  // 1. Real page_runtime.js overlayState() checks:
  const dom = createSpatialDom(1280, 800);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const portal = dom.makeEl('DIV', { rect: [0, 0, 0, 0] });
  const popWrap = dom.makeEl('DIV', {
    className: 'ant-popover',
    rect: [300, 140, 480, 320],
    style: { position: 'absolute', zIndex: '1050', opacity: '1', pointerEvents: 'auto' },
  });
  const popCard = dom.makeEl('DIV', {
    rect: [300, 140, 480, 320],
    style: { backgroundColor: '#fff', boxShadow: '0 6px 16px rgba(0,0,0,.15)', opacity: '1' },
  });
  popCard.append(dom.makeEl('BUTTON', { text: 'Apply', rect: [340, 400, 80, 32] }));
  popWrap.append(popCard);
  portal.append(popWrap);
  dom.body.append(main, portal);

  const rt = await bootPageRuntime(dom);
  assert.equal(rt.overlayState().open, true, 'fully opaque open popover must be detected');

  // Fading out on outer wrapper (opacity < 0.5) -> closing/non-blocking (`open: false`)!
  popWrap._style.opacity = '0.35';
  assert.equal(rt.overlayState().open, false, 'popover with wrapper opacity < 0.5 must be treated as closing');

  // Fading out on inner card inside transparent positioning shell -> closing (`open: false`)!
  popWrap._style.opacity = '1';
  popCard._style.opacity = '0.2';
  assert.equal(rt.overlayState().open, false, 'popover with inner card opacity < 0.5 must be treated as closing');

  // pointer-events: none -> non-blocking (`open: false`)!
  popCard._style.opacity = '1';
  popWrap._style.pointerEvents = 'none';
  assert.equal(rt.overlayState().open, false, 'pointer-events:none overlay must be treated as non-blocking');

  // aria-hidden="true" -> hidden/closing (`open: false`)!
  popWrap._style.pointerEvents = 'auto';
  popWrap.setAttribute('aria-hidden', 'true');
  assert.equal(rt.overlayState().open, false, 'aria-hidden="true" overlay must be treated as closing');

  // Interactive `[role="dialog"]` (`pointer-events: auto`) inside a `pointer-events: none` portal wrapper
  // (Tailwind/HeadlessUI/MUI/Radix/AntD pattern) MUST stay detected (`open: true`), while setting
  // `pointer-events: none` on the dialog itself resolves `open: false`!
  const domPortal = createSpatialDom(1280, 800);
  const mainP = domPortal.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const passThroughPortal = domPortal.makeEl('DIV', {
    className: 'fixed inset-0 pointer-events-none',
    rect: [0, 0, 1280, 800],
    style: { position: 'fixed', zIndex: '1050', pointerEvents: 'none', opacity: '1' },
  });
  const innerDialog = domPortal.makeEl('DIV', {
    role: 'dialog',
    rect: [340, 160, 520, 340],
    style: { position: 'fixed', zIndex: '1051', pointerEvents: 'auto', backgroundColor: '#fff', boxShadow: '0 8px 24px rgba(0,0,0,.18)', opacity: '1' },
  });
  innerDialog.append(domPortal.makeEl('BUTTON', { text: 'Confirm', rect: [380, 440, 96, 32] }));
  passThroughPortal.append(innerDialog);
  domPortal.body.append(mainP, passThroughPortal);
  const rtPortal = await bootPageRuntime(domPortal);
  assert.equal(
    rtPortal.overlayState().open,
    true,
    'open pointer-events:auto dialog inside a pointer-events:none portal wrapper must remain detected',
  );
  innerDialog._style.pointerEvents = 'none';
  assert.equal(
    rtPortal.overlayState().open,
    false,
    'dialog with pointer-events:none on itself must resolve open: false',
  );

  // 2. Reproduce `2cf8` L23-L24 in worker.js:
  //    Popover ignores Escape, then after inert click fades out asynchronously (~110ms) to opacity < 0.5
  //    (`overlayState().open` becomes `false` on the 3rd poll inside the <=220ms window) -> MUST return `dismissed: true`!
  let clickAt = 0;
  let pollsAfterClick = 0;
  const hFade = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Input.dispatchMouseEvent' && params?.type === 'mouseReleased') {
        clickAt = Date.now();
      }
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.overlayState()')) {
        if (clickAt > 0) {
          pollsAfterClick++;
          const elapsed = Date.now() - clickAt;
          // Simulates ~110ms CSS opacity fade-out reaching opacity < 0.5 -> open: false!
          if (elapsed >= 85) {
            return { result: { value: { open: false } } };
          }
        }
        return { result: { value: { open: true, kind: 'popover', outsidePoint: [1080, 320] } } };
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hFade.scope);
  const tagF = (await hFade.scope.__exec('tabs', {})).tabs[0].tag;
  const fadeRes = await hFade.scope.__exec('act', {
    tabTag: tagF,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(fadeRes.ok, true);
  assert.equal(fadeRes.dismissed, true, 'fading-out popover after inert click must resolve dismissed: true within <=220ms poll window');
  assert.ok(pollsAfterClick >= 2, `expected multi-poll fade-out wait, got ${pollsAfterClick} poll(s)`);
  assert.match(fadeRes.actions[0], /dismissed overlay by clicking inert whitespace/);
});

test('multi-overlay ranking picks interactive Sort By dropdown over larger passive tooltip and detects compact Day/Month popover', async () => {
  // 1. Reproduce `8858` L48: larger persistent dark info tooltip (450x96, z=1070, close-× only)
  //    AND smaller newly opened interactive Sort By <ul>/<li> dropdown (209x110, z=1050) visible simultaneously!
  const dom = createSpatialDom(1440, 800);
  const main = dom.makeEl('MAIN', { rect: [0, 56, 1440, 744], style: { backgroundColor: '#f8fafc' } });

  // Overlay A: larger passive black info tooltip (450x96, area=43,200, z=1070) with ONLY a top-right × button
  const tooltip = dom.makeEl('DIV', {
    className: 'info-banner-tip',
    rect: [120, 180, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  const tipText = dom.makeEl('DIV', { text: 'It shows aggregated value below across selected filters.', rect: [136, 196, 390, 60] });
  const tipClose = dom.makeEl('BUTTON', {
    text: '×',
    attrs: { 'aria-label': 'Close' },
    rect: [542, 188, 20, 20],
    style: { cursor: 'pointer' },
  });
  tooltip.append(tipText, tipClose);

  // Overlay B: smaller interactive Sort By <ul>/<li> dropdown (209x110, area=22,990, z=1050)
  const sortMenu = dom.makeEl('UL', {
    className: 'sort-dropdown-menu',
    rect: [620, 140, 209, 110],
    style: { position: 'absolute', zIndex: '1050', backgroundColor: '#ffffff', boxShadow: '0 8px 24px rgba(0,0,0,.14)' },
  });
  const optRev = dom.makeEl('LI', { text: 'Revenue ($)', rect: [624, 148, 200, 30], style: { cursor: 'pointer' } });
  const optDl = dom.makeEl('LI', { text: 'Downloads', rect: [624, 180, 200, 30], style: { cursor: 'pointer' } });
  const optDau = dom.makeEl('LI', { text: 'DAU', rect: [624, 212, 200, 30], style: { cursor: 'pointer' } });
  sortMenu.append(optRev, optDl, optDau);

  dom.body.append(main, tooltip, sortMenu);
  const rt = await bootPageRuntime(dom);
  const obsBoth = rt.observe({ maxItems: 60 });

  assert.ok(obsBoth.overlay, 'must detect active overlay when both tooltip and dropdown are open');
  assert.deepEqual(Array.from(obsBoth.overlay.rect), [620, 140, 209, 110], 'interactive Sort By dropdown MUST strictly outrank larger higher-z passive tooltip');
  assert.equal(obsBoth.overlay.kind, 'popover');
  const overlayNames = obsBoth.items.filter(i => i.inOverlay).map(i => i.name);
  assert.ok(overlayNames.includes('Revenue ($)') && overlayNames.includes('Downloads') && overlayNames.includes('DAU'),
    `all Sort By options must carry inOverlay=true, got: ${JSON.stringify(overlayNames)}`);

  // Once Sort By dropdown closes, the remaining passive info tooltip IS detected with its unambiguous closePoint!
  sortMenu._style.display = 'none';
  const tipState = rt.overlayState();
  assert.equal(tipState.open, true, 'lone persistent info tooltip must remain detectable so dismiss can close it');
  assert.equal(tipState.kind, 'tooltip');
  assert.ok(Array.isArray(tipState.closePoint) && tipState.closePoint.length === 2, 'passive tooltip must expose top-right closePoint');
  assert.ok(tipState.closePoint[0] >= 542 && tipState.closePoint[0] <= 562 && tipState.closePoint[1] >= 188 && tipState.closePoint[1] <= 208,
    `closePoint must hit tooltip × button, got ${JSON.stringify(tipState.closePoint)}`);

  // 2. Compact 2-item Day/Month dropdown (70x72) detected cleanly as kind:"popover" with [overlay] items!
  const domCompact = createSpatialDom(1280, 800);
  const mainC = domCompact.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const compactMenu = domCompact.makeEl('UL', {
    rect: [320, 160, 70, 72],
    style: { position: 'absolute', zIndex: '1050', backgroundColor: '#ffffff', boxShadow: '0 4px 12px rgba(0,0,0,.15)' },
  });
  const liDay = domCompact.makeEl('LI', { text: 'Day', rect: [324, 164, 62, 30], style: { cursor: 'pointer' } });
  const liMonth = domCompact.makeEl('LI', { text: 'Month', rect: [324, 196, 62, 30], style: { cursor: 'pointer' } });
  compactMenu.append(liDay, liMonth);
  domCompact.body.append(mainC, compactMenu);

  const rtCompact = await bootPageRuntime(domCompact);
  const obsCompact = rtCompact.observe({ maxItems: 40 });
  assert.ok(obsCompact.overlay, 'compact 70x72 2-item dropdown must be detected as overlay');
  assert.equal(obsCompact.overlay.kind, 'popover');
  assert.deepEqual(Array.from(obsCompact.overlay.rect), [320, 160, 70, 72]);
  assert.ok(obsCompact.items.some(i => i.inOverlay && i.name === 'Month'), 'compact dropdown <li> Month must carry inOverlay=true');

  // 3. Compact 64x52 [role="listbox"] with [role="option"] items also detected as popover; single-button 64x64 floating box is NOT!
  const domCompactBox = createSpatialDom(1280, 800);
  const mainCB = domCompactBox.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const singleFab = domCompactBox.makeEl('DIV', {
    rect: [400, 300, 64, 64],
    style: { position: 'absolute', zIndex: '100', backgroundColor: '#ffffff', boxShadow: '0 4px 12px rgba(0,0,0,.15)' },
  });
  singleFab.append(domCompactBox.makeEl('BUTTON', { text: '+', rect: [416, 316, 32, 32] }));
  domCompactBox.body.append(mainCB, singleFab);
  const rtFab = await bootPageRuntime(domCompactBox);
  assert.equal(rtFab.overlayState().open, false, 'single-button 64x64 floating box must NOT false-positive as compact dropdown');

  const compactListbox = domCompactBox.makeEl('DIV', {
    role: 'listbox',
    rect: [500, 180, 64, 52],
    style: { position: 'absolute', zIndex: '1050', backgroundColor: '#ffffff', boxShadow: '0 4px 12px rgba(0,0,0,.15)' },
  });
  compactListbox.append(
    domCompactBox.makeEl('DIV', { role: 'option', text: 'Day', rect: [502, 182, 60, 22], style: { cursor: 'pointer' } }),
    domCompactBox.makeEl('DIV', { role: 'option', text: 'Week', rect: [502, 206, 60, 22], style: { cursor: 'pointer' } }),
  );
  domCompactBox.body.append(compactListbox);
  const lbObs = rtFab.observe({ maxItems: 40 });
  assert.ok(lbObs.overlay, 'compact 64x52 [role="listbox"] must be detected');
  assert.equal(lbObs.overlay.kind, 'popover');
  assert.ok(lbObs.items.some(i => i.inOverlay && i.name === 'Week'));
});

test('dismiss Step-3 closePoint closes persistent ×-only tooltip, strictly rejects chip/input/option ×, and handles 300ms CSS fade-out', async () => {
  // 1. Negative safety test in real page_runtime.js:
  //    Filter popover with NO modal close button, containing selected filter chips (both AntD & raw Tailwind),
  //    search input clear ×, and option row × — ALL positioned right near the top-right corner!
  //    closePoint MUST be undefined/null so dismiss NEVER removes user filter chips or clears search!
  const domNeg = createSpatialDom(1280, 800);
  const mainNeg = domNeg.makeEl('MAIN', { rect: [0, 0, 1280, 800], style: { backgroundColor: '#fff' } });
  const filterPop = domNeg.makeEl('DIV', {
    className: 'ant-popover',
    rect: [300, 120, 420, 320],
    style: { position: 'absolute', zIndex: '1050', backgroundColor: '#ffffff', boxShadow: '0 8px 24px rgba(0,0,0,.14)' },
  });
  // Search input + clear icon near top-right
  const searchWrap = domNeg.makeEl('DIV', { rect: [316, 132, 388, 32] });
  const searchInput = domNeg.makeEl('INPUT', { placeholder: 'Search', rect: [316, 132, 360, 32] });
  const inputClear = domNeg.makeEl('SPAN', {
    className: 'ant-input-clear-icon',
    text: '×',
    attrs: { 'aria-label': 'close-circle' },
    rect: [680, 138, 18, 18],
    style: { cursor: 'pointer' },
  });
  searchWrap.append(searchInput, inputClear);
  // AntD selected chip placed in top-right corner
  const antChip = domNeg.makeEl('SPAN', { className: 'ant-tag', text: 'United States', rect: [590, 126, 120, 24] });
  const antChipClose = domNeg.makeEl('SPAN', {
    className: 'anticon anticon-close',
    text: '×',
    attrs: { 'aria-label': 'Close' },
    rect: [690, 129, 16, 16],
    style: { cursor: 'pointer' },
  });
  antChip.append(antChipClose);
  // Framework-agnostic Tailwind selected chip (NO "chip"/"tag" class!) in top-right corner
  const twChip = domNeg.makeEl('DIV', { className: 'inline-flex rounded bg-blue-100', rect: [580, 152, 130, 26] });
  const twChipTxt = domNeg.makeEl('SPAN', { text: 'APAC', rect: [588, 156, 80, 18] });
  const twChipClose = domNeg.makeEl('BUTTON', { text: '×', attrs: { 'aria-label': 'Close' }, rect: [690, 155, 18, 18] });
  twChip.append(twChipTxt, twChipClose);
  // Option row with an inline × button near top-right
  const optRow = domNeg.makeEl('LI', { role: 'option', text: 'Europe', rect: [316, 182, 388, 32], style: { cursor: 'pointer' } });
  const optRowClose = domNeg.makeEl('BUTTON', { text: '×', attrs: { 'aria-label': 'Close' }, rect: [684, 188, 18, 18] });
  optRow.append(optRowClose);
  // Top-right button wrapping a descendant clear/remove-chip icon (must STILL be excluded via descendant hint scan!)
  const descClearBtn = domNeg.makeEl('BUTTON', { rect: [672, 124, 20, 20] });
  descClearBtn.append(
    domNeg.makeEl('SPAN', { className: 'icon-wrap', rect: [674, 126, 16, 16] }),
    domNeg.makeEl('SPAN', { className: 'clear-icon', attrs: { 'aria-label': 'close-circle' }, rect: [674, 126, 16, 16] }),
  );
  const descChipRemoveBtn = domNeg.makeEl('BUTTON', { rect: [648, 124, 20, 20] });
  descChipRemoveBtn.append(
    domNeg.makeEl('svg', { className: 'remove-chip-icon', attrs: { 'data-icon': 'close' }, rect: [650, 126, 16, 16] }),
  );

  filterPop.append(searchWrap, antChip, twChip, optRow, descClearBtn, descChipRemoveBtn);
  domNeg.body.append(mainNeg, filterPop);
  const rtNeg = await bootPageRuntime(domNeg);
  const negState = rtNeg.overlayState();
  assert.equal(negState.open, true);
  assert.equal(negState.closePoint ?? null, null, 'chip ×, search input clear ×, option row ×, and descendant clear/remove-chip icons MUST NEVER be chosen as closePoint');

  // Adding a genuine top-right modal close button to a dialog WITH chips & search input picks ONLY the modal close button!
  const modalClose = domNeg.makeEl('BUTTON', {
    className: 'ant-modal-close',
    text: '×',
    attrs: { 'aria-label': 'Close' },
    rect: [696, 124, 20, 20],
  });
  antChip._style.display = 'none';
  filterPop.append(modalClose);
  const posState = rtNeg.overlayState();
  assert.ok(Array.isArray(posState.closePoint), 'genuine top-right modal close button must be detected');
  assert.ok(posState.closePoint[0] >= 696 && posState.closePoint[0] <= 716 && posState.closePoint[1] >= 124 && posState.closePoint[1] <= 144);

  // 2. Worker Step-3 closePoint fallback: persistent tooltip ignores Escape AND outside click,
  //    closes ONLY when Step 3 clicks closePoint [552, 198]!
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  let tipOpen = true;
  const clickSequence = [];
  const hClose = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Input.dispatchMouseEvent' && params?.type === 'mouseReleased') {
        clickSequence.push([params.x, params.y]);
        if (params.x === 552 && params.y === 198) tipOpen = false;
      }
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.overlayState()')) {
        return {
          result: {
            value: tipOpen
              ? { open: true, kind: 'tooltip', rect: [120, 180, 450, 96], outsidePoint: [900, 400], closePoint: [552, 198] }
              : { open: false },
          },
        };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hClose.scope);
  const tagC = (await hClose.scope.__exec('tabs', {})).tabs[0].tag;
  const closeRes = await hClose.scope.__exec('act', {
    tabTag: tagC,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(closeRes.ok, true);
  assert.equal(closeRes.dismissed, true, 'Step-3 closePoint must close persistent ×-only tooltip');
  assert.equal(tipOpen, false);
  assert.deepEqual(clickSequence, [[900, 400], [552, 198]], 'must try inert outsidePoint first, then closePoint only if still open');
  assert.match(closeRes.actions[0], /dismissed overlay via close button/);

  // 3. Worker CSS opacity fade-out (~290ms linear crosses opacity<0.5 at ~145ms; ease-in ~180ms) resolves dismissed:true within 240ms without clicking closePoint!
  let clickTs = 0;
  const fadeClicks = [];
  const hFade300 = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Input.dispatchMouseEvent' && params?.type === 'mouseReleased') {
        fadeClicks.push([params.x, params.y]);
        if (params.x === 1080 && params.y === 320) clickTs = Date.now();
      }
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('__novaBrowser.overlayState()')) {
        if (clickTs > 0 && Date.now() - clickTs >= 170) {
          return { result: { value: { open: false } } };
        }
        return {
          result: {
            value: { open: true, kind: 'popover', hasConfirm: false, rect: [300, 140, 480, 320], outsidePoint: [1080, 320], closePoint: [760, 152] },
          },
        };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hFade300.scope);
  const tagF3 = (await hFade300.scope.__exec('tabs', {})).tabs[0].tag;
  const fade300Res = await hFade300.scope.__exec('act', {
    tabTag: tagF3,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(fade300Res.ok, true);
  assert.equal(fade300Res.dismissed, true, 'CSS fade-out crossing opacity<0.5 at ~170ms must resolve dismissed:true inside 240ms poll window');
  assert.deepEqual(fadeClicks, [[1080, 320]], 'must NOT fire Step-3 closePoint click when outside fade-out finishes within 240ms');
  assert.match(fade300Res.actions[0], /dismissed overlay by clicking inert whitespace/);
});

test('wait_until resolves text+goneText logical contradiction via two-phase sequential wait instead of deadlocking', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');

  // 1. Subcase A: text="Loading" is initially visible, disappears after 120ms -> finishes fast via Phase 1 -> Phase 2!
  const seenSpecsA = [];
  let loadingGone = false;
  const hA = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const m = expr.match(/waitUntilInPage\((\{[^}]*\}),(\d+)\)/);
        if (m) {
          const spec = JSON.parse(m[1]);
          seenSpecsA.push(spec);
          if (spec.text && !spec.goneText) {
            return { result: { value: { ok: !loadingGone, detail: loadingGone ? 'missing' : 'all checks passed' } } };
          }
          if (spec.goneText && !spec.text) {
            return { result: { value: { ok: loadingGone, detail: loadingGone ? 'all checks passed' : 'still loading' } } };
          }
          return { result: { value: { ok: false, detail: 'impossible P && !P' } } };
        }
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hA.scope);
  const tagA = (await hA.scope.__exec('tabs', {})).tabs[0].tag;
  setTimeout(() => { loadingGone = true; }, 120);
  const tA = Date.now();
  const resA = await hA.scope.__exec('act', {
    tabTag: tagA,
    steps: [{ op: 'wait_until', text: 'Loading', goneText: 'Loading', timeoutMs: 20000 }],
    viewOpts: { screenshot: false },
  });
  const elapsedA = Date.now() - tA;
  assert.equal(resA.ok, true, `two-phase wait_until failed: ${resA.error}`);
  assert.ok(elapsedA < 1500, `must finish quickly once Loading disappears instead of 20s deadlock, took ${elapsedA}ms`);
  assert.ok(seenSpecsA.some(s => s.text === 'Loading' && !s.goneText), 'Phase 1 must check text without goneText');
  assert.ok(seenSpecsA.some(s => s.goneText === 'Loading' && !s.text), 'Phase 2 must check goneText without text');

  // 2. Subcase B: text="Loading" ALREADY vanished before wait_until started -> Phase 1 bounded <=600ms (non-fatal) -> Phase 2 passes immediately!
  const seenSpecsB = [];
  const hB = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const m = expr.match(/waitUntilInPage\((\{[^}]*\}),(\d+)\)/);
        if (m) {
          const spec = JSON.parse(m[1]);
          const budget = Number(m[2]);
          seenSpecsB.push({ spec, budget });
          if (spec.text && !spec.goneText) {
            await new Promise(r => setTimeout(r, Math.min(budget, 50)));
            return { result: { value: { ok: false, detail: 'already gone' } } };
          }
          if (spec.goneText && !spec.text) {
            return { result: { value: { ok: true, detail: 'all checks passed' } } };
          }
        }
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hB.scope);
  const tagB = (await hB.scope.__exec('tabs', {})).tabs[0].tag;
  const tB = Date.now();
  const resB = await hB.scope.__exec('act', {
    tabTag: tagB,
    steps: [{ op: 'wait_until', text: 'Loading', goneText: 'Loading...', timeoutMs: 20000 }],
    viewOpts: { screenshot: false },
  });
  const elapsedB = Date.now() - tB;
  assert.equal(resB.ok, true, `overlapping substring wait_until failed: ${resB.error}`);
  assert.ok(elapsedB < 1200, `already-gone Loading must finish within bounded Phase 1 + immediate Phase 2, took ${elapsedB}ms`);
  assert.ok(seenSpecsB.every(e => !e.spec.text || e.budget <= 600), `Phase 1 budget must be <= 600ms: ${JSON.stringify(seenSpecsB)}`);
  assert.ok(seenSpecsB.some(e => e.spec.goneText === 'Loading...' && !e.spec.text));

  // 3. Subcase C: Valid negation pair text="Done", goneText="Not Done" stays simultaneous (NOT two-phase)!
  const seenSpecsC = [];
  const hC = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const m = expr.match(/waitUntilInPage\((\{[^}]*\}),(\d+)\)/);
        if (m) {
          seenSpecsC.push(JSON.parse(m[1]));
          return { result: { value: { ok: true, detail: 'all checks passed' } } };
        }
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', hC.scope);
  const tagC = (await hC.scope.__exec('tabs', {})).tabs[0].tag;
  const resC = await hC.scope.__exec('act', {
    tabTag: tagC,
    steps: [{ op: 'wait_until', text: 'Done', goneText: 'Not Done', timeoutMs: 5000 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(resC.ok, true);
  assert.deepEqual(seenSpecsC, [{ text: 'Done', goneText: 'Not Done' }], 'valid negation pair must evaluate simultaneously');

  // 4. Direct page_runtime.js waitUntilInPage preserves timeoutMs=0 (never resets 0 -> 5000ms) and runs two-phase cleanly!
  const domW = createSpatialDom(1280, 800);
  const statusDiv = domW.makeEl('DIV', { text: 'Loading', rect: [40, 40, 200, 30] });
  domW.body.append(statusDiv);
  const rtW = await bootPageRuntime(domW);
  const tZero = Date.now();
  const rZero = await rtW.waitUntilInPage({ text: 'NeverPresent' }, 0);
  assert.equal(rZero.ok, false);
  assert.ok(Date.now() - tZero < 300, `waitUntilInPage(..., 0) must return immediately instead of resetting to 5000ms, took ${Date.now() - tZero}ms`);

  // Two-phase waitUntilInPage when Phase 1 consumes the tiny budget and rem===0 must NOT reset Phase 2 to 5000ms!
  const tShort = Date.now();
  const rShort = await rtW.waitUntilInPage({ text: 'Loading', goneText: 'Loading' }, 20);
  assert.equal(rShort.ok, false);
  assert.equal(rShort.twoPhase, true);
  assert.ok(Date.now() - tShort < 400, `two-phase waitUntilInPage with 20ms budget must not stretch to 5000ms, took ${Date.now() - tShort}ms`);
});

test('multi-instance reconnect preserves previously-opened ports, alarms always probe secondary instances, and focus discovery throttles', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const livePorts = new Set([47653, 47654]);
  const probedUrls = [];
  const openByPort = new Map();
  const onFocusChanged = event();
  let cursorDismissCalls = 0;

  class MultiWS {
    constructor(url) {
      this.url = url;
      this.port = Number(/:(\d+)\/ws/.exec(url)?.[1] || 0);
      this.readyState = 1;
      openByPort.set(this.port, this);
      setTimeout(() => {
        if (this.readyState === 1) this.onopen?.();
      }, 5);
    }
    send() {}
    close() {
      if (this.readyState === 3) return;
      this.readyState = 3;
      this.onclose?.();
    }
  }
  MultiWS.OPEN = 1;

  const { scope, chrome } = createHarness({
    WebSocket: MultiWS,
    windows: { onFocusChanged },
    fetch: async (url) => {
      probedUrls.push(url);
      const port = Number(/:(\d+)\/health/.exec(url)?.[1] || 0);
      if (livePorts.has(port)) {
        return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.14' }) };
      }
      throw new TypeError('connection refused');
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('cursor?.dismiss?.(')) {
        cursorDismissCalls++;
      }
      return undefined;
    },
  });

  runInNewContext(
    src + '\nglobalThis.__sockets = sockets; globalThis.__reconnects = reconnects; globalThis.__knownHostPorts = knownHostPorts; globalThis.__clearIdle = clearIdleReconnectTimers; globalThis.__scheduleReconnect = scheduleReconnect; globalThis.__attached = attached;',
    scope,
  );
  await new Promise(r => globalThis.setTimeout(r, 40));

  assert.equal(scope.__sockets.get('http://127.0.0.1:47653')?.open, true, 'primary port 47653 must be open');
  assert.equal(scope.__sockets.get('http://127.0.0.1:47654')?.open, true, 'secondary port 47654 must be open');
  assert.equal(scope.__reconnects.size, 0, 'never-opened ports 47655..47662 cleared once open');

  // 1. Close secondary port 47654 (simulate novadev restart) while 47653 remains open!
  scope.__attached.add(11);
  livePorts.delete(47654);
  openByPort.get(47654).close();
  assert.equal(scope.__sockets.get('http://127.0.0.1:47653')?.open, true, 'port 47653 stays open');
  assert.equal(scope.__reconnects.has('http://127.0.0.1:47654'), true, 'closing previously-opened port 47654 MUST schedule reconnect even while 47653 is open');
  assert.equal(cursorDismissCalls, 0, 'must NOT dismiss tab cursor while another Nova instance port is still open');

  // 2. clearIdleReconnectTimers() clears never-opened idle port 47655 while PRESERVING previously-opened 47654!
  scope.__scheduleReconnect(47655, 0);
  assert.equal(scope.__reconnects.has('http://127.0.0.1:47655'), true);
  scope.__clearIdle();
  assert.equal(scope.__reconnects.has('http://127.0.0.1:47655'), false, 'never-opened port 47655 timer must be cleared');
  assert.equal(scope.__reconnects.has('http://127.0.0.1:47654'), true, 'previously-opened port 47654 timer must be preserved');

  // 3. When 47654 stays dead past 10-minute fast-retry TTL, clearIdleReconnectTimers() stops fast loop!
  scope.__knownHostPorts.set(47654, Date.now() - (11 * 60 * 1000));
  scope.__clearIdle();
  assert.equal(scope.__reconnects.has('http://127.0.0.1:47654'), false, 'port dead > 10m drops out of fast reconnect loop');

  // 4. nova-reconnect alarm STILL calls discover() even when 47653 is open, skipping 47653 and picking up newly started 47654!
  probedUrls.length = 0;
  livePorts.add(47654);
  chrome.alarms.onAlarm.emit({ name: 'nova-reconnect' });
  await new Promise(r => globalThis.setTimeout(r, 40));
  assert.ok(!probedUrls.includes('http://127.0.0.1:47653/health'), 'already-open port 47653 must not be re-probed');
  assert.ok(probedUrls.includes('http://127.0.0.1:47654/health'), 'alarm must probe unconnected port 47654 while 47653 is open');
  assert.equal(scope.__sockets.get('http://127.0.0.1:47654')?.open, true, 'secondary port 47654 automatically reconnects on alarm');

  // 5. windows.onFocusChanged discovers newly launched 3rd instance 47656 and throttles immediate repeats (< 3s)!
  probedUrls.length = 0;
  livePorts.add(47656);
  onFocusChanged.emit(5);
  await new Promise(r => globalThis.setTimeout(r, 40));
  assert.equal(scope.__sockets.get('http://127.0.0.1:47656')?.open, true, 'focus change discovers secondary instance 47656');
  const countAfterFirstFocus = probedUrls.length;
  onFocusChanged.emit(6);
  await new Promise(r => globalThis.setTimeout(r, 20));
  assert.equal(probedUrls.length, countAfterFirstFocus, 'immediate duplicate onFocusChanged must be throttled (>= 3s)');
});

test('worker reconciles trailing dismiss false-negative log with final post-action observe() overlay state', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const mkDismissHarness = ({ pollOverlay, finalOverlay }) => {
    return createHarness({
      onCdp: async (method, params) => {
        if (method === 'Runtime.evaluate') {
          const expr = String(params?.expression || '');
          if (expr.includes('__novaBrowser.overlayState()')) {
            return { result: { value: pollOverlay } };
          }
          if (expr.includes('__novaBrowser.observe(')) {
            return {
              result: {
                value: {
                  url: 'https://example.com',
                  title: 'Example',
                  readyState: 'complete',
                  viewport: [1280, 800, 1],
                  scroll: [0, 0, 1280, 800],
                  cursor: [240, 120],
                  items: [],
                  text: 'hello',
                  observeMs: 2,
                  ...(finalOverlay ? { overlay: finalOverlay } : {}),
                },
              },
            };
          }
        }
        return undefined;
      },
    });
  };

  const regionPoll = { open: true, kind: 'popover', rect: [300, 140, 420, 300], outsidePoint: [1080, 320] };

  // 1. click + dismiss where overlay finishes unmounting right before observe() -> reconciled!
  const h1 = mkDismissHarness({ pollOverlay: regionPoll, finalOverlay: undefined });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h1.scope);
  const tag1 = (await h1.scope.__exec('tabs', {})).tabs[0].tag;
  const r1 = await h1.scope.__exec('act', {
    tabTag: tag1,
    steps: [{ op: 'click', id: 131 }, { op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r1.ok, true);
  assert.equal(r1.dismissed, true, 'settled popover close must reconcile dismissed flag to true');
  assert.equal(r1.actions[1], 'dismissed overlay (settled after transition)');

  // 2. dismiss + trailing wait -> still reconciled!
  const h2 = mkDismissHarness({ pollOverlay: regionPoll, finalOverlay: undefined });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h2.scope);
  const tag2 = (await h2.scope.__exec('tabs', {})).tabs[0].tag;
  const r2 = await h2.scope.__exec('act', {
    tabTag: tag2,
    steps: [{ op: 'dismiss' }, { op: 'wait', ms: 30 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r2.dismissed, true);
  assert.equal(r2.actions[0], 'dismissed overlay (settled after transition)');

  // 3. dismiss followed by non-wait click -> MUST NOT reconcile earlier dismiss!
  const h3 = mkDismissHarness({ pollOverlay: regionPoll, finalOverlay: undefined });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h3.scope);
  const tag3 = (await h3.scope.__exec('tabs', {})).tabs[0].tag;
  const r3 = await h3.scope.__exec('act', {
    tabTag: tag3,
    steps: [{ op: 'dismiss' }, { op: 'click', id: 131 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r3.dismissed, false);
  assert.match(r3.actions[0], /\(dismissed: false\)/);

  // 4. Same overlay still open in observe() -> MUST remain dismissed: false!
  const h4 = mkDismissHarness({ pollOverlay: regionPoll, finalOverlay: { kind: 'popover', rect: [300, 140, 420, 300] } });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h4.scope);
  const tag4 = (await h4.scope.__exec('tabs', {})).tabs[0].tag;
  const r4 = await h4.scope.__exec('act', {
    tabTag: tag4,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r4.dismissed, false);
  assert.match(r4.actions[0], /\(dismissed: false\)/);

  // 5. Target popover closed revealing underlying tooltip (different kind/rect) -> reconciled!
  const h5 = mkDismissHarness({ pollOverlay: regionPoll, finalOverlay: { kind: 'tooltip', rect: [958, 148, 450, 96] } });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h5.scope);
  const tag5 = (await h5.scope.__exec('tabs', {})).tabs[0].tag;
  const r5 = await h5.scope.__exec('act', {
    tabTag: tag5,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r5.dismissed, true);
  assert.equal(r5.actions[0], 'dismissed overlay (settled after transition)');

  // 6. No overlay detected before dismiss (wasOpen=false) and no safeBlankPoint -> MUST NOT falsely reconcile!
  const h6 = mkDismissHarness({ pollOverlay: { open: false, safeBlankPoint: null }, finalOverlay: undefined });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h6.scope);
  const tag6 = (await h6.scope.__exec('tabs', {})).tabs[0].tag;
  const r6 = await h6.scope.__exec('act', {
    tabTag: tag6,
    steps: [{ op: 'dismiss' }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r6.dismissed, false);
  assert.match(r6.actions[0], /\(dismissed: false\)/);
});

test('findOverlayClosePoint recognizes sole unlabeled top-right close SVG/i on passive tooltips while excluding info icons and interactive popovers', async () => {
  // 1. Reproduce 222.zip L26: passive black info tooltip [958, 148, 450, 96] with unlabeled inline <svg>
  //    at @(1386, 171) (22px from right, 23px from top) AND NO cursor:pointer (delegated click handler)
  const dom1 = createSpatialDom(1440, 900);
  dom1.body.append(dom1.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tip1 = dom1.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  tip1.append(dom1.makeEl('DIV', { text: 'It shows aggregated value below across selected filters.', rect: [974, 164, 380, 60] }));
  const unlabeledSvg = dom1.makeEl('svg', { rect: [1378, 163, 16, 16], style: { cursor: 'default' } });
  unlabeledSvg.append(dom1.makeEl('desc', { text: 'Created with Sketch', rect: [1378, 163, 16, 16] }));
  tip1.append(unlabeledSvg);
  dom1.body.append(tip1);
  const rt1 = await bootPageRuntime(dom1);
  const st1 = rt1.overlayState();
  assert.equal(st1.open, true);
  assert.equal(st1.kind, 'tooltip');
  assert.deepEqual(Array.from(st1.closePoint || []), [1386, 171], 'sole unlabeled top-right <svg> in passive tooltip must resolve as closePoint');

  // 2. Non-role passive dark banner with cursor:pointer unlabeled <i> icon and Sketch <desc> SVG wrapper
  const dom2 = createSpatialDom(1440, 900);
  dom2.body.append(dom2.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tip2 = dom2.makeEl('DIV', {
    className: 'info-banner',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  tip2.append(
    dom2.makeEl('SPAN', { text: 'Aggregated metric note.', rect: [974, 164, 340, 32] }),
    dom2.makeEl('I', { rect: [1378, 163, 16, 16], style: { cursor: 'pointer' } }),
  );
  dom2.body.append(tip2);
  const rt2 = await bootPageRuntime(dom2);
  assert.deepEqual(Array.from(rt2.overlayState().closePoint || []), [1386, 171], 'sole unlabeled top-right <i> in passive tooltip must resolve as closePoint');

  // 3. Negative: info/help/question icons (direct or wrapped in tight info-hint span) MUST be excluded!
  for (const attrs of [
    { className: 'icon-info' },
    { attrs: { 'aria-label': 'help' } },
    { attrs: { 'data-icon': 'question-circle' } },
  ]) {
    const domInfo = createSpatialDom(1440, 900);
    domInfo.body.append(domInfo.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
    const tipInfo = domInfo.makeEl('DIV', {
      role: 'tooltip',
      rect: [958, 148, 450, 96],
      style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
    });
    tipInfo.append(
      domInfo.makeEl('SPAN', { text: 'Metric note.', rect: [974, 164, 300, 32] }),
      domInfo.makeEl('svg', { ...attrs, rect: [1378, 163, 16, 16], style: { cursor: 'pointer' } }),
    );
    domInfo.body.append(tipInfo);
    const rtInfo = await bootPageRuntime(domInfo);
    assert.equal(rtInfo.overlayState().closePoint ?? null, null, `info/help/question icon must be excluded: ${JSON.stringify(attrs)}`);
  }

  // 3b. Negative: tight wrapper carrying info hint around completely unlabeled <svg>
  const domWrapInfo = createSpatialDom(1440, 900);
  domWrapInfo.body.append(domWrapInfo.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tipWrapInfo = domWrapInfo.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  const infoWrap = domWrapInfo.makeEl('SPAN', { attrs: { 'aria-label': 'More info' }, rect: [1376, 161, 20, 20], style: { cursor: 'pointer' } });
  infoWrap.append(domWrapInfo.makeEl('svg', { rect: [1378, 163, 16, 16] }));
  tipWrapInfo.append(domWrapInfo.makeEl('SPAN', { text: 'Metric note.', rect: [974, 164, 300, 32] }), infoWrap);
  domWrapInfo.body.append(tipWrapInfo);
  assert.equal((await bootPageRuntime(domWrapInfo)).overlayState().closePoint ?? null, null, 'unlabeled <svg> inside tight info wrapper must be excluded');

  // 4. Negative: 2 separate unlabeled top-right <svg> icons in passive tooltip -> strictly excluded (ambiguous)!
  const domTwo = createSpatialDom(1440, 900);
  domTwo.body.append(domTwo.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tipTwo = domTwo.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  tipTwo.append(
    domTwo.makeEl('SPAN', { text: 'Metric note.', rect: [974, 164, 300, 32] }),
    domTwo.makeEl('svg', { rect: [1368, 163, 12, 12], style: { cursor: 'pointer' } }),
    domTwo.makeEl('svg', { rect: [1386, 163, 12, 12], style: { cursor: 'pointer' } }),
  );
  domTwo.body.append(tipTwo);
  assert.equal((await bootPageRuntime(domTwo)).overlayState().closePoint ?? null, null, 'multiple unlabeled corner icons must NOT guess closePoint');

  // 5. Negative: unlabeled <svg> beyond 40px from right edge (right - cx = 48) -> excluded!
  const domFar = createSpatialDom(1440, 900);
  domFar.body.append(domFar.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tipFar = domFar.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  tipFar.append(
    domFar.makeEl('SPAN', { text: 'Metric note.', rect: [974, 164, 300, 32] }),
    domFar.makeEl('svg', { rect: [1352, 163, 16, 16], style: { cursor: 'pointer' } }),
  );
  domFar.body.append(tipFar);
  assert.equal((await bootPageRuntime(domFar)).overlayState().closePoint ?? null, null, 'unlabeled icon > 40px from right edge must be excluded');

  // 6. Negative: interactive popover (tier=1) AND role=tooltip with action link (interactiveCount=1) MUST exclude unlabeled top-right <svg>!
  const domInter = createSpatialDom(1440, 900);
  domInter.body.append(domInter.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const pop = domInter.makeEl('DIV', {
    className: 'ant-popover',
    rect: [958, 148, 450, 220],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#fff', boxShadow: '0 6px 18px rgba(0,0,0,.18)' },
  });
  pop.append(
    domInter.makeEl('BUTTON', { text: 'Apply', rect: [974, 320, 80, 32] }),
    domInter.makeEl('svg', { rect: [1378, 163, 16, 16], style: { cursor: 'pointer' } }),
  );
  domInter.body.append(pop);
  assert.equal((await bootPageRuntime(domInter)).overlayState().closePoint ?? null, null, 'interactive popover must NOT use unlabeled passive corner icon fallback');

  const domTipLink = createSpatialDom(1440, 900);
  domTipLink.body.append(domTipLink.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tipLink = domTipLink.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  tipLink.append(
    domTipLink.makeEl('A', { text: 'Learn more', attrs: { href: 'https://example.com/docs' }, rect: [974, 200, 90, 20] }),
    domTipLink.makeEl('svg', { rect: [1378, 163, 16, 16], style: { cursor: 'pointer' } }),
  );
  domTipLink.body.append(tipLink);
  assert.equal((await bootPageRuntime(domTipLink)).overlayState().closePoint ?? null, null, 'tooltip with interactive action link (interactiveCount > 0) must NOT use passive fallback');

  // 7. Nested wrapper `<span style="cursor:pointer"><button><svg/></button></span>` picks inner button via fallback!
  const domNested = createSpatialDom(1440, 900);
  domNested.body.append(domNested.makeEl('MAIN', { rect: [0, 0, 1440, 900], style: { backgroundColor: '#fff' } }));
  const tipNested = domNested.makeEl('DIV', {
    role: 'tooltip',
    rect: [958, 148, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: '#111827', boxShadow: '0 6px 18px rgba(0,0,0,.25)' },
  });
  const outerSpan = domNested.makeEl('SPAN', { rect: [1374, 159, 24, 24], style: { cursor: 'pointer' } });
  const innerBtn = domNested.makeEl('BUTTON', { rect: [1376, 161, 20, 20] });
  innerBtn.append(domNested.makeEl('svg', { rect: [1378, 163, 16, 16] }));
  outerSpan.append(innerBtn);
  tipNested.append(domNested.makeEl('SPAN', { text: 'Nested note.', rect: [974, 164, 300, 32] }), outerSpan);
  domNested.body.append(tipNested);
  assert.deepEqual(Array.from((await bootPageRuntime(domNested)).overlayState().closePoint || []), [1386, 171], 'nested span>button>svg close icon must fall back to clickable inner button');
});

test('v0.2.24 manifest + status fallback, about:blank open parity, and hello reloadedFor 120s TTL + clear on !newer', async () => {
  const manifest = JSON.parse(await readFile(new URL('./manifest.json', import.meta.url), 'utf8'));
  assert.equal(manifest.version, '0.2.24');

  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  let reloadCount = 0;
  const localStore = {};
  let wsInstance = null;
  let nowMs = 1_000_000;
  const FakeDate = Object.assign(function (...a) { return new Date(...a); }, {
    now: () => nowMs,
    parse: Date.parse,
    UTC: Date.UTC,
  });
  FakeDate.prototype = Date.prototype;

  class HelloWS {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      wsInstance = this;
      setTimeout(() => this.onopen?.(), 5);
    }
    send() {}
    close() { this.readyState = 3; this.onclose?.(); }
  }
  HelloWS.OPEN = 1;

  let myVer = '0.2.19';
  const { scope, chrome } = createHarness({
    WebSocket: HelloWS,
    fetch: async url => {
      if (url === 'http://127.0.0.1:47653/health') return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.24' }) };
      throw new TypeError('refused');
    },
  });
  scope.Date = FakeDate;
  chrome.runtime.getManifest = () => (myVer ? { version: myVer } : {});
  chrome.runtime.reload = () => { reloadCount++; };
  chrome.storage.local = {
    get: async key => {
      if (typeof key === 'string') return key in localStore ? { [key]: localStore[key] } : {};
      if (Array.isArray(key)) {
        const out = {};
        for (const k of key) if (k in localStore) out[k] = localStore[k];
        return out;
      }
      return { ...localStore };
    },
    set: async obj => { Object.assign(localStore, obj); },
    remove: async key => { delete localStore[key]; },
  };

  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  await new Promise(r => globalThis.setTimeout(r, 30));

  // 1. Fallback status version when getManifest() omits version is 0.2.24, and open("about:blank" / "ABOUT:BLANK") works!
  myVer = '';
  const stFallback = await scope.__exec('status', {});
  assert.equal(stFallback.version, '0.2.24');
  const blank1 = await scope.__exec('open', { url: 'about:blank' });
  assert.ok(blank1.tabTag, 'open(about:blank) must succeed');
  const blank2 = await scope.__exec('open', { url: 'ABOUT:BLANK' });
  assert.ok(blank2.tabTag, 'open(ABOUT:BLANK) must succeed case-insensitively');

  // 2. First hello with newer version (0.2.19 -> 0.2.24) stores { from, to, at } and reloads once!
  myVer = '0.2.19';
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'hello', version: '0.2.24', binaryFrames: true }) });
  assert.equal(reloadCount, 1);
  assert.deepEqual({ ...localStore.reloadedFor }, { from: '0.2.19', to: '0.2.24', at: 1_000_000 });

  // 3. Immediate reconnect within 120s TTL (e.g. custom-path unpacked extension still at 0.2.19) does NOT loop!
  nowMs += 500;
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'hello', version: '0.2.24', binaryFrames: true }) });
  assert.equal(reloadCount, 1, 'must suppress duplicate reload within 120s TTL');

  // 4. After 120_000ms TTL expires, reload is allowed again!
  nowMs += 120_000;
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'hello', version: '0.2.24', binaryFrames: true }) });
  assert.equal(reloadCount, 2, 'must re-allow reload after 120s TTL expires');

  // 5. Connecting when !newer(msg.version, myVer) clears reloadedFor so branch switches never permanently lock out reload!
  myVer = '0.2.24';
  await wsInstance.onmessage({ data: JSON.stringify({ type: 'hello', version: '0.2.24', binaryFrames: true }) });
  assert.equal(localStore.reloadedFor ?? null, null, 'reloadedFor must be cleared when !newer(msg.version, myVer)');
});

test('WS discover push, 1500ms secondary probe + 3rd-tick full sweep, 1500ms reconnect cap, and MV3 offline keepalive/tab-wake', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const livePorts = new Set([47653]);
  const probedPorts = [];
  const wsByPort = new Map();
  const scheduledDelays = [];
  let platformInfoCalls = 0;
  let nowMs = 5_000_000;
  const FakeDate = Object.assign(function (...a) { return new Date(...a); }, {
    now: () => nowMs,
    parse: Date.parse,
    UTC: Date.UTC,
  });
  FakeDate.prototype = Date.prototype;

  const onCreated = event();
  const onActivated = event();
  const onFocusChanged = event();

  class ProbeWS {
    constructor(url) {
      this.url = url;
      this.port = Number(/:(\d+)\/ws/.exec(url)?.[1] || 0);
      this.readyState = 1;
      wsByPort.set(this.port, this);
      setTimeout(() => { if (this.readyState === 1) this.onopen?.(); }, 5);
    }
    send() {}
    close() {
      if (this.readyState === 3) return;
      this.readyState = 3;
      this.onclose?.();
    }
  }
  ProbeWS.OPEN = 1;

  const { scope, chrome } = createHarness({
    WebSocket: ProbeWS,
    tabs: { onCreated, onActivated },
    windows: { onFocusChanged },
    fetch: async url => {
      const p = Number(/:(\d+)\/health/.exec(url)?.[1] || 0);
      probedPorts.push(p);
      if (livePorts.has(p)) return { ok: true, json: async () => ({ ok: true, app: 'nova', version: '0.2.20' }) };
      throw new TypeError('refused');
    },
  });
  scope.Date = FakeDate;
  scope.setTimeout = (fn, ms, ...args) => {
    scheduledDelays.push(ms);
    return setTimeout(fn, ms, ...args);
  };
  chrome.runtime.getPlatformInfo = async () => { platformInfoCalls++; return { os: 'win' }; };

  runInNewContext(
    src + '\nglobalThis.__sockets = sockets; globalThis.__probeSecondary = probeSecondaryPorts; globalThis.__scheduleReconnect = scheduleReconnect; globalThis.__knownHostPorts = knownHostPorts; globalThis.__connectPort = connectPort; globalThis.__intervalMs = SECONDARY_PROBE_INTERVAL_MS;',
    scope,
  );
  await new Promise(r => globalThis.setTimeout(r, 35));

  assert.equal(scope.__intervalMs, 1500, 'SECONDARY_PROBE_INTERVAL_MS must be 1500ms');
  assert.equal(scope.__sockets.get('http://127.0.0.1:47653')?.open, true);

  // 1. Sibling WS {"type":"discover","port":47654} connects to 47654 immediately (<15ms)!
  livePorts.add(47654);
  probedPorts.length = 0;
  await wsByPort.get(47653).onmessage({ data: JSON.stringify({ type: 'discover', port: 47654 }) });
  await new Promise(r => globalThis.setTimeout(r, 30));
  assert.deepEqual(probedPorts, [47654], 'targeted discover must probe only port 47654');
  assert.equal(scope.__sockets.get('http://127.0.0.1:47654')?.open, true);

  // 2. probeSecondaryPorts(): ticks 1 & 2 probe lowest unconnected ports (47655, 47656); 3rd tick sweeps full range!
  probedPorts.length = 0;
  scope.__probeSecondary();
  await new Promise(r => globalThis.setTimeout(r, 20));
  assert.deepEqual(probedPorts, [47655, 47656], 'tick 1 probes lowest unconnected ports');
  probedPorts.length = 0;
  scope.__probeSecondary();
  await new Promise(r => globalThis.setTimeout(r, 20));
  assert.deepEqual(probedPorts, [47655, 47656], 'tick 2 probes lowest unconnected ports');
  probedPorts.length = 0;
  scope.__probeSecondary();
  await new Promise(r => globalThis.setTimeout(r, 20));
  assert.deepEqual(probedPorts, [47655, 47656, 47657, 47658, 47659, 47660, 47661, 47662], '3rd tick (4500ms) sweeps all unconnected ports');

  // 3. scheduleReconnect caps max delay at 1500ms for PORT_MIN and active knownHostPorts, 6000ms for never-seen offline secondary!
  livePorts.clear();
  wsByPort.get(47653).close();
  wsByPort.get(47654).close();
  assert.equal(scope.__sockets.size, 0);

  scheduledDelays.length = 0;
  scope.__scheduleReconnect(47653, 5);
  assert.equal(scheduledDelays.at(-1), 1500, 'PORT_MIN max reconnect delay must cap at 1500ms');

  scheduledDelays.length = 0;
  scope.__knownHostPorts.set(47654, nowMs);
  scope.__scheduleReconnect(47654, 5);
  assert.equal(scheduledDelays.at(-1), 1500, 'active knownHostPort max reconnect delay must cap at 1500ms');

  scheduledDelays.length = 0;
  scope.__scheduleReconnect(47658, 5);
  assert.equal(scheduledDelays.at(-1), 6000, 'never-seen offline secondary port backs off to 6000ms');

  // 4. Offline probes throttle chrome.runtime.getPlatformInfo() every 20_000ms, and maybeDiscoverOffline() wakes on tab events independently of focus!
  const beforeKeepalive = platformInfoCalls;
  nowMs += 20_500;
  await scope.__connectPort(47653, 1);
  assert.equal(platformInfoCalls, beforeKeepalive + 1, 'offline probe after 20s must call getPlatformInfo to reset MV3 30s SW idle timer');
  nowMs += 5_000;
  await scope.__connectPort(47653, 2);
  assert.equal(platformInfoCalls, beforeKeepalive + 1, 'offline keepalive must throttle within 20_000ms');

  // Trigger focus first -> must NOT throttle maybeDiscoverOffline() (independent timestamp)!
  nowMs += 4_000;
  onFocusChanged.emit(5);
  await new Promise(r => globalThis.setTimeout(r, 25));
  probedPorts.length = 0;
  livePorts.add(47654);
  onActivated.emit({ tabId: 11, windowId: 5 });
  await new Promise(r => globalThis.setTimeout(r, 30));
  assert.ok(probedPorts.includes(47654), 'tabs.onActivated while offline must trigger maybeDiscoverOffline even right after onFocusChanged');
  assert.equal(scope.__sockets.get('http://127.0.0.1:47654')?.open, true);
});

test('persists model (clientId, next, tabs) across chrome.runtime.reload() and validates URLs on browser restart (onStartup)', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const localStore = {};
  let sessionStore = {};
  let liveTabs = [
    { id: 11, windowId: 5, url: 'https://databrain.example/us', title: 'US Data', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 5, url: 'https://docs.example/api', title: 'API Docs', active: false, status: 'complete', groupId: -1, incognito: false },
  ];

  const makeBoot = () => {
    const h = createHarness({
      tabs: {
        query: async () => liveTabs.map(t => ({ ...t })),
        get: async id => ({ ...liveTabs.find(t => t.id === id) }),
      },
    });
    h.chrome.storage.session = {
      get: async keys => {
        const list = Array.isArray(keys) ? keys : [keys];
        const out = {};
        for (const k of list) if (k in sessionStore) out[k] = structuredClone(sessionStore[k]);
        return out;
      },
      set: async obj => { Object.assign(sessionStore, structuredClone(obj)); },
    };
    h.chrome.storage.local = {
      get: async keys => {
        const list = Array.isArray(keys) ? keys : [keys];
        const out = {};
        for (const k of list) if (k in localStore) out[k] = structuredClone(localStore[k]);
        return out;
      },
      set: async obj => { Object.assign(localStore, structuredClone(obj)); },
    };
    return h;
  };

  // 1. Initial session assigns C1-<id8> & C2-<id8> and mirrors novaClientId + novaModel to storage.local!
  const boot1 = makeBoot();
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', boot1.scope);
  const inv1 = await boot1.scope.__exec('tabs', {});
  assert.equal(inv1.tabs.length, 2);
  const [tag1, tag2] = inv1.tabs.map(t => t.tag);
  const suffix1 = tag1.split('-')[1];
  assert.equal(tag1, `C1-${suffix1}`);
  assert.equal(tag2, `C2-${suffix1}`);
  assert.ok(localStore.novaClientId?.replaceAll('-', '').startsWith(suffix1));
  assert.equal(localStore.novaModel?.next, 3);
  assert.equal(localStore.novaModel?.tabs['11']?.tag, tag1);
  assert.equal(localStore.novaModel?.tabs['11']?.url, 'https://databrain.example/us');

  // 2. Extension reload (`chrome.runtime.reload()`): `storage.session` is wiped, `onStartup` does NOT fire!
  //    Even if tab 11 navigated in the meantime, `tab.id` is unchanged so `C1-...` & `C2-...` & `next=3` restore directly!
  sessionStore = {};
  liveTabs[0].url = 'https://databrain.example/us?granularity=month';
  const bootReload = makeBoot();
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', bootReload.scope);
  const invReload = await bootReload.scope.__exec('tabs', {});
  assert.deepEqual(
    invReload.tabs.map(t => t.tag),
    [tag1, tag2],
    'extension reload (!browserStartedUp) must preserve exact C1/C2 tags and clientId',
  );

  // Opening a 3rd tab after reload continues seamlessly at C3-<same-suffix>!
  liveTabs.push({ id: 13, windowId: 5, url: 'https://extra.example/', title: 'Extra', active: false, status: 'complete', groupId: -1, incognito: false });
  const invReload2 = await bootReload.scope.__exec('tabs', {});
  assert.equal(invReload2.tabs[2].tag, `C3-${suffix1}`);

  // 3. Full browser restart (`chrome.runtime.onStartup` fires, `storage.session` wiped):
  //    - `clientId` is preserved;
  //    - tab 12 still has matching `https://docs.example/api` -> keeps `C2-<suffix>`;
  //    - tab 11 was reused by Chrome for a DIFFERENT URL (`https://news.example/`) -> MUST NOT inherit `C1-<suffix>`, gets `C4-<suffix>`!
  sessionStore = {};
  liveTabs = [
    { id: 11, windowId: 5, url: 'https://news.example/', title: 'News', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 5, url: 'https://docs.example/api', title: 'API Docs', active: false, status: 'complete', groupId: -1, incognito: false },
  ];
  const bootRestart = makeBoot();
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', bootRestart.scope);
  // Wait for initial `ready()` (before `onStartup`) to restore from `local`, then fire `onStartup`
  // and IMMEDIATELY call `tabs` (0ms delay!) to verify `loading` serializes reconciliation without race!
  await new Promise(r => globalThis.setTimeout(r, 15));
  bootRestart.chrome.runtime.onStartup.emit();
  const invRestart = await bootRestart.scope.__exec('tabs', {});
  const byId = Object.fromEntries(invRestart.tabs.map(t => [t.url, t.tag]));
  assert.equal(byId['https://docs.example/api'], tag2, 'matching URL on browser restart keeps saved tag');
  assert.equal(byId['https://news.example/'], `C4-${suffix1}`, 'different URL on browser restart must get fresh tag with same clientId');
});

test('never persists incognito tab URLs to chrome.storage.local while preserving tags across reload and normal URLs for onStartup', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const localStore = {};
  const localWrites = [];
  let sessionStore = {};
  let liveTabs = [
    { id: 11, windowId: 5, url: 'https://public.example/home', title: 'Public', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 6, url: 'https://secret.example/private?token=xyz', title: 'Secret', active: true, status: 'complete', groupId: -1, incognito: true },
  ];

  const makeBoot = (extraOverrides = {}) => {
    const h = createHarness({
      tabs: {
        query: async () => liveTabs.map(t => ({ ...t })),
        get: async id => {
          const found = liveTabs.find(t => t.id === id);
          if (!found) throw Error('missing');
          return { ...found };
        },
        ...extraOverrides.tabs,
      },
      windows: extraOverrides.windows,
    });
    h.chrome.storage.session = {
      get: async keys => {
        const list = Array.isArray(keys) ? keys : [keys];
        const out = {};
        for (const k of list) if (k in sessionStore) out[k] = structuredClone(sessionStore[k]);
        return out;
      },
      set: async obj => { Object.assign(sessionStore, structuredClone(obj)); },
    };
    h.chrome.storage.local = {
      get: async keys => {
        const list = Array.isArray(keys) ? keys : [keys];
        const out = {};
        for (const k of list) if (k in localStore) out[k] = structuredClone(localStore[k]);
        return out;
      },
      set: async obj => {
        localWrites.push(structuredClone(obj));
        Object.assign(localStore, structuredClone(obj));
      },
    };
    return h;
  };

  // 1. inventory() keeps full URL in session storage, strips incognito URL in storage.local.
  const boot1 = makeBoot({
    windows: {
      create: async props => ({
        id: 7,
        incognito: Boolean(props.incognito),
        tabs: [{ id: 13, windowId: 7, url: props.url, title: 'Opened Secret', active: true, status: 'complete', groupId: -1, incognito: Boolean(props.incognito) }],
      }),
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__normalize = normalizeSavedTabs;', boot1.scope);
  const inv1 = await boot1.scope.__exec('tabs', {});
  const [normalTag, incogTag] = inv1.tabs.map(t => t.tag);
  assert.equal(sessionStore.model.tabs['12'].url, 'https://secret.example/private?token=xyz');
  assert.equal(sessionStore.model.tabs['12'].incognito, true);
  assert.deepEqual(localStore.novaModel.tabs['11'], { tag: normalTag, url: 'https://public.example/home' });
  assert.deepEqual(localStore.novaModel.tabs['12'], { tag: incogTag, url: '', incognito: true });

  // 2. Navigating the incognito tab via tabs.onUpdated keeps URL in session, never in storage.local.
  liveTabs[1].url = 'https://secret.example/account?s=2';
  boot1.chrome.tabs.onUpdated.emit(12, { url: 'https://secret.example/account?s=2' }, { ...liveTabs[1] });
  await new Promise(r => globalThis.setTimeout(r, 15));
  assert.equal(sessionStore.model.tabs['12'].url, 'https://secret.example/account?s=2');
  assert.deepEqual(localStore.novaModel.tabs['12'], { tag: incogTag, url: '', incognito: true });

  // 3. open({ incognito: true }) fallback registration (when chrome.tabs.query lags behind create) never leaks URL.
  const opened = await boot1.scope.__exec('open', { url: 'https://secret.example/opened-incog', incognito: true });
  assert.equal(sessionStore.model.tabs['13'].url, 'https://secret.example/opened-incog');
  assert.equal(sessionStore.model.tabs['13'].incognito, true);
  assert.deepEqual(localStore.novaModel.tabs['13'], { tag: opened.tabTag, url: '', incognito: true });
  // Ensure liveTabs includes tab 13 for reload test, or keep 11 & 12:
  liveTabs.push({ id: 13, windowId: 7, url: 'https://secret.example/opened-incog', title: 'Opened Secret', active: true, status: 'complete', groupId: -1, incognito: true });

  // 4. normalizeSavedTabs forces url: '' for incognito entries on local restore even if legacy/dirty local data held one.
  assert.deepEqual(
    JSON.parse(JSON.stringify(boot1.scope.__normalize({
      '11': { tag: normalTag, url: 'https://public.example/home', incognito: false },
      '12': { tag: incogTag, url: 'https://secret.example/dirty', incognito: true },
    }, { stripIncognitoUrls: true }))),
    {
      '11': { tag: normalTag, url: 'https://public.example/home' },
      '12': { tag: incogTag, url: '', incognito: true },
    },
  );
  // Dirty local restore clears url before inventory even runs.
  localStore.novaModel.tabs['12'].url = 'https://secret.example/dirty-on-disk';

  // 5. Extension reload (!browserStartedUp): incognito tabs retain exact tags by tab.id and disk URL stays ''.
  sessionStore = {};
  const bootReload = makeBoot();
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__ready = ready;', bootReload.scope);
  const restoredModel = await bootReload.scope.__ready();
  assert.equal(restoredModel.tabs['12'].url, '', 'local restore must force url="" when incognito === true');
  assert.equal(restoredModel.tabs['12'].incognito, true);
  const invReload = await bootReload.scope.__exec('tabs', {});
  assert.deepEqual(
    invReload.tabs.map(t => t.tag),
    [normalTag, incogTag, opened.tabTag],
    'incognito tabs must keep exact tags across extension reload',
  );
  assert.deepEqual(localStore.novaModel.tabs['12'], { tag: incogTag, url: '', incognito: true });
  assert.deepEqual(localStore.novaModel.tabs['13'], { tag: opened.tabTag, url: '', incognito: true });

  // Assert zero local storage writes ever contained any secret.example URL!
  assert.equal(
    JSON.stringify(localWrites).includes('secret.example'),
    false,
    'incognito URLs must never be written to chrome.storage.local',
  );

  // 6. Full browser restart (onStartup): non-incognito tab still restores its tag via URL matching,
  //    while an incognito tab opening a URL never reuses an old incognito (or normal) tag.
  sessionStore = {};
  liveTabs = [
    { id: 50, windowId: 9, url: 'https://public.example/home', title: 'Public', active: true, status: 'complete', groupId: -1, incognito: false },
    { id: 12, windowId: 10, url: 'https://public.example/home', title: 'Fresh Incog', active: true, status: 'complete', groupId: -1, incognito: true },
  ];
  const bootRestart = makeBoot();
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', bootRestart.scope);
  bootRestart.chrome.runtime.onStartup.emit();
  const invRestart = await bootRestart.scope.__exec('tabs', {});
  assert.equal(invRestart.tabs[0].tag, normalTag, 'non-incognito tab still keeps its URL for onStartup matching');
  assert.notEqual(invRestart.tabs[1].tag, incogTag, 'restarted incognito tab must not inherit prior incognito tag');
  assert.notEqual(invRestart.tabs[1].tag, normalTag, 'restarted incognito tab must not steal normal tab tag');
  assert.deepEqual(localStore.novaModel.tabs['12'], { tag: invRestart.tabs[1].tag, url: '', incognito: true });
});

test('page_runtime hasOpaqueContainers skips decorative/hidden/transparent/behind-Light-DOM containers on rich SPAs while keeping real opaque hosts', async () => {
  // 1. Ordinary SPA with rich Light DOM controls + every false-positive empty container pattern -> false!
  const domRich = createSpatialDom(1280, 800);
  for (let i = 0; i < 12; i++) {
    domRich.body.append(domRich.makeEl('BUTTON', { text: `Action ${i}`, rect: [20 + (i % 6) * 140, 20 + Math.floor(i / 6) * 50, 120, 36] }));
  }
  // Hidden / transparent / decorative / zero-area / scale(0) / behind-Light-DOM empty divs + chart canvas
  domRich.body.append(
    domRich.makeEl('DIV', { rect: [20, 180, 300, 120], style: { opacity: '0', backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [340, 180, 300, 120], style: { visibility: 'hidden', backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [660, 180, 300, 120], style: { pointerEvents: 'none', backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [20, 320, 300, 120], attrs: { 'aria-hidden': 'true' }, style: { backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [340, 320, 0, 120], style: { backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [360, 320, 300, 120], style: { transform: 'scale(0)', backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [680, 320, 300, 120], style: { zIndex: '-1', position: 'relative', backgroundColor: '#fff' } }),
    domRich.makeEl('DIV', { rect: [20, 460, 300, 120], style: { backgroundColor: 'rgba(0, 0, 0, 0)' } }), // transparent flex spacer
    domRich.makeEl('DIV', { className: 'chart-skeleton', rect: [340, 460, 300, 120], style: { backgroundColor: '#f3f4f6', borderTopWidth: '1px' } }),
    domRich.makeEl('DIV', { role: 'presentation', rect: [660, 460, 300, 120], style: { backgroundColor: '#fff', boxShadow: '0 2px 8px rgba(0,0,0,.1)' } }),
    domRich.makeEl('CANVAS', { rect: [20, 600, 600, 180] }), // ordinary dashboard chart canvas
    // Empty div positioned BEHIND a visible Light DOM panel
    domRich.makeEl('DIV', { id: 'behind-bg', rect: [700, 600, 300, 120], style: { backgroundColor: '#fff', borderTopWidth: '1px', zIndex: '1' } }),
    domRich.makeEl('DIV', { text: 'Visible Table Header', rect: [700, 600, 300, 120], style: { backgroundColor: '#fff', zIndex: '5' } }),
  );
  const rtRich = await bootPageRuntime(domRich);
  const obsRich = rtRich.observe({ scope: 'viewport' });
  assert.equal(obsRich.hasOpaqueContainers, false, 'rich SPA with decorative/hidden/transparent/behind containers must not trigger AXTree walk');
  // Even when a narrow `query` filters out all returned items, unfiltered Light DOM count prevents false trigger!
  const obsRichFiltered = rtRich.observe({ scope: 'viewport', query: 'no-such-button' });
  assert.equal(obsRichFiltered.hasOpaqueContainers, false, 'filtered query on rich SPA must not falsely set hasOpaqueContainers');

  // 2. Custom Web Component / Flutter glass pane (even on a rich SPA) -> true!
  const domCustom = createSpatialDom(1280, 800);
  for (let i = 0; i < 12; i++) {
    domCustom.body.append(domCustom.makeEl('BUTTON', { text: `Btn ${i}`, rect: [20 + i * 90, 20, 80, 32] }));
  }
  domCustom.body.append(domCustom.makeEl('FLT-GLASS-PANE', { rect: [40, 120, 400, 300] }));
  const rtCustom = await bootPageRuntime(domCustom);
  assert.equal(rtCustom.observe({ scope: 'viewport' }).hasOpaqueContainers, true, 'visible custom element without open shadowRoot must trigger');

  // 3. Hidden custom element (opacity: 0 / pointer-events: none) -> false!
  const domHiddenCustom = createSpatialDom(1280, 800);
  domHiddenCustom.body.append(domHiddenCustom.makeEl('MY-WIDGET', { rect: [40, 120, 400, 300], style: { opacity: '0' } }));
  const rtHiddenCustom = await bootPageRuntime(domHiddenCustom);
  assert.equal(rtHiddenCustom.observe({ scope: 'viewport' }).hasOpaqueContainers, false, 'opacity:0 custom element must not trigger');

  // 4. Sparse page with visible exposed closed-shadow <div> host -> true!
  const domSparse = createSpatialDom(1280, 800);
  domSparse.body.append(domSparse.makeEl('DIV', { id: 'closed-shadow-host', rect: [100, 100, 360, 180] }));
  const rtSparse = await bootPageRuntime(domSparse);
  assert.equal(rtSparse.observe({ scope: 'viewport' }).hasOpaqueContainers, true, 'sparse page exposed closed-shadow host div must trigger');

  // 5. Explicit widget container (`role="application"` / `tabindex="0"`) on rich SPA -> true!
  const domWidget = createSpatialDom(1280, 800);
  for (let i = 0; i < 12; i++) {
    domWidget.body.append(domWidget.makeEl('BUTTON', { text: `B ${i}`, rect: [20 + i * 90, 20, 80, 32] }));
  }
  domWidget.body.append(domWidget.makeEl('DIV', { role: 'application', rect: [100, 140, 320, 160] }));
  const rtWidget = await bootPageRuntime(domWidget);
  assert.equal(rtWidget.observe({ scope: 'viewport' }).hasOpaqueContainers, true, 'empty visible role=application widget must trigger');

  // 6. Pure canvas/WebGL page (0 non-canvas Light DOM items) -> true!
  const domCanvas = createSpatialDom(1280, 800);
  domCanvas.body.append(domCanvas.makeEl('CANVAS', { rect: [0, 0, 1024, 640] }));
  const rtCanvas = await bootPageRuntime(domCanvas);
  assert.equal(rtCanvas.observe({ scope: 'viewport' }).hasOpaqueContainers, true, 'pure canvas app must trigger');
});

test('page_runtime indexes >=8px cursor:pointer sort-arrow glyphs and SVG icons without indexing decorative static text', async () => {
  const dom = createSpatialDom(1280, 800);

  // Header 1: static <th> with 10x12 clickable `↓` arrow inside parentheses: `Downloads ( ↓ )`
  const th1 = dom.makeEl('TH', { text: 'Downloads ( )', rect: [420, 320, 160, 28] });
  const arrow1 = dom.makeEl('SPAN', { text: '↓', rect: [551, 328, 10, 12], style: { cursor: 'pointer' } });
  th1.append(arrow1);

  // Header 2: wide cursor:pointer header <div> containing a small `( ↓ )` span (11x12)
  const hdr2 = dom.makeEl('DIV', { text: 'Revenue', rect: [600, 320, 160, 28], style: { cursor: 'pointer' } });
  const arrow2 = dom.makeEl('SPAN', { text: '( ↓ )', rect: [720, 328, 11, 12], style: { cursor: 'pointer' } });
  hdr2.append(arrow2);

  // Header 3: 8x10 cursor:pointer inline <svg> sort icon
  const th3 = dom.makeEl('TH', { text: 'Rating', rect: [780, 320, 120, 28] });
  const svgIcon = dom.makeEl('svg', { className: 'sort-desc', rect: [860, 329, 8, 10], style: { cursor: 'pointer' } });
  th3.append(svgIcon);

  // Decorative static arrow (`cursor: default`) and tiny 9x9 non-arrow bullet (`cursor: pointer`) inside wide row
  const staticSpan = dom.makeEl('SPAN', { text: '↓', rect: [200, 328, 10, 12], style: { cursor: 'default' } });
  const wideRow = dom.makeEl('DIV', { text: 'Item', rect: [20, 400, 160, 28], style: { cursor: 'pointer' } });
  const tinyBullet = dom.makeEl('I', { text: '•', rect: [30, 409, 9, 9], style: { cursor: 'pointer' } });
  wideRow.append(tinyBullet);

  dom.body.append(th1, hdr2, th3, staticSpan, wideRow);
  const rt = await bootPageRuntime(dom);
  const { items } = rt.observe({ scope: 'viewport' });

  const dlSort = items.find(it => it.x === 556 && it.y === 334);
  assert.ok(dlSort, `10x12 clickable ↓ sort icon must be indexed, got: ${JSON.stringify(items)}`);
  assert.equal(dlSort.name, 'Downloads ↓');

  const revSort = items.find(it => it.x === 726 && it.y === 334);
  assert.ok(revSort, `11x12 clickable ( ↓ ) inside wide pointer header must be indexed, got: ${JSON.stringify(items)}`);
  assert.equal(revSort.name, 'Revenue ↓');

  const svgSort = items.find(it => it.x === 864 && it.y === 334);
  assert.ok(svgSort, `8x10 clickable SVG sort icon must be indexed, got: ${JSON.stringify(items)}`);
  assert.equal(svgSort.name, 'Rating ↓');

  assert.equal(items.some(it => it.x === 205 && it.y === 334), false, 'decorative static ↓ without cursor:pointer must NOT be indexed');
  assert.equal(items.some(it => it.x === 35 && it.y === 414), false, 'tiny 9x9 non-arrow bullet inside wide pointer container must NOT be indexed');
});

test('worker fallbackAxItems drops hidden/clipped/scaled/occluded ghost AX nodes while keeping visible closed-shadow & opaque-host nodes', async () => {
  const dom = createSpatialDom(1280, 800);

  // Visible active table header that occludes ghost nodes sitting beneath it at (445, 332)
  const activeHeader = dom.makeEl('TH', { text: 'Downloads', rect: [400, 310, 240, 44], style: { position: 'relative', zIndex: '10', backgroundColor: '#fff' } });
  dom.body.append(activeHeader);

  // Ghost 1: opacity: 0 hidden filter drawer -> radio "Excluding Store Fees"
  const opacityDrawer = dom.makeEl('DIV', { rect: [40, 200, 300, 120], style: { opacity: '0' } });
  const ghostOpacity = dom.makeEl('INPUT', { type: 'radio', rect: [50, 220, 120, 24] });
  opacityDrawer.append(ghostOpacity);
  dom.body.append(opacityDrawer);

  // Ghost 2: visibility: hidden textbox
  const ghostVis = dom.makeEl('INPUT', { type: 'text', rect: [50, 260, 120, 28], style: { visibility: 'hidden' } });
  dom.body.append(ghostVis);

  // Ghost 3: collapsed panel (max-height: 0; height: 0; overflow: hidden) -> textbox "Select date"
  const collapsedPanel = dom.makeEl('DIV', { rect: [40, 310, 260, 0], style: { overflow: 'hidden', overflowY: 'hidden' } });
  const ghostCollapsed = dom.makeEl('INPUT', { type: 'text', rect: [50, 315, 140, 28] });
  collapsedPanel.append(ghostCollapsed);
  dom.body.append(collapsedPanel);

  // Ghost 4: scrolled away outside overflow-y: auto container
  const scroller = dom.makeEl('DIV', { rect: [40, 380, 260, 100], style: { overflowY: 'auto' } });
  const ghostScrolled = dom.makeEl('BUTTON', { text: 'Scrolled Away', rect: [50, 520, 120, 30] });
  scroller.append(ghostScrolled);
  dom.body.append(scroller);

  // Ghost 5: transform: matrix(0, 0, 0, 0, 0, 0) (computed scale(0))
  const ghostScale = dom.makeEl('BUTTON', { text: 'Scaled Zero', rect: [50, 580, 120, 30], style: { transform: 'matrix(0, 0, 0, 0, 0, 0)' } });
  dom.body.append(ghostScale);

  // Ghost 6: occluded behind activeHeader (zIndex 1 < zIndex 10)
  const ghostOccluded = dom.makeEl('INPUT', { type: 'text', rect: [420, 318, 120, 28], style: { position: 'relative', zIndex: '1' } });
  dom.body.append(ghostOccluded);

  // Ghost 7: aria-hidden="true" ancestor
  const ariaHiddenWrap = dom.makeEl('DIV', { rect: [40, 640, 220, 44], attrs: { 'aria-hidden': 'true' } });
  const ghostAriaHidden = dom.makeEl('BUTTON', { text: 'Aria Hidden', rect: [50, 646, 120, 30] });
  ariaHiddenWrap.append(ghostAriaHidden);
  dom.body.append(ariaHiddenWrap);

  // Legitimate 1: visible, unclipped, unoccluded <button> inside a CLOSED Shadow DOM host (`shadowRoot === null`)
  const closedHost = dom.makeEl('DIV', { id: 'closed-pay-host', rect: [700, 200, 240, 120] });
  dom.body.append(closedHost);
  const closedRoot = {
    host: closedHost,
    elementsFromPoint(x, y) {
      if (x >= 720 && x <= 860 && y >= 230 && y <= 266) return [closedBtn];
      return [];
    },
  };
  const closedBtn = dom.makeEl('BUTTON', { text: 'Pay Now', rect: [720, 230, 140, 36], extraProps: { getRootNode: () => closedRoot } });

  // Ghost 8: <button> inside a CLOSED Shadow DOM host whose host is occluded by a modal dialog!
  const coveredHost = dom.makeEl('DIV', { id: 'covered-host', rect: [700, 380, 240, 120], style: { zIndex: '1' } });
  const modalCover = dom.makeEl('DIV', { text: 'Modal', rect: [690, 370, 260, 140], style: { zIndex: '50', backgroundColor: '#fff' } });
  dom.body.append(coveredHost, modalCover);
  const coveredRoot = {
    host: coveredHost,
    elementsFromPoint: () => [coveredClosedBtn],
  };
  const coveredClosedBtn = dom.makeEl('BUTTON', { text: 'Covered Shadow', rect: [720, 410, 140, 36], extraProps: { getRootNode: () => coveredRoot } });

  // Legitimate 2: visible disabled semantic button with pointer-events: none (top hit is parent container, NOT a sibling occluder!)
  const formWrap = dom.makeEl('DIV', { rect: [700, 540, 220, 60] });
  const disabledBtn = dom.makeEl('BUTTON', { text: 'Submit Disabled', disabled: true, rect: [720, 552, 140, 36], style: { pointerEvents: 'none' } });
  formWrap.append(disabledBtn);
  dom.body.append(formWrap);

  // Legitimate 3 (virtual unresolvable AX node inside visible <canvas>) vs Ghost 9 (unresolvable node over Light DOM activeHeader)
  const canvasHost = dom.makeEl('CANVAS', { rect: [980, 200, 260, 160] });
  dom.body.append(canvasHost);

  const backendToEl = new Map([
    [101, ghostOpacity],
    [102, ghostVis],
    [103, ghostCollapsed],
    [104, ghostScrolled],
    [105, ghostScale],
    [106, ghostOccluded],
    [107, ghostAriaHidden],
    [201, closedBtn],
    [202, coveredClosedBtn],
    [203, disabledBtn],
  ]);
  const backendToBox = new Map([
    [101, [50, 220, 120, 24]],
    [102, [50, 260, 120, 28]],
    [103, [50, 315, 140, 28]],
    [104, [50, 520, 120, 30]],
    [105, [50, 580, 120, 30]],
    [106, [420, 318, 120, 28]],
    [107, [50, 646, 120, 30]],
    [201, [720, 230, 140, 36]],
    [202, [720, 410, 140, 36]],
    [203, [720, 552, 140, 36]],
    [301, [1010, 240, 120, 36]], // virtual node inside <canvas>
    [302, [440, 320, 120, 28]],  // virtual ghost over Light DOM <th>Downloads</th>
  ]);
  const quadOf = ([x, y, w, h]) => [x, y, x + w, y, x + w, y + h, x, y + h];

  let callFunctionOnCount = 0;
  let releasedGroup = null;
  const objById = new Map();
  const evalScope = {
    document: dom.doc,
    getComputedStyle: el => el._style,
    Math, Number, String, Boolean, Array, Object, JSON, WeakMap, RegExp, parseFloat, parseInt,
  };

  const { scope } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          return {
            result: {
              value: {
                url: 'https://example.test/spa',
                title: 'SPA',
                readyState: 'complete',
                viewport: [1280, 800, 1],
                scroll: [0, 0, 1280, 800],
                items: [],
                text: 'Downloads',
                hasOpaqueContainers: true,
                observeMs: 3,
              },
            },
          };
        }
        if (expr.startsWith('((boxes) =>')) {
          return { result: { value: runInNewContext(expr, evalScope) } };
        }
        return undefined;
      }
      if (method === 'Accessibility.getFullAXTree') {
        return {
          nodes: [
            { nodeId: 'root', role: { value: 'RootWebArea' } },
            // AX-level ignored / hidden / hiddenRoot ancestor (must NEVER even call getBoxModel!)
            { nodeId: 'ign', parentId: 'root', ignored: true, backendDOMNodeId: 901, role: { value: 'button' }, name: { value: 'Ignored' } },
            { nodeId: 'hid', parentId: 'root', backendDOMNodeId: 902, role: { value: 'radio' }, name: { value: 'Direct Hidden' }, properties: [{ name: 'hidden', value: { value: true } }] },
            { nodeId: 'hroot', parentId: 'root', ignored: true, properties: [{ name: 'hiddenRoot', value: { value: true } }] },
            { nodeId: 'hchild', parentId: 'hroot', backendDOMNodeId: 903, role: { value: 'textbox' }, name: { value: 'Ancestor Hidden' } },
            // DOM-resolved ghost candidates
            { nodeId: 'g1', parentId: 'root', backendDOMNodeId: 101, role: { value: 'radio' }, name: { value: 'Excluding Store Fees' } },
            { nodeId: 'g2', parentId: 'root', backendDOMNodeId: 102, role: { value: 'textbox' }, name: { value: 'Hidden Vis' } },
            { nodeId: 'g3', parentId: 'root', backendDOMNodeId: 103, role: { value: 'textbox' }, name: { value: 'Select date' } },
            { nodeId: 'g4', parentId: 'root', backendDOMNodeId: 104, role: { value: 'button' }, name: { value: 'Scrolled Away' } },
            { nodeId: 'g5', parentId: 'root', backendDOMNodeId: 105, role: { value: 'button' }, name: { value: 'Scaled Zero' } },
            { nodeId: 'g6', parentId: 'root', backendDOMNodeId: 106, role: { value: 'textbox' }, name: { value: 'Occluded Input' } },
            { nodeId: 'g7', parentId: 'root', backendDOMNodeId: 107, role: { value: 'button' }, name: { value: 'Aria Hidden' } },
            // Closed-shadow + disabled + virtual canvas vs Light DOM ghost
            { nodeId: 'ok1', parentId: 'root', backendDOMNodeId: 201, role: { value: 'button' }, name: { value: 'Pay Now' } },
            { nodeId: 'g8', parentId: 'root', backendDOMNodeId: 202, role: { value: 'button' }, name: { value: 'Covered Shadow' } },
            { nodeId: 'ok2', parentId: 'root', backendDOMNodeId: 203, role: { value: 'button' }, name: { value: 'Submit Disabled' }, properties: [{ name: 'disabled', value: { value: true } }] },
            { nodeId: 'ok3', parentId: 'root', backendDOMNodeId: 301, role: { value: 'button' }, name: { value: 'Canvas Play' } },
            { nodeId: 'g9', parentId: 'root', backendDOMNodeId: 302, role: { value: 'radio' }, name: { value: 'Virtual Light Ghost' } },
          ],
        };
      }
      if (method === 'DOM.getBoxModel') {
        assert.ok(params.backendNodeId < 900, `AX hidden/ignored node ${params.backendNodeId} must be dropped before DOM.getBoxModel`);
        const box = backendToBox.get(params.backendNodeId);
        return box ? { model: { border: quadOf(box) } } : {};
      }
      if (method === 'DOM.resolveNode') {
        const el = backendToEl.get(params.backendNodeId);
        if (!el) return {};
        const oid = `obj-${params.backendNodeId}`;
        objById.set(oid, el);
        return { object: { objectId: oid } };
      }
      if (method === 'Runtime.callFunctionOn') {
        callFunctionOnCount++;
        const fn = runInNewContext(`(${params.functionDeclaration})`, evalScope);
        const args = (params.arguments || []).map(a => ('objectId' in a ? objById.get(a.objectId) : a.value));
        return { result: { value: fn.apply(objById.get(params.objectId), args) } };
      }
      if (method === 'Runtime.releaseObjectGroup') {
        releasedGroup = params.objectGroup;
        return {};
      }
      return undefined;
    },
  });

  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const tag = (await scope.__exec('tabs', {})).tabs[0].tag;
  const view = await scope.__exec('view', { tabTag: tag, viewOpts: { screenshot: false } });

  assert.equal(callFunctionOnCount, 1, 'must verify all resolved AX nodes in a SINGLE batched Runtime.callFunctionOn');
  assert.equal(releasedGroup, 'nova-ax-vis', 'must release RemoteObject group after verification');
  assert.deepEqual(
    Array.from(view.items, it => it.name),
    ['Pay Now', 'Submit Disabled', 'Canvas Play'],
    `expected only legitimate visible AX items, got: ${JSON.stringify(view.items)}`,
  );
});

test('worker browser_debug(network, query) prefers origin+pathname non-204 matches and falls back cleanly without losing entries', async () => {
  const { scope, chrome } = createHarness();
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);
  const tag = (await scope.__exec('tabs', {})).tabs[0].tag;
  await scope.__exec('debug', { tabTag: tag, kind: 'network' });

  const emitReq = (id, method, url, type, status) => {
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.requestWillBeSent', {
      requestId: id,
      request: { method, url },
      type,
      wallTime: Number(id.slice(1)),
    });
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.responseReceived', {
      requestId: id,
      response: { status, statusText: 'OK', mimeType: 'application/json' },
    });
  };

  emitReq('r1', 'GET', 'https://api.example.com/v1/downloads/top', 'XHR', 200);
  emitReq('r2', 'POST', 'https://rum.example.com/collect?from=https%3A%2F%2Fapp.example%2Fdash%3Fchart_type%3Dbar', 'Ping', 204);
  emitReq('r3', 'GET', 'https://rum.example.com/beacon?ref=chart_type=bar', 'Fetch', 204);
  emitReq('r4', 'POST', 'https://api.example.com/graphql?op=getChart', 'Fetch', 200);
  emitReq('r5', 'OPTIONS', 'https://api.example.com/v1/chart/series', 'Preflight', 204);
  emitReq('r6', 'GET', 'https://api.example.com/v1/chart/series?granularity=month', 'Fetch', 200);

  // 1. Real origin+pathname non-204 match suppresses query-only and 204 beacon noise.
  const q1 = await scope.__exec('debug', { tabTag: tag, kind: 'network', query: 'chart' });
  assert.equal(q1.network.total, 1);
  assert.equal(q1.network.rawTotal, 5);
  assert.equal(q1.network.omittedQueryOnly, 3);
  assert.equal(q1.network.omittedBeacons, 3);
  assert.equal(q1.network.items[0].requestId, 'r6');

  // 2. Query hitting ONLY query strings returns non-204 API call and suppresses 204 beacons.
  const q2 = await scope.__exec('debug', { tabTag: tag, kind: 'network', query: 'getChart' });
  assert.equal(q2.network.total, 1);
  assert.equal(q2.network.queryOnlyFallback, true);
  assert.equal(q2.network.items[0].requestId, 'r4');

  // 3. Query hitting ONLY 204 telemetry beacons still returns them as fallback + attaches real Fetch/XHR sampleUrls.
  const q3 = await scope.__exec('debug', { tabTag: tag, kind: 'network', query: 'chart_type' });
  assert.equal(q3.network.total, 2);
  assert.equal(q3.network.queryOnlyFallback, true);
  assert.deepEqual(Array.from(q3.network.items, i => i.requestId), ['r2', 'r3']);
  assert.ok(q3.network.sampleUrls.includes('https://api.example.com/v1/chart/series?granularity=month'));

  // 4. Empty query returns all 6 recorded entries unchanged.
  const q4 = await scope.__exec('debug', { tabTag: tag, kind: 'network' });
  assert.equal(q4.network.total, 6);
  assert.equal(q4.network.rawTotal, undefined);
});

test('page_runtime classifies passive tooltip with flex-stretched 16x70 close wrapper as tooltip, not popover', async () => {
  const dom = createSpatialDom(1440, 720);
  const tip = dom.makeEl('DIV', {
    className: 'dark-info-box',
    rect: [958, 46, 450, 96],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: 'rgb(20, 24, 31)', boxShadow: '0 4px 12px rgba(0,0,0,0.3)' },
  });
  const textSpan = dom.makeEl('SPAN', { text: 'It shows aggregated value below for the selected time range.', rect: [974, 58, 390, 64] });
  // Flex-stretched 16x70 <i> (h > 44!) wrapping a single 14x14 <svg> positioned in the top-right corner
  const closeWrap = dom.makeEl('I', { rect: [1380, 56, 16, 70], style: { cursor: 'pointer' } });
  const closeSvg = dom.makeEl('SVG', { rect: [1381, 57, 14, 14], style: { cursor: 'pointer' } });
  closeWrap.append(closeSvg);
  tip.append(textSpan, closeWrap);
  dom.body.append(tip);

  const rt = await bootPageRuntime(dom);
  const obs = rt.observe({ scope: 'viewport' });
  assert.equal(obs.overlay?.kind, 'tooltip', 'flex-stretched 16x70 close wrapper around 14x14 top-right svg must stay passive tooltip');

  // Control: if the single inner <svg> sits in the bottom-left (NOT top-right), do NOT treat as close icon
  const dom2 = createSpatialDom(1440, 720);
  const box2 = dom2.makeEl('DIV', {
    className: 'action-box',
    rect: [958, 46, 450, 140],
    style: { position: 'fixed', zIndex: '1070', backgroundColor: 'rgb(20, 24, 31)', boxShadow: '0 4px 12px rgba(0,0,0,0.3)' },
  });
  const msg2 = dom2.makeEl('SPAN', { text: 'Choose an action below.', rect: [974, 58, 390, 40] });
  const leftWrap = dom2.makeEl('I', { rect: [974, 60, 16, 110], style: { cursor: 'pointer' } });
  const leftSvg = dom2.makeEl('SVG', { rect: [975, 152, 14, 14], style: { cursor: 'pointer' } });
  leftWrap.append(leftSvg);
  box2.append(msg2, leftWrap);
  dom2.body.append(box2);
  const obs2 = (await bootPageRuntime(dom2)).observe({ scope: 'viewport' });
  assert.equal(obs2.overlay?.kind, 'popover', 'non-top-right inner svg inside stretched wrapper must remain interactive');
});

test('page_runtime deduplicates same-center nested wrapper duplicates, preserves clear x icons, and filters opacity<0.08 fading bars while keeping opacity:0 checkables/files', async () => {
  const dom = createSpatialDom(1280, 720);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1280, 720] });

  // 1. Nested div > span duplicate at exact same center with same normalized accessible name
  const pillDiv = dom.makeEl('DIV', { attrs: { 'aria-label': 'Region Global' }, rect: [40, 80, 140, 32], style: { cursor: 'pointer' } });
  const pillSpan = dom.makeEl('SPAN', { text: 'Region   Global', rect: [46, 84, 128, 24], style: { cursor: 'pointer' } });
  // Distinct clear × icon on the right side of the pill MUST NOT be dropped
  const clearIcon = dom.makeEl('SPAN', { attrs: { 'aria-label': 'clear' }, text: '×', rect: [160, 88, 16, 16], style: { cursor: 'pointer' } });
  pillDiv.append(pillSpan, clearIcon);

  // 2. Nested li > a[href] duplicate at identical center -> stronger <a> wins over <li>
  const navLi = dom.makeEl('LI', { rect: [40, 140, 160, 36], style: { cursor: 'pointer' } });
  const navLink = dom.makeEl('A', { text: 'Dashboard', attrs: { href: '/dash' }, rect: [40, 140, 160, 36], style: { cursor: 'pointer' } });
  navLi.append(navLink);

  // 3. Nested div > img duplicate at same center and same name -> <div> wins over <img>
  const sortDiv = dom.makeEl('DIV', { attrs: { 'aria-label': 'Downloads ⇅' }, rect: [240, 140, 110, 28], style: { cursor: 'pointer' } });
  const sortImg = dom.makeEl('IMG', { attrs: { alt: 'Downloads ⇅' }, rect: [285, 146, 20, 16], style: { cursor: 'pointer' } });
  sortDiv.append(sortImg);

  // 4. Fading sticky bar (opacity 0.05 < 0.08) and nested effective opacity (0.25 * 0.25 = 0.0625 < 0.08) MUST be filtered out
  const fadingBar = dom.makeEl('DIV', { rect: [0, 0, 1280, 44], style: { position: 'fixed', opacity: '0.05' } });
  fadingBar.append(dom.makeEl('BUTTON', { text: 'Ghost Sticky', rect: [20, 6, 120, 32] }));
  const nestedFadeOuter = dom.makeEl('DIV', { rect: [40, 220, 200, 40], style: { opacity: '0.25' } });
  const nestedFadeInner = dom.makeEl('DIV', { rect: [40, 220, 200, 40], style: { opacity: '0.25' } });
  nestedFadeInner.append(dom.makeEl('BUTTON', { text: 'Ghost Nested', rect: [40, 220, 140, 36] }));
  nestedFadeOuter.append(nestedFadeInner);

  // 5. Disabled button with opacity 0.45 MUST remain visible
  const disabledBtn = dom.makeEl('BUTTON', { text: 'Confirm', rect: [40, 290, 90, 32], disabled: true, style: { opacity: '0.45' } });

  // 6. Custom opacity:0 checkbox inside visible label AND opacity:0 file input inside visible parent MUST remain visible
  const chkLabel = dom.makeEl('LABEL', { text: 'United States', rect: [40, 350, 150, 28] });
  const chkInput = dom.makeEl('INPUT', { type: 'checkbox', rect: [42, 354, 16, 16], style: { opacity: '0' } });
  chkLabel.append(chkInput);
  const fileInput = dom.makeEl('INPUT', { type: 'file', attrs: { 'aria-label': 'Upload CSV' }, rect: [40, 400, 140, 32], style: { opacity: '0' } });

  main.append(pillDiv, navLi, sortDiv, fadingBar, nestedFadeOuter, disabledBtn, chkLabel, fileInput);
  dom.body.append(main);

  const obs = (await bootPageRuntime(dom)).observe({ scope: 'viewport' });
  const regionItems = obs.items.filter(i => i.name.replace(/\s+/g, ' ').trim() === 'Region Global');
  assert.equal(regionItems.length, 1, `expected 1 deduplicated Region Global item, got ${JSON.stringify(regionItems)}`);
  assert.ok(obs.items.some(i => i.name.toLowerCase().includes('clear') || i.name === '×'), 'clear × icon must never be dropped');

  const dashItems = obs.items.filter(i => i.name === 'Dashboard');
  assert.equal(dashItems.length, 1, 'li > a duplicate must collapse to 1 item');
  assert.equal(dashItems[0].role, 'a', 'stronger semantic <a> must win over <li>');

  const sortItems = obs.items.filter(i => i.name === 'Downloads ⇅');
  assert.equal(sortItems.length, 1, 'div > img duplicate must collapse to 1 item');
  assert.equal(sortItems[0].role, 'div', 'div must win over img wrapper duplicate');

  assert.ok(!obs.items.some(i => i.name === 'Ghost Sticky'), 'opacity 0.05 sticky bar must not be ghost-boxed');
  assert.ok(!obs.items.some(i => i.name === 'Ghost Nested'), 'nested cumulative opacity 0.0625 must not be ghost-boxed');
  assert.ok(obs.items.some(i => i.name === 'Confirm' && i.disabled === true), 'opacity 0.45 disabled button must stay indexed');
  assert.ok(obs.items.some(i => i.role === 'checkbox'), 'custom opacity:0 checkbox inside visible label must remain indexed');
  assert.ok(obs.items.some(i => i.name === 'Upload CSV'), 'custom opacity:0 file input must remain indexed');
});

test('page_runtime auto-heals mid-batch DOM-remounted numeric id within 36px (sibling inputs & cursor:pointer thead sort div) without healing destructive data-row buttons', async () => {
  const dom = createSpatialDom(1440, 800);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1440, 800] });

  // 1. Two sibling date inputs with identical name "Select date", 120px apart (reproduces #13: [13]->[155])
  const startDate = dom.makeEl('INPUT', { placeholder: 'Select date', rect: [709, 178, 100, 32] }); // center (759, 194)
  const endDate = dom.makeEl('INPUT', { placeholder: 'Select date', rect: [829, 178, 100, 32] });   // center (879, 194)

  // 2. cursor:pointer <div> inside <thead><tr><th> (reproduces #23: [219]->[241])
  const table = dom.makeEl('TABLE', { rect: [40, 230, 1360, 400] });
  const thead = dom.makeEl('THEAD', { rect: [40, 230, 1360, 48] });
  const htr = dom.makeEl('TR', { rect: [40, 230, 1360, 48] });
  const th = dom.makeEl('TH', { rect: [1300, 230, 100, 48] });
  const sortDiv = dom.makeEl('DIV', { text: 'Downloads ⇅', rect: [1319, 240, 100, 28], style: { cursor: 'pointer' } }); // center (1369, 254)
  th.append(sortDiv);
  htr.append(th);
  thead.append(htr);

  // 3. Destructive Delete button inside <tbody><tr><td> data row (MUST NOT auto-heal onto next row's shifted Delete button!)
  const tbody = dom.makeEl('TBODY', { rect: [40, 278, 1360, 300] });
  const r1 = dom.makeEl('TR', { rect: [40, 278, 1360, 44] });
  const td1 = dom.makeEl('TD', { rect: [1200, 278, 100, 44] });
  const delBtn1 = dom.makeEl('BUTTON', { text: 'Delete', rect: [1210, 284, 70, 32] });
  td1.append(delBtn1);
  r1.append(td1);
  tbody.append(r1);

  table.append(thead, tbody);
  main.append(startDate, endDate, table);
  dom.body.append(main);

  const rt = await bootPageRuntime(dom);
  const obs = rt.observe({ scope: 'viewport' });
  const startId = obs.items.find(i => i.name === 'Select date' && Math.abs(i.x - 759) <= 2)?.id;
  const sortId = obs.items.find(i => i.name === 'Downloads ⇅')?.id;
  const delId = obs.items.find(i => i.name === 'Delete')?.id;
  assert.ok(startId && sortId && delId, 'initial items must be indexed');

  // Remount startDate (2px left shift) while sibling endDate stays 120px away
  startDate.isConnected = false;
  const startDateNew = dom.makeEl('INPUT', { placeholder: 'Select date', rect: [707, 178, 100, 32] }); // center (757, 194)
  startDateNew.parentElement = main;
  main.children[main.children.indexOf(startDate)] = startDateNew;

  const healedStart = await rt.resolve(startId, 'click');
  assert.equal(Math.round(healedStart.x), 757, 'remounted sibling start-date input must heal via <=36px match');

  // Remount thead cursor:pointer div at identical center (0px shift)
  sortDiv.isConnected = false;
  const sortDivNew = dom.makeEl('DIV', { text: 'Downloads ⇅', rect: [1319, 240, 100, 28], style: { cursor: 'pointer' } });
  sortDivNew.parentElement = th;
  th.children[0] = sortDivNew;

  const healedSort = await rt.resolve(sortId, 'click');
  assert.equal(Math.round(healedSort.x), 1369, 'remounted cursor:pointer thead sort div must heal via <=36px match');

  // Replace Row 1's Delete button with Row 2's Delete button shifted to exact same slot -> MUST throw stale error!
  delBtn1.isConnected = false;
  const delBtn2 = dom.makeEl('BUTTON', { text: 'Delete', rect: [1210, 284, 70, 32] });
  delBtn2.parentElement = td1;
  td1.children[0] = delBtn2;

  await assert.rejects(() => rt.resolve(delId, 'click'), /已消失/, 'destructive Delete button in data row must refuse auto-heal');
});

test('worker logs honest absorbedWait elapsed time, uses 3000ms shotTimeoutMs on loading open, and records open timings', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  let captureNextShotTimer = false;
  const shotTimeouts = [];

  let nextTabStatus = 'loading';
  const { scope, chrome } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.observe(')) {
          return {
            result: {
              value: {
                url: 'https://app.example.com/dash',
                title: 'Dash',
                readyState: 'complete',
                viewport: [1280, 720, 1],
                scroll: [0, 0, 1280, 1800],
                scrollInfo: { y: 0, maxY: 1080, viewH: 720, totalH: 1800, moreBelow: 1080, containerId: null },
                items: [{ id: 153, role: 'button', name: 'Confirm', x: 344, y: 245, rect: [300, 230, 88, 30], inView: true }],
                text: 'Dash',
                observeMs: 4,
              },
            },
          };
        }
        if (expr.includes('awaitActionSettle') || expr.includes('waitQuiet')) {
          return { result: { value: { settled: true } } };
        }
      }
      if (method === 'Page.captureScreenshot') {
        captureNextShotTimer = true;
        return { data: '' };
      }
      return undefined;
    },
  });
  const origSetTimeout = scope.setTimeout;
  scope.setTimeout = (fn, ms, ...rest) => {
    if (captureNextShotTimer) {
      captureNextShotTimer = false;
      shotTimeouts.push(ms);
    }
    return origSetTimeout(fn, ms, ...rest);
  };
  const origCreate = chrome.tabs.create;
  chrome.tabs.create = async (opts) => {
    const t = await origCreate(opts);
    t.status = nextTabStatus;
    return t;
  };
  const origGet = chrome.tabs.get;
  chrome.tabs.get = async (id) => {
    const t = await origGet(id);
    if (t) t.status = nextTabStatus;
    return t;
  };

  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', scope);

  // 1. Trailing wait(1500) after scroll logs honest `waited <actual>ms (absorbed 1500ms)`, NOT `waited 1500ms`!
  const initTag = (await scope.__exec('tabs', {})).tabs[0].tag;
  nextTabStatus = 'complete';
  const actRes = await scope.__exec('act', {
    tabTag: initTag,
    steps: [{ op: 'scroll', dy: -600 }, { op: 'wait', ms: 1500 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(actRes.ok, true);
  const waitLog = actRes.actions.find(a => a.startsWith('waited '));
  assert.match(waitLog, /^waited \d+ms \(absorbed 1500ms\)$/, `expected honest absorbed log, got ${waitLog}`);
  const actualMs = Number(waitLog.match(/^waited (\d+)ms/)[1]);
  assert.ok(actualMs < 1500, `absorbed wait should finish well below 1500ms, got ${actualMs}ms`);
  assert.equal(actRes.view.commitButtons, undefined, 'doView must not emit removed commitButtons');

  // 2. Open with still-loading tab uses 3000ms shotTimeoutMs (not 10000ms) and returns phase timings!
  shotTimeouts.length = 0;
  let getCalls = 0;
  chrome.tabs.get = async (id) => {
    const t = await origGet(id);
    if (!t) return t;
    getCalls++;
    // First call inside waitForLoad resolves immediately as complete; next call right before doView reports 'loading'.
    t.status = getCalls === 1 ? 'complete' : 'loading';
    return t;
  };
  const openRes = await scope.__exec('open', {
    url: 'https://app.example.com/slow',
    viewOpts: { screenshot: true },
  });
  assert.ok(openRes.timings, 'open must return phase timings');
  assert.equal(typeof openRes.timings.waitLoadMs, 'number');
  assert.equal(typeof openRes.timings.attachMs, 'number');
  assert.equal(typeof openRes.timings.shotMs, 'number');
  assert.deepEqual(shotTimeouts, [3000], `expected 3000ms shotTimeoutMs on loading open, got ${JSON.stringify(shotTimeouts)}`);

  // 3. Open with complete tab keeps normal 10000ms shotTimeoutMs!
  shotTimeouts.length = 0;
  chrome.tabs.get = async (id) => {
    const t = await origGet(id);
    if (t) t.status = 'complete';
    return t;
  };
  await scope.__exec('open', {
    url: 'https://app.example.com/fast',
    viewOpts: { screenshot: true },
  });
  assert.deepEqual(shotTimeouts, [10000], `expected 10000ms shotTimeoutMs on complete open, got ${JSON.stringify(shotTimeouts)}`);
});

test('clicks are atomic (no phantom preDismiss) and in-flow [data-state=open] / [role=tree] are not tagged as overlays', async () => {
  const dom = createSpatialDom(1440, 820);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1440, 820], style: { backgroundColor: '#ffffff' } });
  const confirmBtn = dom.makeEl('BUTTON', { text: 'Confirm', rect: [280, 298, 88, 30] }); // center (324, 313)
  // In-flow Radix-style open accordion & persistent file tree must NOT trigger semantic overlay detection.
  const accordion = dom.makeEl('DIV', {
    attrs: { 'data-state': 'open' },
    rect: [40, 80, 320, 160],
    style: { position: 'static', backgroundColor: '#fff' },
  });
  accordion.append(dom.makeEl('BUTTON', { text: 'Section item', rect: [56, 100, 140, 30] }));
  const fileTree = dom.makeEl('DIV', {
    role: 'tree',
    rect: [40, 360, 260, 300],
    style: { position: 'relative', backgroundColor: '#fff' },
  });
  fileTree.append(dom.makeEl('DIV', { role: 'treeitem', text: 'src', rect: [56, 380, 120, 24] }));
  main.append(accordion, confirmBtn, fileTree);
  dom.body.append(main);

  const rt = await bootPageRuntime(dom);
  assert.equal(rt.preparePointClick, undefined, 'preparePointClick must be removed');
  assert.equal(rt.observe({ scope: 'viewport' }).overlay, undefined, 'in-flow accordion and file tree must not be detected as overlays');

  // Floating non-submit popover IS detected, and clicking outer Confirm sends exactly 1 atomic mousePressed at (324, 313).
  const pop = dom.makeEl('DIV', {
    className: 'ant-cascader-dropdown',
    rect: [728, 287, 420, 240],
    style: { position: 'fixed', zIndex: '1050', backgroundColor: '#fff', boxShadow: '0 6px 16px rgba(0,0,0,0.2)' },
  });
  pop.append(dom.makeEl('BUTTON', { text: 'North America', rect: [744, 344, 180, 30] }));
  dom.body.append(pop);

  const obs = rt.observe({ scope: 'viewport' });
  assert.equal(obs.overlay?.kind, 'popover');
  assert.equal(obs.overlay?.hasConfirm, false);
  const confirmItem = obs.items.find(i => i.name === 'Confirm');
  assert.ok(confirmItem);
  assert.equal((await rt.resolve(confirmItem.id, 'click')).preDismissOverlay, undefined);

  const mousePresses = [];
  const runtimeSrc = await readFile(new URL('../../src-tauri/src/browser/page_runtime.js', import.meta.url), 'utf8');
  const workerSrc = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const { scope } = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('RUNTIME_HASH') || expr === runtimeSrc) return {};
        if (expr.includes('__novaBrowser')) {
          const val = await runInNewContext(expr, { __novaBrowser: rt, window: dom.win, document: dom.doc });
          return { result: { value: val ? JSON.parse(JSON.stringify(val)) : val } };
        }
      }
      if (method === 'Input.dispatchMouseEvent' && params.type === 'mousePressed') {
        mousePresses.push([Math.round(params.x), Math.round(params.y)]);
        return {};
      }
      return undefined;
    },
  });
  runInNewContext(workerSrc + '\nglobalThis.__exec = executeCommand;', scope);
  const tag = (await scope.__exec('tabs', {})).tabs[0].tag;
  const actRes = await scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'click', id: confirmItem.id }],
    viewOpts: { screenshot: false },
  });
  assert.equal(actRes.ok, true, `act failed: ${actRes.error}`);
  assert.deepEqual(mousePresses, [[324, 313]], `click must be strictly 1:1 without phantom preDismiss, got ${JSON.stringify(mousePresses)}`);
  assert.deepEqual(Array.from(actRes.actions), [`clicked [${confirmItem.id}] "Confirm"`]);

  // Explicit type="submit" button marks overlay.hasConfirm = true without wordlists.
  pop.append(dom.makeEl('BUTTON', { text: 'Go', attrs: { type: 'submit' }, rect: [744, 400, 80, 30] }));
  assert.equal(rt.observe({ scope: 'viewport' }).overlay?.hasConfirm, true);
});

test('relaxed ergonomics: blur barrier & trusted probe removed, soft resolve notes, CSP blur arg, keepDraft dismiss fallback, background cursor skip, and hash/scroll tolerance', async () => {
  const dom = createSpatialDom(1440, 820);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1440, 820], attrs: { tabindex: '-1' }, style: { backgroundColor: '#ffffff' } });
  const toggleBtn = dom.makeEl('BUTTON', { text: 'Play', rect: [140, 298, 90, 30] });
  const ariaDisBtn = dom.makeEl('BUTTON', { text: 'SoftSubmit', attrs: { 'aria-disabled': 'true' }, rect: [260, 298, 100, 30] });
  const nativeDisBtn = dom.makeEl('BUTTON', { text: 'HardSubmit', disabled: true, rect: [380, 298, 100, 30] });
  const field = dom.makeEl('INPUT', { attrs: { 'aria-label': 'Query' }, rect: [140, 400, 200, 30], style: { backgroundColor: '#fff' } });
  const coveredBtn = dom.makeEl('BUTTON', { text: 'Covered', rect: [520, 298, 100, 30] });
  coveredBtn.scrollIntoView = () => {};
  main.append(toggleBtn, ariaDisBtn, nativeDisBtn, field, coveredBtn);
  dom.body.append(main);

  const rt = await bootPageRuntime(dom);

  // 1. Removed Mode B blur barrier & per-click trusted-event probe exports.
  assert.equal(rt.inspectBlurBarrier, undefined);
  assert.equal(rt.armTrustedProbe, undefined);
  assert.equal(rt.readTrustedProbe, undefined);

  const items = rt.observe({ scope: 'viewport' }).items;
  const byName = n => items.find(i => i.name === n).id;
  const toggleId = byName('Play');
  const ariaDisId = byName('SoftSubmit');
  const nativeDisId = byName('HardSubmit');
  const coveredId = byName('Covered');
  const fieldId = byName('Query');

  // 2. Same connected node label mutation (Play -> Pause) succeeds with note instead of hard throw.
  toggleBtn._ownText = 'Pause';
  const toggleRes = await rt.resolve(toggleId, 'click');
  assert.match(toggleRes.note || '', /Play.*Pause/);

  // 3. aria-disabled="true" succeeds with note; native :disabled still throws.
  const ariaRes = await rt.resolve(ariaDisId, 'click');
  assert.match(ariaRes.note || '', /aria-disabled/);
  await assert.rejects(() => rt.resolve(nativeDisId, 'click'), /禁用|disabled/i);

  // 4. type resolve reports alreadyFocused accurately on top frame, never inside unfocused child iframes or when an inner IFRAME owns focus.
  dom.doc.activeElement = dom.body;
  assert.equal((await rt.resolve(fieldId, 'type')).alreadyFocused, false);
  dom.doc.activeElement = field;
  assert.equal((await rt.resolve(fieldId, 'type')).alreadyFocused, true);
  const iframeRt = await bootPageRuntime(dom, { isIframe: true });
  const iframeFieldId = iframeRt.observe({ scope: 'viewport' }).items.find(i => i.name === 'Query').id;
  assert.equal((await iframeRt.resolve(iframeFieldId, 'type')).alreadyFocused, false, 'child iframe must not trust stale activeElement');
  const hostWrap = dom.makeEl('DIV', { attrs: { contenteditable: 'true', 'aria-label': 'RichHost' }, rect: [140, 460, 200, 40] });
  const innerFrame = dom.makeEl('IFRAME', { rect: [145, 465, 190, 30] });
  hostWrap.append(innerFrame);
  main.append(hostWrap);
  const richId = rt.observe({ scope: 'viewport' }).items.find(i => i.name === 'RichHost').id;
  dom.doc.activeElement = innerFrame;
  assert.equal((await rt.resolve(richId, 'type')).alreadyFocused, false, 'focused inner IFRAME must not count as alreadyFocused');
  hostWrap.isConnected = false;
  innerFrame.isConnected = false;

  // 5. Non-modal / low-opacity sibling overlap yields partial-overlap note; modal dialog throws.
  const badge = dom.makeEl('SPAN', { rect: [515, 295, 110, 36], style: { position: 'absolute', opacity: '0.15', zIndex: '10' } });
  main.append(badge);
  const softCov = await rt.resolve(coveredId, 'click');
  assert.match(softCov.note || '', /partial-overlap/);
  badge.isConnected = false;

  const modal = dom.makeEl('DIV', {
    attrs: { role: 'dialog', 'aria-modal': 'true' },
    rect: [480, 260, 300, 200],
    style: { position: 'fixed', opacity: '1', zIndex: '2000', backgroundColor: '#fff' },
  });
  dom.body.append(modal);
  await assert.rejects(() => rt.resolve(coveredId, 'click'), /遮挡/);
  modal.isConnected = false;

  // 6. Strict-CSP evalCode forwards args[4] ("blur") to waitPreDismissSettle.
  const pop = dom.makeEl('DIV', {
    className: 'ant-cascader-dropdown',
    rect: [728, 287, 420, 240],
    style: { position: 'fixed', zIndex: '1050', backgroundColor: '#fff' },
  });
  dom.body.append(pop);
  const blurSettle = await rt.evalCode(
    `__novaBrowser.waitPreDismissSettle(${JSON.stringify({ id: toggleId, name: 'Pause', attrKey: '', cx: 185, cy: 313, disabled: false })},"popover",[728,287,420,240],0,"blur")`,
    2000,
  );
  assert.equal(blurSettle.ok, true);
  assert.equal(blurSettle.value?.closed, true, 'mode="blur" must be forwarded as args[4]');
  pop.isConnected = false;

  // 7. Worker: hasConfirm:false outside->Escape fallback, background:true cursor skip, anchor-only hash & <=32px scroll guard,
  //    sequential moveCursor ordering, HTML5 drag fallback reset, and bare scroll cursor preservation.
  const events = [];
  let ovOpen = true;
  let quickStateVal = { url: 'https://example.com/page#section-2', scrollX: 20, scrollY: 30, vw: 1280, vh: 800 };
  let delayMoveFx = false;
  let scrollRect = [100, 100, 900, 700];
  const h = createHarness({
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        if (expr.includes('__novaBrowser.overlayState()')) {
          return { result: { value: ovOpen ? { open: true, kind: 'popover', hasConfirm: false, outsidePoint: [1100, 300] } : { open: false } } };
        }
        if (expr.includes('__novaBrowser.quickState()')) {
          return { result: { value: quickStateVal } };
        }
        if (expr.includes('__novaBrowser.isHtml5Draggable(')) {
          return { result: { value: true } };
        }
        if (expr.includes('__novaBrowser.html5DragDrop(')) {
          events.push('html5DragDrop:fail');
          return { result: { value: { ok: false } } };
        }
        if (expr.includes('__novaBrowser.scrollTarget(')) {
          return { result: { value: { x: 500, y: 400, rect: scrollRect, top: 0, left: 0, maxY: 1200, maxX: 0 } } };
        }
        if (expr.includes('__novaBrowser.verifyOrFallbackScroll(')) {
          return { result: { value: { beforeTop: 0, afterTop: 300, maxY: 1200 } } };
        }
        if (expr.includes('__novaBrowser.cursor.')) {
          if (delayMoveFx && expr.includes('cursor.moveTo(')) {
            await new Promise(r => setTimeout(r, 15));
          }
          events.push(`fx:${expr}`);
          return { result: { value: true } };
        }
      }
      if (method === 'Input.dispatchMouseEvent') {
        if (params?.type === 'mousePressed') events.push(`click:${params.x},${params.y}`);
        if (params?.type === 'mouseMoved') events.push(`move:${params.x},${params.y}`);
        if (params?.type === 'mouseWheel') events.push(`wheel:${params.x},${params.y}`);
      }
      if (method === 'Input.dispatchKeyEvent' && params?.type === 'keyDown' && params?.key === 'Escape') {
        events.push('esc');
        ovOpen = false;
      }
      return undefined;
    },
  });
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  runInNewContext(src + '\nglobalThis.__exec = executeCommand;', h.scope);
  const tag = (await h.scope.__exec('tabs', {})).tabs[0].tag;

  const disRes = await h.scope.__exec('act', {
    tabTag: tag,
    background: true,
    steps: [{ op: 'dismiss' }],
  });
  assert.equal(disRes.ok, true);
  assert.equal(disRes.dismissed, true);
  const firstClickIdx = events.indexOf('click:1100,300');
  const firstEscIdx = events.indexOf('esc');
  assert.ok(firstClickIdx >= 0 && firstEscIdx > firstClickIdx, `expected outside click before Escape fallback, got ${JSON.stringify(events)}`);
  assert.equal(events.some(e => e.startsWith('fx:')), false, 'background:true must skip cursor FX evals');

  // Plain anchor hash change + <=32px scroll drift pass; >32px scroll drift rejects.
  events.length = 0;
  const okCoord = await h.scope.__exec('act', {
    tabTag: tag,
    background: true,
    expectState: { url: 'https://example.com/page#section-1', scrollX: 0, scrollY: 0, vw: 1280, vh: 800 },
    steps: [{ op: 'click', x: 200, y: 220 }],
  });
  assert.equal(okCoord.ok, true, `expected anchor hash + <=32px drift allowed, got: ${okCoord.error}`);
  assert.ok(events.includes('click:200,220'));
  assert.equal(events.some(e => e.startsWith('fx:')), false, 'background:true click must skip cursor FX');

  const staleScroll = await h.scope.__exec('act', {
    tabTag: tag,
    background: true,
    expectState: { url: 'https://example.com/page', scrollX: 0, scrollY: 70, vw: 1280, vh: 800 },
    steps: [{ op: 'click', x: 200, y: 220 }],
  });
  assert.equal(staleScroll.ok, false);
  assert.match(staleScroll.error || '', /已滚动/);

  // Hash-routed SPAs (#/, #!, #?, #=) MUST be treated as distinct pages!
  for (const [expUrl, curUrl] of [
    ['https://example.com/#/list', 'https://example.com/#/settings'],
    ['https://example.com/#!/a', 'https://example.com/#!/b'],
    ['https://example.com/#tab?a=1', 'https://example.com/#tab?a=2'],
    ['https://example.com/#view=list', 'https://example.com/#view=grid'],
  ]) {
    quickStateVal = { url: curUrl, scrollX: 0, scrollY: 0, vw: 1280, vh: 800 };
    const staleRoute = await h.scope.__exec('act', {
      tabTag: tag,
      background: true,
      expectState: { url: expUrl, scrollX: 0, scrollY: 0, vw: 1280, vh: 800 },
      steps: [{ op: 'click', x: 200, y: 220 }],
    });
    assert.equal(staleRoute.ok, false, `SPA hash route ${expUrl} -> ${curUrl} must reject`);
    assert.match(staleRoute.error || '', /已跳转/);
  }

  // Foreground moveCursor must await cursor.moveTo BEFORE dispatching mouseMoved (no visual click race).
  events.length = 0;
  delayMoveFx = true;
  await h.scope.__exec('act', { tabTag: tag, steps: [{ op: 'click', x: 320, y: 260 }] });
  delayMoveFx = false;
  const fxMoveIdx = events.findIndex(e => e.includes('cursor.moveTo(320.0,260.0'));
  const cdpMoveIdx = events.indexOf('move:320,260');
  assert.ok(fxMoveIdx >= 0 && cdpMoveIdx > fxMoveIdx, `expected cursor.moveTo before mouseMoved, got ${JSON.stringify(events)}`);

  // Bare scroll keeps cursor at (320,260) since it is inside [100,100,900,700] (no center teleport).
  events.length = 0;
  await h.scope.__exec('act', { tabTag: tag, steps: [{ op: 'scroll', dy: 300 }] });
  assert.ok(events.includes('wheel:320,260'), `expected wheel at existing cursor (320,260), got ${JSON.stringify(events)}`);
  assert.equal(events.some(e => e.includes('cursor.moveTo(')), false, 'must skip moveCursor when already inside scroller');

  // When cursor (320,260) is outside scroller rect, bare scroll glides to info center (500,400).
  scrollRect = [420, 300, 900, 700];
  events.length = 0;
  await h.scope.__exec('act', { tabTag: tag, steps: [{ op: 'scroll', dy: 300 }] });
  assert.ok(events.includes('wheel:500,400'), `expected wheel at scroller center (500,400), got ${JSON.stringify(events)}`);
  assert.ok(events.some(e => e.includes('cursor.moveTo(500.0,400.0')));

  // Failed HTML5 drag resets cursor cleanly to (x1,y1) before pointer fallback (no backwards (x2,y2)->(x1,y1) sweep).
  events.length = 0;
  const dragRes = await h.scope.__exec('act', {
    tabTag: tag,
    steps: [{ op: 'drag', x1: 120, y1: 180, x2: 420, y2: 380, durationMs: 80 }],
  });
  assert.equal(dragRes.ok, true);
  const failIdx = events.indexOf('html5DragDrop:fail');
  const resetIdx = events.findIndex((e, i) => i > failIdx && e.includes("cursor.drag('start',120.0,180.0)"));
  const glideIdx = events.findIndex((e, i) => i > failIdx && e.includes('cursor.glideDrag(120.0,180.0,420.0,380.0'));
  assert.ok(failIdx >= 0 && resetIdx > failIdx && glideIdx > resetIdx, `expected drag('start',x1,y1) reset before fallback glideDrag: ${JSON.stringify(events)}`);
  assert.equal(events.slice(failIdx, glideIdx).includes('move:420,380'), false, 'must NOT move pointer to (x2,y2) when html5DragDrop fails');
});

test('page_runtime inspectPreDismiss is 0ms fast-exit without overlay, verifies blank surface via elementFromPoint, filters triggers, and settles/relocates <=64px remounts', async () => {
  const dom = createSpatialDom(1440, 820);
  const main = dom.makeEl('MAIN', { rect: [0, 0, 1440, 820], attrs: { tabindex: '-1' }, style: { backgroundColor: '#ffffff' } });
  const confirmBtn = dom.makeEl('BUTTON', { text: 'Confirm', disabled: true, rect: [280, 298, 88, 30] });
  const popupTrigger = dom.makeEl('BUTTON', { text: 'Region', attrs: { 'aria-haspopup': 'listbox' }, rect: [140, 298, 90, 30] });
  const expandedBtn = dom.makeEl('BUTTON', { text: 'Filter', attrs: { 'aria-expanded': 'true' }, rect: [40, 298, 80, 30] });
  const controlsBtn = dom.makeEl('BUTTON', { text: 'Menu', attrs: { 'aria-controls': 'region-pop' }, rect: [400, 298, 80, 30] });
  main.append(confirmBtn, popupTrigger, expandedBtn, controlsBtn);
  dom.body.append(main);

  let efpCalls = 0;
  const origEfp = dom.doc.elementFromPoint;
  dom.doc.elementFromPoint = (x, y) => { efpCalls++; return origEfp(x, y); };

  const rt = await bootPageRuntime(dom);
  const noOvObs = rt.observe({ scope: 'viewport' });
  const cid = noOvObs.items.find(i => i.name === 'Confirm').id;

  // 1. 0ms fast exit when no non-confirm overlay was observed (zero elementFromPoint calls!).
  efpCalls = 0;
  assert.deepEqual({ ...rt.inspectPreDismiss({ id: cid }) }, { needed: false, overlayOpen: false });
  assert.equal(efpCalls, 0, 'fast exit must not touch elementFromPoint');

  // 2. Floating non-confirm popover: fires for disabled plain outer Confirm (by id, point, and target),
  //    but rejects inner button, aria-haspopup, aria-expanded="true", and aria-controls -> overlay.
  const pop = dom.makeEl('DIV', {
    id: 'region-pop',
    className: 'ant-cascader-dropdown',
    rect: [728, 287, 420, 240],
    style: { position: 'fixed', zIndex: '1050', backgroundColor: '#fff', boxShadow: '0 6px 16px rgba(0,0,0,0.2)' },
  });
  const innerBtn = dom.makeEl('BUTTON', { text: 'Clear', rect: [744, 344, 120, 30] });
  pop.append(innerBtn);
  dom.body.append(pop);

  const ovObs = rt.observe({ scope: 'viewport' });
  const byName = n => ovObs.items.find(i => i.name === n).id;
  const prep = rt.inspectPreDismiss({ id: byName('Confirm') });
  assert.equal(prep.needed, true);
  assert.equal(prep.outsidePoint.length, 2);
  assert.equal(prep.target.disabled, true);
  assert.equal(rt.inspectPreDismiss({ x: 324, y: 313 }).needed, true);
  assert.equal(rt.inspectPreDismiss({ target: { role: 'button', name: 'Confirm', exact: true } }).needed, true);
  assert.equal(rt.inspectPreDismiss({ id: byName('Clear') }).needed, false, 'inner overlay button must skip');
  assert.equal(rt.inspectPreDismiss({ id: byName('Region') }).needed, false, 'aria-haspopup trigger must skip');
  assert.equal(rt.inspectPreDismiss({ id: byName('Filter') }).needed, false, 'aria-expanded=true trigger must skip');
  assert.equal(rt.inspectPreDismiss({ id: byName('Menu') }).needed, false, 'aria-controls pointing to overlay must skip');

  // 3. Rejects interactive surfaces (including nested <span> inside role=tab / a[href] / button!) —
  //    if entire outer area is interactive, preDismiss is skipped cleanly!
  const mkWrapped = (label, parent, text = 'Revenue') => {
    const span = dom.makeEl('SPAN', { text, rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '101' } });
    parent.append(span);
    return { label, parent, span };
  };
  const blockers = [
    { label: 'role=tab', parent: dom.makeEl('DIV', { role: 'tab', text: 'Revenue', rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } }) },
    mkWrapped('span in role=tab', dom.makeEl('DIV', { role: 'tab', rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } })),
    mkWrapped('empty span in role=tab', dom.makeEl('DIV', { role: 'tab', rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } }), ''),
    { label: 'a[href]', parent: dom.makeEl('A', { attrs: { href: '/rev' }, rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } }) },
    mkWrapped('span in a[href]', dom.makeEl('A', { attrs: { href: '/rev' }, rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } })),
    mkWrapped('span in button', dom.makeEl('BUTTON', { rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } })),
    { label: 'cursor:pointer backdrop', allowBackdrop: true, parent: dom.makeEl('DIV', { rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100', cursor: 'pointer' } }) },
    { label: 'tabindex=0', parent: dom.makeEl('DIV', { attrs: { tabindex: '0' }, rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } }) },
    { label: 'contenteditable=true', parent: dom.makeEl('DIV', { attrs: { contenteditable: 'true' }, rect: [0, 0, 1440, 820], style: { position: 'fixed', zIndex: '100' } }) },
  ];
  for (const blk of blockers) {
    dom.body.append(blk.parent);
    assert.equal(rt.inspectPreDismiss({ id: byName('Confirm') }).needed, false, `inspectPreDismiss must reject ${blk.label}`);
    if (!blk.allowBackdrop) {
      assert.equal(rt.overlayState().outsidePoint, null, `isSafeInertPoint must reject ${blk.label}`);
    }
    blk.parent.isConnected = false;
    if (blk.span) blk.span.isConnected = false;
  }

  // 3b. evalCode dispatches inspectPreDismiss / waitPreDismissSettle via JSON.parse without eval() (strict-CSP safe).
  const cspProbe = await rt.evalCode(`__novaBrowser.inspectPreDismiss(${JSON.stringify({ id: byName('Confirm') })})`, 2000);
  assert.equal(cspProbe.ok, true);
  assert.equal(cspProbe.value?.needed, true);
  const cspSettle = await rt.evalCode(
    `__novaBrowser.waitPreDismissSettle(${JSON.stringify({ id: 99999, name: 'Missing', attrKey: '', cx: 10, cy: 10, disabled: true })},"popover",[728,287,420,240],0)`,
    2000,
  );
  assert.equal(cspSettle.ok, true);
  assert.equal(cspSettle.value?.found, false);

  // 4. Bounded waitPreDismissSettle waits for overlay close + <=64px remounted enabled Confirm and rebinds id.
  setTimeout(() => {
    pop._style.display = 'none';
    confirmBtn.isConnected = false;
    const remounted = dom.makeEl('BUTTON', { text: 'Confirm', disabled: false, rect: [304, 298, 88, 30] }); // +24px right
    main.append(remounted);
  }, 40);
  const settled = await rt.waitPreDismissSettle(prep.target, prep.overlayKind, prep.overlayRect, 80);
  assert.equal(settled.closed, true);
  assert.equal(settled.found, true);
  assert.equal(settled.disabled, false);
  assert.equal(settled.shifted, true);
  assert.equal(settled.remounted, true);
  const reResolved = await rt.resolve(byName('Confirm'), 'click');
  assert.equal(Math.round(reResolved.x), 348, 'remounted button id must resolve to new +24px center');

  // 5. After waitPreDismissSettle confirms close (or if Escape closed live overlay), fast exit clears state.
  pop._style.display = 'block';
  rt.observe({ scope: 'viewport' });
  pop._style.display = 'none'; // e.g. Escape closed overlay mid-batch
  assert.deepEqual({ ...rt.inspectPreDismiss({ id: byName('Confirm') }) }, { needed: false, overlayOpen: false });
  efpCalls = 0;
  assert.deepEqual({ ...rt.inspectPreDismiss({ id: byName('Confirm') }) }, { needed: false, overlayOpen: false });
  assert.equal(efpCalls, 0);

  // 6. Remounted button shifted >64px is NOT blindly rebound.
  const farSettle = await rt.waitPreDismissSettle(
    { id: 99999, name: 'Confirm', attrKey: '', cx: 100, cy: 100, disabled: true },
    'popover',
    [728, 287, 420, 240],
    0,
  );
  assert.equal(farSettle.found, false);
});

test('wait_until and expect dynamically discover iframes mounted after blank goto, handle frameId swaps, goneText in iframes, and waitForLoad SPA settle', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  let childFrameIds = [];
  let childTextByFrame = new Map();
  let topUrl = 'https://devops.sg.bk2game.com/console/pipeline/tencent.databrain/list/allPipeline?filterByPipelineName=intelligence-pc-backend';
  let topBlank = true;
  let nextCtxId = 100;
  const ctxToFrame = new Map();
  let frameTreeCalls = 0;

  const { scope, chrome } = createHarness({
    tabs: {
      update: async (_id, props) => {
        if (props?.url) {
          topUrl = props.url;
          setTimeout(() => chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.loadEventFired', {}), 5);
        }
        return { id: 11, windowId: 5, url: topUrl, title: '流水线', active: true, status: 'complete', groupId: -1, incognito: false };
      },
    },
    onCdp: async (method, params) => {
      if (method === 'Page.getFrameTree') {
        frameTreeCalls++;
        return {
          frameTree: {
            frame: { id: 'main-frame', url: topUrl },
            childFrames: childFrameIds.map(fid => ({
              frame: { id: fid, parentId: 'main-frame', url: `https://devops.sg.bk2game.com/pipeline/${fid}`, name: 'iframe-box' },
            })),
          },
        };
      }
      if (method === 'Page.createIsolatedWorld') {
        const id = ++nextCtxId;
        ctxToFrame.set(id, params?.frameId || 'main-frame');
        return { executionContextId: id };
      }
      if (method === 'DOM.getFrameOwner') return { backendNodeId: 500 };
      if (method === 'DOM.getBoxModel') return { model: { content: [0, 40, 1280, 40, 1280, 760, 0, 760] } };
      if (method === 'Runtime.evaluate') {
        const expr = String(params?.expression || '');
        const fid = ctxToFrame.get(params?.contextId) || 'main-frame';
        if (expr === 'document.readyState') return { result: { value: 'complete' } };
        if (expr.includes('return "iframe_loading"')) {
          return { result: { value: topBlank === 'iframe_loading' ? 'iframe_loading' : (topBlank ? 'blank' : 'ready') } };
        }
        if (expr.includes('__novaBrowser.locateTarget(')) {
          if (fid === 'main-frame') return { result: { value: { notFound: true, reason: 'main miss' } } };
          if (!childFrameIds.includes(fid)) throw Error('Cannot find context with specified id');
          return { result: { value: { id: 77, x: 120, y: 80, rect: [80, 60, 80, 40], tag: 'button', name: '执行' } } };
        }
        if (expr.includes('__novaBrowser.evalCode(')) {
          return { result: { value: { ok: true, value: `eval-in:${fid}` } } };
        }
        if (expr.includes('__novaBrowser.observe(')) {
          return {
            result: {
              value: {
                url: topUrl,
                title: '流水线',
                readyState: 'complete',
                viewport: [1568, 733, 1],
                scroll: [0, 0, 1568, 733],
                hasIframes: childFrameIds.length > 0,
                items: [],
                text: fid === 'main-frame' ? (topBlank ? '' : 'DataBrain\n流水线') : (childTextByFrame.get(fid) || ''),
              },
            },
          };
        }
        if (expr.includes('__novaBrowser.waitUntilInPage(') || expr.includes('__novaBrowser.checkExpect(')) {
          const m = expr.match(/(?:waitUntilInPage|checkExpect)\((\{[^}]*\})/);
          const spec = m ? JSON.parse(m[1]) : {};
          if (fid !== 'main-frame' && !childFrameIds.includes(fid)) {
            throw Error('Cannot find context with specified id');
          }
          const bodyText = fid === 'main-frame' ? (topBlank ? '' : 'DataBrain\n流水线') : (childTextByFrame.get(fid) || '');
          const curUrl = fid === 'main-frame' ? topUrl : `https://devops.sg.bk2game.com/pipeline/${fid}`;
          const checks = [];
          let ok = true;
          if (spec.urlContains) {
            const pass = curUrl.includes(spec.urlContains);
            checks.push({ kind: 'urlContains', expected: spec.urlContains, ok: pass });
            if (!pass) ok = false;
          }
          if (spec.text) {
            const pass = bodyText.includes(spec.text);
            checks.push({ kind: 'text', expected: spec.text, ok: pass });
            if (!pass) ok = false;
          }
          if (spec.goneText) {
            const pass = !bodyText.includes(spec.goneText);
            checks.push({ kind: 'goneText', expected: spec.goneText, ok: pass });
            if (!pass) ok = false;
          }
          return {
            result: {
              value: {
                ok,
                checks,
                detail: ok ? 'all checks passed' : `未满足：${JSON.stringify(spec)}`,
                hasIframes: fid === 'main-frame' ? childFrameIds.length > 0 : false,
              },
            },
          };
        }
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__getState = getState; globalThis.__waitForLoad = waitForLoad;', scope);
  const inv = await scope.__exec('tabs', {});
  const tabTag = inv.tabs[0].tag;

  // 1. Reproduce exact 25s bug: goto returns while blank (st.allFrames is empty), then SPA mounts
  //    iframe-box after 40ms with "intelligence-pc-backend" -> wait_until MUST succeed in < 600ms!
  childFrameIds = [];
  topBlank = true;
  await scope.__exec('goto', { tabTag, url: topUrl, viewOpts: { screenshot: false } });
  const st = scope.__getState(11);
  assert.equal(st.allFrames.size, 0, 'precondition: blank goto left allFrames empty');

  setTimeout(() => {
    topBlank = false;
    childFrameIds = ['iframe-3287FD51'];
    childTextByFrame.set('iframe-3287FD51', '流水线名称：intelligence-pc-backend\nintelligence-pc-backend【test】');
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.frameAttached', { frameId: 'iframe-3287FD51', parentFrameId: 'main-frame' });
  }, 40);

  const t1 = Date.now();
  const r1 = await scope.__exec('act', {
    tabTag,
    steps: [{ op: 'wait_until', text: 'intelligence-pc-backend', timeoutMs: 25000 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r1.ok, true, `wait_until must discover dynamically mounted iframe instead of timing out: ${r1.error}`);
  assert.ok(Date.now() - t1 < 1200, `must match promptly after iframe mounts, took ${Date.now() - t1}ms`);
  assert.ok(st.allFrames.has('iframe-3287FD51'), 'allFrames must contain newly discovered iframe');

  // 1b. Same scenario WITHOUT Page.frameAttached event (only hasIframes: true from checkExpect/waitUntilInPage):
  //     clear allFrames + framesDirty=false, then mount iframe -> wait_until MUST still refresh & match!
  st.allFrames.clear();
  st.framesDirty = false;
  childFrameIds = ['iframe-NO-EVENT'];
  childTextByFrame.set('iframe-NO-EVENT', 'no-event-iframe-ready');
  const t1b = Date.now();
  const r1b = await scope.__exec('act', {
    tabTag,
    steps: [{ op: 'wait_until', text: 'no-event-iframe-ready', timeoutMs: 10000 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r1b.ok, true, `wait_until must refresh frames via hasIframes hint even without Page.frameAttached: ${r1b.error}`);
  assert.ok(Date.now() - t1b < 1000, `hasIframes hint refresh must be fast, took ${Date.now() - t1b}ms`);

  // 2. Frame swap mid-wait: st.allFrames has stale frameId -> replaced with new frameId without intermediate observe!
  childFrameIds = ['iframe-NEW-9999'];
  childTextByFrame.clear();
  childTextByFrame.set('iframe-NEW-9999', '执行预览 GIT_BRANCH');
  // Simulate stale cache (no frameAttached emitted yet) — evalError on stale frame triggers immediate refresh!
  const t2 = Date.now();
  const r2 = await scope.__exec('act', {
    tabTag,
    steps: [
      { op: 'wait_until', urlContains: '/console/pipeline/', text: '执行预览', timeoutMs: 10000 },
      { op: 'expect', urlContains: '/console/pipeline/', text: '执行预览' },
    ],
    viewOpts: { screenshot: false },
  });
  assert.equal(r2.ok, true, `stale frameId swap + top-url/child-text combo must succeed: ${r2.error}`);
  assert.equal(r2.verified, true, 'expect after frame swap must pass');
  assert.ok(Date.now() - t2 < 1000, `frame swap refresh must be fast, took ${Date.now() - t2}ms`);

  // 3. goneText in child iframe: wait_until(goneText="加载中") must NOT pass prematurely while iframe still shows "加载中"!
  childTextByFrame.set('iframe-NEW-9999', '加载中...');
  let clearedAt = 0;
  setTimeout(() => {
    clearedAt = Date.now();
    childTextByFrame.set('iframe-NEW-9999', '构建完成');
  }, 180);
  const r3 = await scope.__exec('act', {
    tabTag,
    steps: [{ op: 'wait_until', goneText: '加载中', timeoutMs: 5000 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r3.ok, true, `goneText in child iframe must pass once cleared: ${r3.error}`);
  assert.ok(clearedAt > 0 && Date.now() >= clearedAt, 'wait_until(goneText) must wait until child iframe clears text');

  // 4. waitForLoad SPA blank-shell & dominant iframe_loading settle: wakes immediately on frame attach!
  topBlank = true;
  st.loading = false;
  st.netInFlight.set('req-bootstrap-1', { startedAt: Date.now(), frameId: 'main-frame', sessionId: null });
  let mountedAt = 0;
  setTimeout(() => {
    mountedAt = Date.now();
    topBlank = false;
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.frameAttached', { frameId: 'iframe-SPA', parentFrameId: 'main-frame' });
  }, 90);
  const t4 = Date.now();
  await scope.__waitForLoad(11, 3500);
  const waitMs4 = Date.now() - t4;
  st.netInFlight.clear();
  assert.ok(mountedAt > 0 && Date.now() >= mountedAt, 'waitForLoad must wait past blank SPA shell while bootstrap XHR is active');
  assert.ok(waitMs4 < 600, `waitForLoad must wake promptly once SPA mounts, took ${waitMs4}ms`);

  // 4b. Dominant same-origin iframe_loading settles even when netInFlight is empty (e.g. iframe loading Document/Script)!
  topBlank = 'iframe_loading';
  st.loading = false;
  st.framesDirty = true;
  let iframeReadyAt = 0;
  setTimeout(() => {
    iframeReadyAt = Date.now();
    topBlank = false;
    chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.frameNavigated', { frame: { id: 'iframe-SPA', parentId: 'main-frame', url: 'https://devops.sg.bk2game.com/pipeline/ready' } });
  }, 90);
  const t4b = Date.now();
  await scope.__waitForLoad(11, 3500);
  assert.ok(iframeReadyAt > 0 && Date.now() >= iframeReadyAt, 'waitForLoad must wait while dominant iframe is still loading');
  assert.ok(Date.now() - t4b < 600, `iframe_loading settle must wake promptly, took ${Date.now() - t4b}ms`);

  // 5. netInFlight leak prevention: SSE (text/event-stream), child iframe detach, and >15s stale long-poll
  //    must NOT block wait_until(networkIdle: true) or inflate activeRequests!
  st.netInFlight.clear();
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.requestWillBeSent', { requestId: 'sse-1', type: 'Fetch', frameId: 'main-frame', request: { url: 'https://app/events', method: 'GET' } });
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.responseReceived', { requestId: 'sse-1', response: { status: 200, mimeType: 'text/event-stream; charset=utf-8' } });
  assert.equal(st.netInFlight.has('sse-1'), false, 'SSE stream must be evicted from netInFlight on responseReceived');

  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Network.requestWillBeSent', { requestId: 'child-xhr-1', type: 'XHR', frameId: 'iframe-DETACH', request: { url: 'https://app/sub', method: 'GET' } });
  assert.equal(st.netInFlight.has('child-xhr-1'), true);
  chrome.debugger.onEvent.emit({ tabId: 11 }, 'Page.frameDetached', { frameId: 'iframe-DETACH' });
  assert.equal(st.netInFlight.has('child-xhr-1'), false, 'detached child iframe XHR must be pruned from netInFlight');

  st.netInFlight.set('stale-longpoll-1', { startedAt: Date.now() - 20_000, frameId: 'main-frame', sessionId: null });
  const t5 = Date.now();
  const r5 = await scope.__exec('act', {
    tabTag,
    steps: [{ op: 'wait_until', networkIdle: true, timeoutMs: 5000 }],
    viewOpts: { screenshot: false },
  });
  assert.equal(r5.ok, true, `networkIdle must succeed once SSE/detached/stale requests are pruned: ${r5.error}`);
  assert.ok(Date.now() - t5 < 1000, `networkIdle with pruned leaks must pass quickly, took ${Date.now() - t5}ms`);

  // 6. resolveStepTarget & eval(frameId) dynamically refresh stale/empty allFrames!
  st.allFrames.clear();
  st.framesDirty = true;
  childFrameIds = ['iframe-DYN-TARGET'];
  const evalFresh = await scope.__exec('eval', { tabTag, frameId: 'iframe-DYN-TARGET', code: '1+1' });
  assert.equal(evalFresh.ok, true, `eval(frameId) must refresh allFrames on miss: ${evalFresh.error}`);
  assert.equal(evalFresh.value, 'eval-in:iframe-DYN-TARGET');

  st.allFrames.clear();
  st.framesDirty = true;
  const rClick = await scope.__exec('act', {
    tabTag,
    steps: [{ op: 'click', target: { role: 'button', name: '执行' } }],
    viewOpts: { screenshot: false },
  });
  assert.equal(rClick.ok, true, `resolveStepTarget must refresh empty/dirty allFrames: ${rClick.error}`);
  assert.ok(frameTreeCalls >= 3);
});

test('page_runtime.js checkExpect and waitUntilInPage inspect same-origin iframes and yield early on cross-origin iframes', async () => {
  const dom = createSpatialDom(1280, 800);
  const shell = dom.makeEl('DIV', { text: 'DataBrain 流水线', rect: [0, 0, 1280, 40] });
  const sameOriginIframe = dom.makeEl('IFRAME', { rect: [0, 40, 1280, 760], attrs: { src: 'https://devops.sg.bk2game.com/pipeline/list' } });
  let childBodyText = '加载中...';
  const childDoc = {
    location: { href: 'https://devops.sg.bk2game.com/pipeline/list?filter=intelligence-pc-backend' },
    body: { get innerText() { return childBodyText; } },
    querySelectorAll(sel) {
      if (sel === '.target-row' && childBodyText.includes('intelligence-pc-backend')) {
        return [{ nodeType: 1, getBoundingClientRect: () => ({ width: 200, height: 32 }), hasAttribute: () => false }];
      }
      return [];
    },
  };
  sameOriginIframe.contentDocument = childDoc;
  dom.body.append(shell, sameOriginIframe);
  const rt = await bootPageRuntime(dom);

  // 1. Same-origin iframe "加载中..." blocks goneText, then passes once iframe updates to target text + selector!
  const before = rt.checkExpect({ text: 'intelligence-pc-backend', goneText: '加载中' });
  assert.equal(before.ok, false);
  assert.equal(before.hasIframes, true);

  setTimeout(() => { childBodyText = 'intelligence-pc-backend【test】'; }, 60);
  const waited = await rt.waitUntilInPage({ text: 'intelligence-pc-backend', goneText: '加载中', selector: '.target-row' }, 1500);
  assert.equal(waited.ok, true, `waitUntilInPage must match same-origin iframe content: ${JSON.stringify(waited)}`);
  assert.equal(waited.hasIframes, true);

  // 2. Cross-origin iframe (contentDocument throws SecurityError) causes waitUntilInPage to yield immediately with hasCrossOriginIframe: true!
  const domX = createSpatialDom(1280, 800);
  const xIframe = domX.makeEl('IFRAME', { rect: [0, 40, 1280, 760], attrs: { src: 'https://cross-origin.example/app' } });
  Object.defineProperty(xIframe, 'contentDocument', {
    get() { throw new Error('SecurityError: Blocked a frame with origin'); },
    configurable: true,
  });
  domX.body.append(xIframe);
  const rtX = await bootPageRuntime(domX);
  const tx = Date.now();
  const rx = await rtX.waitUntilInPage({ text: 'CrossOriginReady' }, 2500);
  assert.equal(rx.ok, false);
  assert.equal(rx.hasIframes, true);
  assert.equal(rx.hasCrossOriginIframe, true);
  assert.ok(Date.now() - tx < 300, `cross-origin iframe must yield immediately for CDP polling instead of waiting 2500ms, took ${Date.now() - tx}ms`);

  // 3. Whitespace/NBSP normalization + visible input value/placeholder matching (skipping hidden/password)!
  const domTxt = createSpatialDom(1280, 800);
  const lbl = domTxt.makeEl('DIV', { text: '流水线名称：\n\u00a0 intelligence-pc-backend', rect: [20, 20, 300, 30] });
  const searchTa = domTxt.makeEl('TEXTAREA', { rect: [20, 60, 300, 32], attrs: { placeholder: '流水线名称/创建人/流水线组/标签' } });
  const branchInput = domTxt.makeEl('INPUT', { rect: [20, 100, 200, 32], value: 'release/2026-q4' });
  const secretInput = domTxt.makeEl('INPUT', { rect: [20, 140, 200, 32], value: 'SUPER_SECRET_PWD', attrs: { type: 'password' } });
  secretInput.type = 'password';
  domTxt.body.append(lbl, searchTa, branchInput, secretInput);
  const rtTxt = await bootPageRuntime(domTxt);
  assert.equal(rtTxt.checkExpect({ text: '流水线名称： intelligence-pc-backend' }).ok, true, 'whitespace/NBSP normalized text must match');
  assert.equal(rtTxt.checkExpect({ text: '流水线名称/创建人/流水线组/标签' }).ok, true, 'visible textarea placeholder must satisfy positive text');
  assert.equal(rtTxt.checkExpect({ text: 'release/2026-q4' }).ok, true, 'visible input value must satisfy positive text');
  assert.equal(rtTxt.checkExpect({ text: 'SUPER_SECRET_PWD' }).ok, false, 'password input value must NEVER match text predicate');
  assert.equal(rtTxt.checkExpect({ goneText: '流水线名称/创建人' }).ok, true, 'input placeholder must NOT block goneText');
});

test('cookies_export and origin_storage_export are read-only and export both localStorage and sessionStorage', async () => {
  const src = await readFile(new URL('./worker.js', import.meta.url), 'utf8');
  const contentSrc = await readFile(new URL('./content.js', import.meta.url), 'utf8');

  // 1. content.js exports both localStorage (pairs) and sessionStorage (sessionPairs).
  const listeners = [];
  const mkStore = map => ({
    get length() { return Object.keys(map).length; },
    key: i => Object.keys(map)[i] ?? null,
    getItem: k => (k in map ? map[k] : null),
  });
  const contentScope = {
    window: null,
    location: { origin: 'https://iwiki.woa.com' },
    localStorage: mkStore({ ls_token: 'L1' }),
    sessionStorage: mkStore({ ss_token: 'S1' }),
    chrome: { runtime: { onMessage: { addListener: fn => listeners.push(fn) } } },
  };
  contentScope.window = contentScope;
  contentScope.top = contentScope;
  runInNewContext(contentSrc, contentScope);
  assert.equal(listeners.length, 1);
  let contentReply = null;
  listeners[0]({ type: 'nova-storage-export' }, {}, r => { contentReply = r; });
  assert.equal(contentReply?.ok, true);
  assert.deepEqual(Array.from(contentReply.pairs, p => Array.from(p)), [['ls_token', 'L1']]);
  assert.deepEqual(Array.from(contentReply.sessionPairs, p => Array.from(p)), [['ss_token', 'S1']]);

  // 2. worker.js READONLY_OPS includes cookies_export & origin_storage_export, and origin_storage_export returns sessionPairs via both messaging and CDP fallback.
  let sendMessageResult = { ok: true, pairs: [['a', '1']], sessionPairs: [['b', '2']] };
  const { scope } = createHarness({
    tabs: {
      query: async () => [{ id: 11, windowId: 5, url: 'https://iwiki.woa.com/p/123', title: 'iWiki', active: true, status: 'complete', groupId: -1, incognito: false }],
      sendMessage: async () => {
        if (sendMessageResult instanceof Error) throw sendMessageResult;
        return sendMessageResult;
      },
    },
    onCdp: async (method, params) => {
      if (method === 'Runtime.evaluate' && String(params?.expression || '').includes('sessionStorage')) {
        return { result: { value: JSON.stringify({ pairs: [['fb_l', '1']], sessionPairs: [['fb_s', '2']] }) } };
      }
      return undefined;
    },
  });
  runInNewContext(src + '\nglobalThis.__exec = executeCommand; globalThis.__readonly = READONLY_OPS;', scope);
  assert.equal(scope.__readonly.has('cookies_export'), true, 'cookies_export must not queue behind cmdQueue');
  assert.equal(scope.__readonly.has('origin_storage_export'), true, 'origin_storage_export must not queue behind cmdQueue');

  const viaMsg = await scope.__exec('origin_storage_export', { origin: 'https://iwiki.woa.com' });
  assert.deepEqual(JSON.parse(JSON.stringify(viaMsg)), { pairs: [['a', '1']], sessionPairs: [['b', '2']] });

  sendMessageResult = new Error('no content script');
  const viaCdp = await scope.__exec('origin_storage_export', { origin: 'https://iwiki.woa.com' });
  assert.deepEqual(JSON.parse(JSON.stringify(viaCdp)), { pairs: [['fb_l', '1']], sessionPairs: [['fb_s', '2']] });
});


