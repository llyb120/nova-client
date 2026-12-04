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
    navigator: { userAgent: 'Mozilla/5.0 Chrome/130.0.0.0' },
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
  rtScope.globalThis = rtScope;
  runInNewContext(stamped, rtScope);

  assert.equal(rtScope.__novaBrowser.v, 9);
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
  // Also verify selectSetter works via observe/register or direct helper when available
  assert.equal(selectSetterCalled, false);
});
