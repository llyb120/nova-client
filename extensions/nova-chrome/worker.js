// Nova Chrome Extension v0.2.12 — Persistent WebSocket (JSON + Binary JPEG) + Atomic Pointer-Driven CDP Executor.
// Receives hash-stamped page_runtime.js from Nova on WS hello (single source of truth).
let model, loading;
const sockets = new Map(); // origin -> { ws, open, binaryFrames, callHost }
const reconnects = new Map();
const connecting = new Set();
let pageRuntime = '';
let pageRuntimeHash = '';

const attached = new Set();
const attaching = new Map(); // tabId -> Promise (per-tab idempotent attach lock)
const tabState = new Map();
const navigationOpeners = new Map();
const groupLocks = new Map(); // windowId -> Promise
const idleTimers = new Map();
const cancelledCmds = new Set();
const cancelWaiters = new Map(); // cmdId -> Set<fn>
let tabMutationSeq = 0;
const IDLE_DETACH_MS = 300000;
const DEVTOOLS_IDLE_DETACH_MS = 900000;
const DEVTOOLS_LIMIT = 500;
const XHR_META_LIMIT = 100;
const READONLY_OPS = new Set(['status', 'tabs', 'downloads', 'debug']);
const DATE_LIKE_TYPES = new Set(['date', 'time', 'datetime-local', 'month', 'week']);
const DIALOG_ABORT_TAG = '__NOVA_DIALOG_INTERRUPTED__';

function makeCancelToken(cmdId) {
  if (!cmdId) return { isCancelled: () => false, sleep: ms => sleep(ms) };
  return {
    id: cmdId,
    isCancelled: () => cancelledCmds.has(cmdId),
    sleep(ms) {
      if (cancelledCmds.has(cmdId)) return Promise.resolve(true);
      return new Promise(resolve => {
        let done = false;
        const finish = aborted => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          cancelWaiters.get(cmdId)?.delete(onCancel);
          resolve(aborted);
        };
        const onCancel = () => finish(true);
        let set = cancelWaiters.get(cmdId);
        if (!set) { set = new Set(); cancelWaiters.set(cmdId, set); }
        set.add(onCancel);
        const timer = setTimeout(() => finish(false), ms);
      });
    },
  };
}

function triggerCancel(cmdId) {
  if (!cmdId) return;
  cancelledCmds.add(cmdId);
  const waiters = cancelWaiters.get(cmdId);
  if (waiters) {
    for (const fn of [...waiters]) fn();
    cancelWaiters.delete(cmdId);
  }
}

const ready = () => (loading ??= chrome.storage.session.get(['model', 'pageRuntime', 'pageRuntimeHash']).then(({ model: saved, pageRuntime: rt, pageRuntimeHash: rth }) => {
  model = saved ?? { clientId: crypto.randomUUID(), next: 1, tabs: {} };
  if (!pageRuntime && typeof rt === 'string' && rt) {
    pageRuntime = rt;
    pageRuntimeHash = typeof rth === 'string' ? rth : '';
  }
  return model;
}));
const save = () => chrome.storage.session.set({ model });
const sleep = ms => new Promise(r => setTimeout(r, ms));
const permittedUrl = url => /^https?:\/\//i.test(url || '') || url === 'about:blank';
const clip = (s, max = 2000) => { s = String(s ?? ''); return s.length > max ? s.slice(0, max) + `…(+${s.length - max})` : s; };

function getState(tabId) {
  let st = tabState.get(tabId);
  if (!st) {
    st = {
      mainFrameId: '',
      contexts: new Map(),
      worldReady: new Set(),
      loading: false,
      detached: false,
      dialogSeq: 0,
      dialog: null,
      dialogWaiters: new Set(),
      fileChooser: null,
      loadWaiters: [],
      cursor: null,
      cursorActive: false,
      childFrames: new Map(), // targetId -> { sessionId, targetInfo }
      allFrames: new Map(), // frameId -> { frameId, sessionId, chain, url, title }
      frameRoutes: new Map(), // elementId -> { frameId, sessionId, chain }
      axRoutes: new Map(), // elementId -> { backendNodeId, x, y, rect, role, name }
      overlayFrame: null,
      scrollFrame: null,
      devtools: null,
      xhrMeta: new Map(), // lightweight always-on Fetch/XHR metadata ring buffer (max 100)
      netInFlight: new Set(), // active Fetch/XHR requestIds
    };
    tabState.set(tabId, st);
  }
  return st;
}

function abortDialogWaiters(tabId) {
  const st = tabState.get(tabId);
  if (!st || !st.dialogWaiters.size) return;
  for (const fn of [...st.dialogWaiters]) fn();
  st.dialogWaiters.clear();
}

function notifyLoad(tabId) {
  const st = tabState.get(tabId);
  if (!st) return;
  const waiters = st.loadWaiters.splice(0);
  for (const fn of waiters) fn();
}

async function inventory() {
  await ready();
  const tabs = await chrome.tabs.query({});
  const ids = new Set(tabs.map(t => String(t.id)));
  let dirty = false;
  for (const id of Object.keys(model.tabs)) {
    if (!ids.has(id)) {
      delete model.tabs[id];
      dirty = true;
    }
  }
  for (const tab of tabs) {
    if (!model.tabs[tab.id]) {
      model.tabs[tab.id] = { tag: `C${model.next++}-${model.clientId.replaceAll('-', '').slice(0, 8)}` };
      dirty = true;
    }
  }
  if (dirty) await save();
  return tabs.map(tab => {
    const openerId = navigationOpeners.get(tab.id) ?? tab.openerTabId;
    const url = tab.url || tab.pendingUrl || '';
    return {
      tag: model.tabs[tab.id].tag,
      title: tab.title || '',
      url,
      active: Boolean(tab.active),
      incognito: Boolean(tab.incognito),
      loading: tab.status !== 'complete' || Boolean(tab.pendingUrl),
      controllable: permittedUrl(url),
      openerTag: model.tabs[openerId]?.tag ?? null,
    };
  });
}

async function resolveTag(tag) {
  await ready();
  if (typeof tag !== 'string' || !tag) throw Error('缺少 tabTag');
  const entry = Object.entries(model.tabs).find(([, v]) => v.tag === tag);
  if (!entry) throw Error(`标签 ${tag} 不存在或已关闭`);
  return chrome.tabs.get(Number(entry[0]));
}

function checkUrl(value) {
  const url = new URL(value);
  if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) {
    throw Error('只允许不含凭据的 HTTP(S) 地址');
  }
  return url.href;
}

async function cdp(tabId, method, params = {}, sessionId = null, timeoutMs = 10000, opts = null) {
  const target = sessionId ? { tabId, sessionId } : { tabId };
  const abortOnDialog = Boolean(opts?.abortOnDialog);
  const st = abortOnDialog ? tabState.get(tabId) : null;
  if (abortOnDialog && st?.dialog) {
    const err = Error(DIALOG_ABORT_TAG);
    err.code = DIALOG_ABORT_TAG;
    throw err;
  }
  let timer;
  let onDialog;
  const races = [
    chrome.debugger.sendCommand(target, method, params),
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(Error(`CDP ${method} 超时`)), timeoutMs);
    }),
  ];
  if (abortOnDialog && st) {
    races.push(new Promise((_, reject) => {
      onDialog = () => {
        const err = Error(DIALOG_ABORT_TAG);
        err.code = DIALOG_ABORT_TAG;
        reject(err);
      };
      st.dialogWaiters.add(onDialog);
    }));
  }
  try {
    return await Promise.race(races);
  } finally {
    clearTimeout(timer);
    if (onDialog && st) st.dialogWaiters.delete(onDialog);
  }
}

function forget(tabId) {
  const st = tabState.get(tabId);
  if (st) {
    st.loading = false;
    st.detached = true;
    st.dialog = null;
    st.fileChooser = null;
    abortDialogWaiters(tabId);
    notifyLoad(tabId);
  }
  attached.delete(tabId);
  tabState.delete(tabId);
  clearTimeout(idleTimers.get(tabId));
  idleTimers.delete(tabId);
}

async function dismissTabCursor(tabId, immediate = false) {
  const st = tabState.get(tabId);
  if (!st) return;
  st.cursorActive = false;
  if (!st.mainFrameId || !attached.has(tabId)) return;
  await evalFrame(tabId, null, st.mainFrameId, `__novaBrowser?.cursor?.dismiss?.(${immediate ? 'true' : 'false'})`).catch(() => {});
}

async function detach(tabId) {
  const was = attached.has(tabId);
  if (was) await dismissTabCursor(tabId, true);
  forget(tabId);
  if (was) await chrome.debugger.detach({ tabId }).catch(() => {});
}

async function ensureNovaGroup(windowId) {
  const groups = (await chrome.tabGroups?.query?.({ windowId, title: 'Nova' })) || [];
  if (!groups.length) return null;
  const [primary, ...duplicates] = groups;
  for (const dup of duplicates) {
    const dupTabs = await chrome.tabs.query({ windowId, groupId: dup.id }).catch(() => []);
    const tabIds = dupTabs.map(t => t.id).filter(Number.isInteger);
    if (tabIds.length) {
      await chrome.tabs.group({ tabIds, groupId: primary.id }).catch(() => {});
    }
  }
  return primary;
}

async function markTab(tab) {
  if (!tab?.id || !chrome.tabGroups?.query) return;
  const initial = await chrome.tabs.get(tab.id).catch(() => tab);
  const windowId = initial?.windowId;
  if (!initial?.id || windowId === undefined) return;
  const run = async () => {
    const primary = await ensureNovaGroup(windowId);
    const fresh = await chrome.tabs.get(initial.id).catch(() => initial);
    if (!fresh?.id || fresh.windowId !== windowId) return;
    if (fresh.groupId !== undefined && fresh.groupId !== -1) return;
    if (primary) {
      await chrome.tabs.group({ tabIds: fresh.id, groupId: primary.id });
    } else {
      const groupId = await chrome.tabs.group({ tabIds: fresh.id, createProperties: { windowId } });
      await chrome.tabGroups.update(groupId, { title: 'Nova', color: 'blue' });
    }
  };
  const prev = groupLocks.get(windowId) || Promise.resolve();
  const next = prev.then(run, run).catch(() => {});
  groupLocks.set(windowId, next);
  await next;
  if (groupLocks.get(windowId) === next) groupLocks.delete(windowId);
}

function refreshIdleDetach(tabId) {
  clearTimeout(idleTimers.get(tabId));
  const hasDevtools = Boolean(tabState.get(tabId)?.devtools);
  const ttl = hasDevtools ? DEVTOOLS_IDLE_DETACH_MS : IDLE_DETACH_MS;
  idleTimers.set(tabId, setTimeout(() => {
    void detach(tabId);
  }, ttl));
}

async function attach(tab, shouldMark = true) {
  if (attached.has(tab.id)) {
    refreshIdleDetach(tab.id);
    return getState(tab.id);
  }
  // Per-tab idempotent attach lock prevents concurrent debug/view calls colliding on chrome.debugger.attach!
  const inFlight = attaching.get(tab.id);
  if (inFlight) return inFlight;

  const task = (async () => {
    try {
      await chrome.debugger.attach({ tabId: tab.id }, '1.3');
    } catch (err) {
      const msg = String(err?.message || err);
      if (msg.includes('Another debugger is already attached')) {
        throw Error('该标签页已打开 DevTools 或被其他调试器占用，请关闭该标签页的开发者工具或新建标签页重试');
      }
      throw err;
    }

    const st = getState(tab.id);
    st.detached = false;
    try {
      if (shouldMark) await markTab(tab);
      await cdp(tab.id, 'Page.enable', {});
      await cdp(tab.id, 'Page.setInterceptFileChooserDialog', { enabled: true }).catch(() => {});
      await cdp(tab.id, 'Runtime.enable', {}).catch(() => {});
      await cdp(tab.id, 'Network.enable', { maxTotalBufferSize: 4 * 1024 * 1024, maxResourceBufferSize: 1024 * 1024 }).catch(() => {});
      if (pageRuntime) {
        await cdp(tab.id, 'Page.addScriptToEvaluateOnNewDocument', { source: pageRuntime, worldName: 'nova' }).catch(() => {});
      }
      const tree = await cdp(tab.id, 'Page.getFrameTree', {});
      st.mainFrameId = tree?.frameTree?.frame?.id || '';
      attached.add(tab.id);
      refreshIdleDetach(tab.id);
    } catch (err) {
      forget(tab.id);
      await chrome.debugger.detach({ tabId: tab.id }).catch(() => {});
      throw err;
    }

    // Bounded fast settle for Chrome's debugging infobar resize (max 220ms instead of old 800ms!).
    const resizeExpr = `new Promise(done=>{let t;const fin=()=>{clearTimeout(t);clearTimeout(c);removeEventListener('resize',onR);done(1)};` +
      `const onR=()=>{clearTimeout(t);t=setTimeout(fin,80)};const c=setTimeout(fin,220);addEventListener('resize',onR);t=setTimeout(fin,140)})`;
    await cdp(tab.id, 'Runtime.evaluate', { expression: resizeExpr, awaitPromise: true, silent: true }, null, 500, { abortOnDialog: true }).catch(() => {});
    return st;
  })();

  attaching.set(tab.id, task);
  try {
    return await task;
  } finally {
    if (attaching.get(tab.id) === task) attaching.delete(tab.id);
  }
}

async function ensureWorld(tabId, cdpSessionId, frameId) {
  const st = getState(tabId);
  const key = `${cdpSessionId || ''}:${frameId}`;
  let ctx = null;
  if (st.contexts.has(key)) {
    const existing = st.contexts.get(key);
    if (st.worldReady.has(existing)) return existing;
    if (!pageRuntime) {
      ctx = existing;
    } else {
      const probeExpr = pageRuntimeHash
        ? `globalThis.__novaBrowser?.h === ${JSON.stringify(pageRuntimeHash)}`
        : 'globalThis.__novaBrowser?.v >= 9';
      const probe = await cdp(tabId, 'Runtime.evaluate', {
        expression: probeExpr,
        contextId: existing,
        returnByValue: true,
        silent: true,
      }, cdpSessionId, 4000, { abortOnDialog: true }).catch(() => null);
      if (probe?.result?.value === true) {
        ctx = existing;
      } else if (probe !== null) {
        await cdp(tabId, 'Runtime.evaluate', { expression: pageRuntime, contextId: existing, returnByValue: false }, cdpSessionId, 8000, { abortOnDialog: true });
        ctx = existing;
      } else {
        st.contexts.delete(key);
      }
    }
  }
  if (!ctx) {
    const created = await cdp(tabId, 'Page.createIsolatedWorld', { frameId, worldName: 'nova' }, cdpSessionId);
    ctx = created?.executionContextId;
    if (!ctx) throw Error('无法创建页面隔离上下文');
    if (pageRuntime) {
      // Dynamic runtimeHash stamp replaces fixed v===8 so any runtime hot-upgrade takes effect immediately!
      const probeExpr = pageRuntimeHash
        ? `globalThis.__novaBrowser?.h === ${JSON.stringify(pageRuntimeHash)}`
        : 'globalThis.__novaBrowser?.v >= 9';
      const probe = await cdp(tabId, 'Runtime.evaluate', {
        expression: probeExpr,
        contextId: ctx,
        returnByValue: true,
        silent: true,
      }, cdpSessionId, 4000, { abortOnDialog: true }).catch(() => null);
      if (probe?.result?.value !== true) {
        await cdp(tabId, 'Runtime.evaluate', { expression: pageRuntime, contextId: ctx, returnByValue: false }, cdpSessionId, 8000, { abortOnDialog: true });
      }
    }
  }
  st.worldReady.add(ctx);
  if (!cdpSessionId && frameId === st.mainFrameId && (st.cursorActive || st.cursor)) {
    const expr = st.cursorActive
      ? (st.cursor ? `__novaBrowser.cursor.show(${st.cursor[0]},${st.cursor[1]})` : '__novaBrowser.cursor.show()')
      : `__novaBrowser.cursor.sync(${st.cursor[0]},${st.cursor[1]})`;
    await cdp(tabId, 'Runtime.evaluate', { expression: expr, contextId: ctx }, null, 3000, { abortOnDialog: true }).catch(() => {});
  }
  st.contexts.set(key, ctx);
  return ctx;
}

async function evalFrame(tabId, cdpSessionId, frameId, expression, timeoutMs = 10000) {
  const st = getState(tabId);
  const key = `${cdpSessionId || ''}:${frameId}`;
  for (let attempt = 0; attempt < 2; attempt++) {
    const ctx = await ensureWorld(tabId, cdpSessionId, frameId);
    try {
      const res = await cdp(tabId, 'Runtime.evaluate', {
        expression,
        contextId: ctx,
        returnByValue: true,
        awaitPromise: true,
      }, cdpSessionId, timeoutMs, { abortOnDialog: true });
      if (res?.exceptionDetails) {
        const desc = res.exceptionDetails.exception?.description || res.exceptionDetails.text || '页面脚本错误';
        if (attempt === 0 && (desc.includes('__novaBrowser') || desc.includes('Cannot find context'))) {
          st.contexts.delete(key);
          st.worldReady.delete(ctx);
          continue;
        }
        throw Error(desc);
      }
      return res?.result?.value;
    } catch (err) {
      if (err?.code === DIALOG_ABORT_TAG || err?.message === DIALOG_ABORT_TAG) throw err;
      const msg = String(err?.message || err);
      if (attempt === 0 && (msg.includes('Cannot find context') || msg.includes('Execution context was destroyed'))) {
        st.contexts.delete(key);
        st.worldReady.delete(ctx);
        continue;
      }
      throw err;
    }
  }
  throw Error('页面上下文重建失败');
}

async function waitForLoad(tabId, budgetMs = 3500, cancelToken = null) {
  const st = getState(tabId);
  const deadline = Date.now() + budgetMs;
  while (Date.now() < deadline) {
    if (cancelToken?.isCancelled() || st.detached || st.dialog) return;
    const tab = await chrome.tabs.get(tabId).catch(() => null);
    if (!tab) return;
    const tabLoading = tab.status !== 'complete' || Boolean(tab.pendingUrl);
    if (!st.loading && !tabLoading) {
      if (!attached.has(tabId)) break;
      const rs = await cdp(tabId, 'Runtime.evaluate', { expression: 'document.readyState', returnByValue: true, silent: true }, null, 1500, { abortOnDialog: true })
        .then(r => r?.result?.value).catch(() => 'complete');
      if (rs === 'complete' || rs === 'interactive') break;
    }
    const left = Math.max(20, Math.min(120, deadline - Date.now()));
    await new Promise(resolve => {
      const timer = setTimeout(resolve, left);
      st.loadWaiters.push(() => { clearTimeout(timer); resolve(); });
    });
  }
  if (!cancelToken?.isCancelled() && !st.detached && !st.dialog && attached.has(tabId) && st.mainFrameId) {
    await evalFrame(tabId, null, st.mainFrameId, '__novaBrowser.waitQuiet(80, 220, 45)').catch(() => {});
  }
}

async function iframeTransform(tabId, chain) {
  let ox = 0, oy = 0, sx = 1, sy = 1;
  let clip = [0, 0, Infinity, Infinity];
  let hasClip = false;
  for (const { childFrameId, parentSessionId } of chain) {
    const owner = await cdp(tabId, 'DOM.getFrameOwner', { frameId: childFrameId }, parentSessionId);
    const resolved = await cdp(tabId, 'DOM.resolveNode', { backendNodeId: owner.backendNodeId }, parentSessionId);
    const objectId = resolved?.object?.objectId;
    if (!objectId) throw Error('框架元素不可访问');
    try {
      const rectRes = await cdp(tabId, 'Runtime.callFunctionOn', {
        objectId,
        returnByValue: true,
        functionDeclaration: 'function(){const r=this.getBoundingClientRect();const cs=getComputedStyle(this);const sx=this.offsetWidth?r.width/this.offsetWidth:1;const sy=this.offsetHeight?r.height/this.offsetHeight:1;const pl=parseFloat(cs.paddingLeft)||0,pt=parseFloat(cs.paddingTop)||0,pr=parseFloat(cs.paddingRight)||0,pb=parseFloat(cs.paddingBottom)||0;const bl=this.clientLeft||0,bt=this.clientTop||0;return [r.x+(bl+pl)*sx,r.y+(bt+pt)*sy,sx,sy,Math.max(0,(this.clientWidth-pl-pr)*sx),Math.max(0,(this.clientHeight-pt-pb)*sy)];}',
      }, parentSessionId);
      const arr = rectRes?.result?.value || [0, 0, 1, 1];
      const fx = arr[0] ?? 0, fy = arr[1] ?? 0, fsx = arr[2] ?? 1, fsy = arr[3] ?? 1;
      const fcw = arr[4] ?? Infinity, fch = arr[5] ?? Infinity;
      if (hasClip) {
        clip = [
          Math.max(fx, fx + clip[0] * fsx),
          Math.max(fy, fy + clip[1] * fsy),
          Math.min(fx + fcw, fx + clip[2] * fsx),
          Math.min(fy + fch, fy + clip[3] * fsy),
        ];
      } else {
        clip = [fx, fy, fx + fcw, fy + fch];
        hasClip = true;
      }
      ox = fx + ox * fsx;
      oy = fy + oy * fsy;
      sx *= fsx;
      sy *= fsy;
    } finally {
      await cdp(tabId, 'Runtime.releaseObject', { objectId }, parentSessionId).catch(() => {});
    }
  }
  return [ox, oy, sx, sy, clip];
}

function collectChildFrames(node, cdpSid, parentChain, out, frameSessions = null) {
  const curId = node?.frame?.id;
  if (curId && frameSessions) frameSessions.set(curId, { sessionId: cdpSid, chain: parentChain });
  for (const child of node?.childFrames || []) {
    const fid = child?.frame?.id;
    if (!fid) continue;
    const chain = [{ childFrameId: fid, parentSessionId: cdpSid }, ...parentChain];
    out.push({
      frameId: fid,
      sessionId: cdpSid,
      chain,
      url: child?.frame?.url || '',
      title: child?.frame?.name || '',
    });
    collectChildFrames(child, cdpSid, chain, out, frameSessions);
  }
}

async function resolveElement(tabId, id, actionKind = '') {
  const st = getState(tabId);
  const ax = st.axRoutes.get(Number(id));
  if (ax) {
    let box = await cdp(tabId, 'DOM.getBoxModel', { backendNodeId: ax.backendNodeId }, null, 2000).catch(() => null);
    let q = box?.model?.content || box?.model?.border;
    if (!Array.isArray(q) || q.length < 8) {
      await cdp(tabId, 'DOM.scrollIntoViewIfNeeded', { backendNodeId: ax.backendNodeId }, null, 1500).catch(() => {});
      box = await cdp(tabId, 'DOM.getBoxModel', { backendNodeId: ax.backendNodeId }, null, 2000).catch(() => null);
      q = box?.model?.content || box?.model?.border;
    }
    if (!Array.isArray(q) || q.length < 8) {
      throw Error(`元素 [${id}] 已消失或不可见，请重新查看视图`);
    }
    const xs = [q[0], q[2], q[4], q[6]], ys = [q[1], q[3], q[5], q[7]];
    const l = Math.min(...xs), r = Math.max(...xs), t = Math.min(...ys), b = Math.max(...ys);
    return { x: (l + r) * 0.5, y: (t + b) * 0.5, rect: [l, t, r - l, b - t], tag: ax.role, role: ax.role, name: ax.name, editable: ax.role === 'textbox' || ax.role === 'searchbox' || ax.role === 'combobox' };
  }
  const route = st.frameRoutes.get(Number(id));
  const expr = `__novaBrowser.resolve(${Number(id)},${JSON.stringify(actionKind)})`;
  if (route) {
    const val = await evalFrame(tabId, route.sessionId, route.frameId, expr);
    const [ox, oy, sx, sy] = await iframeTransform(tabId, route.chain);
    val.x = ox + val.x * sx;
    val.y = oy + val.y * sy;
    if (Array.isArray(val.rect) && val.rect.length === 4) {
      val.rect = [ox + val.rect[0] * sx, oy + val.rect[1] * sy, val.rect[2] * sx, val.rect[3] * sy];
    }
    return val;
  }
  return evalFrame(tabId, null, st.mainFrameId, expr);
}

const AX_INTERACTIVE_ROLES = new Set(['button', 'link', 'textbox', 'searchbox', 'combobox', 'checkbox', 'radio', 'switch', 'tab', 'menuitem', 'option']);

async function fallbackAxItems(tabId, baseOffset, vw, vh, st, existingItems = []) {
  const out = [];
  try {
    const res = await cdp(tabId, 'Accessibility.getFullAXTree', { depth: 16 }, null, 3000);
    const axNodes = Array.isArray(res?.nodes) ? res.nodes : [];
    const candidates = [];
    for (const node of axNodes) {
      if (candidates.length >= 160) break;
      if (node.ignored || !node.backendDOMNodeId) continue;
      const role = String(node.role?.value || '').toLowerCase();
      if (!AX_INTERACTIVE_ROLES.has(role)) continue;
      candidates.push({ backendNodeId: node.backendDOMNodeId, role, name: clip(node.name?.value || '', 100) });
    }
    const existingRects = existingItems.filter(it => Array.isArray(it.rect) && it.rect.length === 4).map(it => it.rect);
    let id = baseOffset;
    // 16-way parallel DOM.getBoxModel batches instead of serial N+1 stalls!
    for (let i = 0; i < candidates.length && out.length < 40; i += 16) {
      const batch = candidates.slice(i, i + 16);
      const boxes = await Promise.all(batch.map(c =>
        cdp(tabId, 'DOM.getBoxModel', { backendNodeId: c.backendNodeId }, null, 800).catch(() => null),
      ));
      for (let j = 0; j < batch.length && out.length < 40; j++) {
        const c = batch[j];
        const box = boxes[j];
        const q = box?.model?.border || box?.model?.content;
        if (!Array.isArray(q) || q.length < 8) continue;
        const xs = [q[0], q[2], q[4], q[6]], ys = [q[1], q[3], q[5], q[7]];
        const l = Math.min(...xs), r = Math.max(...xs), t = Math.min(...ys), b = Math.max(...ys);
        const w = r - l, h = b - t;
        if (w < 4 || h < 4 || r <= 0 || l >= vw || b <= 0 || t >= vh) continue;
        // Deduplicate against Light DOM items covering the same box
        if (existingRects.some(er => Math.abs(er[0] - l) <= 6 && Math.abs(er[1] - t) <= 6 && Math.abs(er[2] - w) <= 10 && Math.abs(er[3] - h) <= 10)) {
          continue;
        }
        const cx = Math.round((l + r) * 0.5), cy = Math.round((t + b) * 0.5);
        const rect = [Math.round(l), Math.round(t), Math.round(w), Math.round(h)];
        const itemId = ++id;
        st.axRoutes.set(itemId, { backendNodeId: c.backendNodeId, x: cx, y: cy, rect, role: c.role, name: c.name });
        const entry = { id: itemId, role: c.role, name: c.name, x: cx, y: cy, rect, inView: true };
        if (c.role === 'textbox' || c.role === 'searchbox' || c.role === 'combobox') entry.editable = true;
        out.push(entry);
      }
    }
  } catch {}
  return out;
}

async function ensureVisibleForShot(tab) {
  const fresh = await chrome.tabs.get(tab.id);
  const win = await chrome.windows.get(fresh.windowId);
  if (win.state === 'minimized') await chrome.windows.update(fresh.windowId, { state: 'normal' });
  if (!fresh.active) await chrome.tabs.update(fresh.id, { active: true });
}

function dialogViewPayload(tab, st) {
  return {
    url: tab.url || '',
    title: tab.title || '',
    readyState: 'interactive',
    viewport: [1280, 800, 1],
    scroll: [0, 0, 1280, 800],
    scrollInfo: null,
    cursor: st.cursor,
    focused: null,
    overlay: null,
    items: [],
    text: `[原生浏览器弹窗 (${st.dialog.type})] ${st.dialog.message || ''}\n请使用 browser_act 的 op="dialog"（accept=true/false，可选 promptText）处理该弹窗。`,
    observeMs: 0,
    screenshotB64: null,
    screenshotError: '原生弹窗阻塞中，处理弹窗后自动恢复截图',
    zoomCss: null,
    visualViewport: null,
    dialog: st.dialog,
    fileChooser: st.fileChooser,
    frames: [],
  };
}

async function doView(tab, opts = {}, cancelToken = null) {
  const st = await attach(tab);
  st.cursorActive = true;
  if (!st.mainFrameId) {
    const tree = await cdp(tab.id, 'Page.getFrameTree', {});
    st.mainFrameId = tree?.frameTree?.frame?.id || '';
  }

  // If a native JS dialog is blocking the renderer, do NOT hang in Runtime.evaluate; report immediately!
  if (st.dialog) return dialogViewPayload(tab, st);

  let zoomCss = opts.zoomRect || null;
  if (opts.zoomId !== undefined && opts.zoomId !== null) {
    try {
      const r = await resolveElement(tab.id, opts.zoomId);
      if (Array.isArray(r?.rect) && r.rect.length === 4) zoomCss = r.rect;
    } catch {}
  }

  const obsPayload = {
    scope: opts.scope || 'viewport',
    query: opts.query || '',
    maxItems: opts.maxItems || 100,
    maxTextChars: opts.maxTextChars ?? 3000,
    idOffset: 0,
    showCursor: true,
    ...(st.cursor ? { cursorX: st.cursor[0], cursorY: st.cursor[1] } : {}),
  };

  const isAutoShot = opts.screenshotAuto === true;
  const wantEagerShot = opts.screenshot !== false && !isAutoShot;

  // P1 fix: restore minimized window / activate background tab BEFORE running observe + captureScreenshot
  // so observe never computes layout/occlusion while document.hidden===true or pre-restore dimensions!
  if (wantEagerShot) {
    await ensureVisibleForShot(tab).catch(() => {});
  }

  const captureShotNow = async () => {
    try {
      const shot = await cdp(tab.id, 'Page.captureScreenshot', { format: 'jpeg', quality: 85, fromSurface: true, optimizeForSpeed: true }, null, 10000, { abortOnDialog: true });
      return { b64: shot?.data || null, err: null };
    } catch (err) {
      if (err?.code === DIALOG_ABORT_TAG || st.dialog) return { b64: null, err: '原生弹窗阻塞中，处理弹窗后自动恢复截图' };
      return { b64: null, err: String(err?.message || err) };
    }
  };

  const shotPromise = wantEagerShot ? captureShotNow() : Promise.resolve({ b64: null, err: null });

  const observePromise = (async () => {
    const mainVal = await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.observe(${JSON.stringify(obsPayload)})`);
    const items = Array.isArray(mainVal?.items) ? [...mainVal.items] : [];
    let text = mainVal?.text || '';
    let overlay = mainVal?.overlay ?? null;
    let scrollInfo = mainVal?.scrollInfo ?? null;
    const framesSummary = [];
    st.frameRoutes.clear();
    st.axRoutes.clear();
    st.allFrames.clear();
    st.overlayFrame = null;
    st.scrollFrame = null;

    if (mainVal?.hasIframes) {
      await cdp(tab.id, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }).catch(() => {});
      // Also ensure recursive auto-attach on already-attached child OOPIF sessions (for 3+ level nesting!)
      await Promise.all([...st.childFrames.values()].map(c =>
        cdp(tab.id, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, c.sessionId).catch(() => {}),
      ));
      const tree = await cdp(tab.id, 'Page.getFrameTree', {}).catch(() => null);
      const children = [];
      const frameSessions = new Map();
      collectChildFrames(tree?.frameTree, null, [], children, frameSessions);
      // Include OOPIF child sessions (recursively up to 6 nesting levels) via frame.parentId
      const oopifTrees = await Promise.all([...st.childFrames.values()].map(async child => {
        const ctree = await cdp(tab.id, 'Page.getFrameTree', {}, child.sessionId).catch(() => null);
        return ctree?.frameTree ? { child, frameTree: ctree.frameTree } : null;
      }));
      const pendingOopif = oopifTrees.filter(Boolean);
      for (let pass = 0; pass < 6 && pendingOopif.length; pass++) {
        for (let i = pendingOopif.length - 1; i >= 0; i--) {
          const { child, frameTree } = pendingOopif[i];
          const fid = frameTree?.frame?.id;
          const pid = frameTree?.frame?.parentId;
          if (!fid) { pendingOopif.splice(i, 1); continue; }
          const parentInfo = pid && frameSessions.get(pid);
          if (pid && !parentInfo && pass < 5) continue;
          const parentSid = parentInfo ? parentInfo.sessionId : null;
          const parentChain = parentInfo ? parentInfo.chain : [];
          const chain = [{ childFrameId: fid, parentSessionId: parentSid }, ...parentChain];
          const existingIdx = children.findIndex(c => c.frameId === fid);
          if (existingIdx >= 0) {
            if (!children[existingIdx].sessionId) {
              children[existingIdx] = { frameId: fid, sessionId: child.sessionId, chain, url: frameTree?.frame?.url || '', title: frameTree?.frame?.name || '' };
            }
          } else {
            children.push({ frameId: fid, sessionId: child.sessionId, chain, url: frameTree?.frame?.url || '', title: frameTree?.frame?.name || '' });
          }
          collectChildFrames(frameTree, child.sessionId, chain, children, frameSessions);
          pendingOopif.splice(i, 1);
        }
      }
      for (const c of children) {
        st.allFrames.set(c.frameId, c);
        framesSummary.push({ frameId: c.frameId, url: clip(c.url || '', 160), ...(c.title ? { title: clip(c.title, 60) } : {}) });
      }
      const topVw = (mainVal?.viewport && mainVal.viewport[0]) || 1280;
      const topVh = (mainVal?.viewport && mainVal.viewport[1]) || 800;
      const measured = await Promise.all(children.slice(0, 16).map(async child => {
        try {
          const [ox, oy, sx, sy, clipRect] = await iframeTransform(tab.id, child.chain);
          const vl = Math.max(0, clipRect[0]), vt = Math.max(0, clipRect[1]);
          const vr = Math.min(topVw, clipRect[2]), vb = Math.min(topVh, clipRect[3]);
          const area = Math.max(0, vr - vl) * Math.max(0, vb - vt);
          if (opts.scope !== 'all' && ((vr - vl) < 24 || (vb - vt) < 24)) return null;
          return { child, ox, oy, sx, sy, clip: clipRect, area };
        } catch {
          return null;
        }
      }));
      const topChildren = measured.filter(Boolean).sort((a, b) => b.area - a.area).slice(0, 6);
      const baseOffset = items.reduce((m, it) => Math.max(m, Number(it.id) || 0), 0);
      const childResults = await Promise.all(topChildren.map(async (m, idx) => {
        try {
          const fArg = JSON.stringify({
            scope: opts.scope || 'viewport',
            query: opts.query || '',
            maxItems: 40,
            maxTextChars: 1000,
            idOffset: baseOffset + idx * 64,
          });
          const fval = await evalFrame(tab.id, m.child.sessionId, m.child.frameId, `__novaBrowser.observe(${fArg})`);
          return { ...m, fval };
        } catch {
          return null;
        }
      }));
      for (const entry of childResults) {
        if (!entry) continue;
        const { child, ox, oy, sx, sy, clip: clipRect, fval } = entry;
        for (const it of fval?.items || []) {
          const tx = ox + it.x * sx;
          const ty = oy + it.y * sy;
          if (opts.scope !== 'all' && (tx < clipRect[0] || tx > clipRect[2] || ty < clipRect[1] || ty > clipRect[3]
              || tx < 0 || tx > topVw || ty < 0 || ty > topVh)) {
            continue;
          }
          it.x = Math.round(tx);
          it.y = Math.round(ty);
          if (Array.isArray(it.rect) && it.rect.length === 4) {
            it.rect = [
              Math.round(ox + it.rect[0] * sx),
              Math.round(oy + it.rect[1] * sy),
              Math.round(it.rect[2] * sx),
              Math.round(it.rect[3] * sy),
            ];
          }
          st.frameRoutes.set(Number(it.id), child);
          items.push(it);
        }
        if (!overlay && fval?.overlay) {
          const fov = { ...fval.overlay };
          if (Array.isArray(fov.rect) && fov.rect.length === 4) {
            fov.rect = [Math.round(ox + fov.rect[0] * sx), Math.round(oy + fov.rect[1] * sy), Math.round(fov.rect[2] * sx), Math.round(fov.rect[3] * sy)];
          }
          if (Array.isArray(fov.outsidePoint) && fov.outsidePoint.length === 2) {
            fov.outsidePoint = [Math.round(ox + fov.outsidePoint[0] * sx), Math.round(oy + fov.outsidePoint[1] * sy)];
          }
          overlay = fov;
          st.overlayFrame = child;
        }
        const fvp = fval?.viewport || [0, 0];
        const fMore = Number(fval?.scrollInfo?.moreBelow || 0);
        const curMore = Number(scrollInfo?.moreBelow || 0);
        if (curMore <= 80 && fMore > 80 && fvp[0] * sx >= 300 && fvp[1] * sy >= 200) {
          if (!st.scrollFrame || fMore > curMore) {
            scrollInfo = fval.scrollInfo;
            st.scrollFrame = child;
          }
        }
        if (fval?.text) text = text ? `${text}\n${fval.text}` : fval.text;
      }
    }

    // Closed Shadow DOM fallback: triggered on Web Components OR opaque standard HTML containers (<div>/<section> with closed shadow)
    if ((items.length < 3 && mainVal?.hasCustomElements) || mainVal?.hasOpaqueContainers) {
      const topVw = (mainVal?.viewport && mainVal.viewport[0]) || 1280;
      const topVh = (mainVal?.viewport && mainVal.viewport[1]) || 800;
      const baseOffset = items.reduce((m, it) => Math.max(m, Number(it.id) || 0), 0);
      const axItems = await fallbackAxItems(tab.id, baseOffset, topVw, topVh, st, items);
      items.push(...axItems);
    }

    return { mainVal, items, text, overlay, scrollInfo, framesSummary };
  })();

  let obsRes, shotRes;
  try {
    [obsRes, shotRes] = await Promise.all([observePromise, shotPromise]);
  } catch (err) {
    if ((err?.code === DIALOG_ABORT_TAG || err?.message === DIALOG_ABORT_TAG) && st.dialog) {
      return dialogViewPayload(tab, st);
    }
    throw err;
  }
  const { mainVal, items, text, overlay, scrollInfo, framesSummary } = obsRes;

  // Text-First Auto screenshot mode (B2): only capture pixels if visual trigger fired!
  if (isAutoShot && !cancelToken?.isCancelled() && !st.dialog) {
    const curUrl = mainVal?.url || tab.url || '';
    const needVisual = !opts.hasPrevShot
      || (Boolean(opts.prevUrl) && opts.prevUrl !== curUrl)
      || Boolean(overlay)
      || Boolean(opts.prevOverlay && !overlay)
      || items.some(i => Boolean(i.canvas))
      || items.length < 3
      || Boolean(mainVal?.authGate)
      || Boolean(mainVal?.pdfInfo)
      || Boolean(st.fileChooser)
      || Boolean(opts.forceShot);
    if (needVisual) {
      await ensureVisibleForShot(tab).catch(() => {});
      shotRes = await captureShotNow();
    }
  }

  let loadingHint = mainVal?.loadingHint || null;
  if (st.netInFlight.size > 0) {
    loadingHint = { ...(loadingHint || {}), activeRequests: st.netInFlight.size };
  }

  return {
    url: mainVal?.url || tab.url || '',
    title: mainVal?.title || tab.title || '',
    readyState: mainVal?.readyState || 'complete',
    viewport: mainVal?.viewport || [1280, 800, 1],
    scroll: mainVal?.scroll || [0, 0, 1280, 800],
    scrollInfo,
    cursor: mainVal?.cursor || st.cursor,
    focused: mainVal?.focused ?? null,
    overlay,
    items,
    text,
    observeMs: mainVal?.observeMs || 0,
    screenshotB64: shotRes.b64,
    screenshotError: shotRes.err,
    zoomCss,
    visualViewport: mainVal?.visualViewport || null,
    dialog: st.dialog,
    fileChooser: st.fileChooser,
    authGate: mainVal?.authGate ?? null,
    loadingHint,
    virtualGrid: mainVal?.virtualGrid ?? null,
    pdfInfo: mainVal?.pdfInfo ?? null,
    frames: framesSummary,
  };
}

function parseKeySpec(name) {
  const trimmed = String(name || '').trim();
  if (!trimmed) return null;
  let modParts, base;
  if (trimmed === '+') {
    modParts = []; base = '+';
  } else if (trimmed.endsWith('++')) {
    modParts = trimmed.slice(0, -2).split('+').map(s => s.trim());
    base = '+';
  } else {
    const parts = trimmed.split('+').map(s => s.trim());
    base = parts.pop();
    modParts = parts;
  }
  if (!base) return null;
  let modifiers = 0;
  for (const m of modParts) {
    if (m === 'Alt' || m === 'Option') modifiers |= 1;
    else if (m === 'Control' || m === 'Ctrl') modifiers |= 2;
    else if (m === 'Meta' || m === 'Cmd' || m === 'Command') modifiers |= 4;
    else if (m === 'Shift') modifiers |= 8;
    else return null;
  }
  const named = {
    Enter: ['Enter', 'Enter', 13], Return: ['Enter', 'Enter', 13],
    Tab: ['Tab', 'Tab', 9], Escape: ['Escape', 'Escape', 27], Esc: ['Escape', 'Escape', 27],
    Backspace: ['Backspace', 'Backspace', 8], Delete: ['Delete', 'Delete', 46], Del: ['Delete', 'Delete', 46],
    Home: ['Home', 'Home', 36], End: ['End', 'End', 35],
    PageUp: ['PageUp', 'PageUp', 33], PageDown: ['PageDown', 'PageDown', 34],
    ArrowLeft: ['ArrowLeft', 'ArrowLeft', 37], Left: ['ArrowLeft', 'ArrowLeft', 37],
    ArrowUp: ['ArrowUp', 'ArrowUp', 38], Up: ['ArrowUp', 'ArrowUp', 38],
    ArrowRight: ['ArrowRight', 'ArrowRight', 39], Right: ['ArrowRight', 'ArrowRight', 39],
    ArrowDown: ['ArrowDown', 'ArrowDown', 40], Down: ['ArrowDown', 'ArrowDown', 40],
    Space: [' ', 'Space', 32], ' ': [' ', 'Space', 32],
  };
  const punct = {
    '-': ['Minus', 189, false], '_': ['Minus', 189, true],
    '=': ['Equal', 187, false], '+': ['Equal', 187, true],
    '[': ['BracketLeft', 219, false], '{': ['BracketLeft', 219, true],
    ']': ['BracketRight', 221, false], '}': ['BracketRight', 221, true],
    '\\': ['Backslash', 220, false], '|': ['Backslash', 220, true],
    ';': ['Semicolon', 186, false], ':': ['Semicolon', 186, true],
    "'": ['Quote', 222, false], '"': ['Quote', 222, true],
    ',': ['Comma', 188, false], '<': ['Comma', 188, true],
    '.': ['Period', 190, false], '>': ['Period', 190, true],
    '/': ['Slash', 191, false], '?': ['Slash', 191, true],
    '`': ['Backquote', 192, false], '~': ['Backquote', 192, true],
    '!': ['Digit1', 49, true], '@': ['Digit2', 50, true], '#': ['Digit3', 51, true],
    '$': ['Digit4', 52, true], '%': ['Digit5', 53, true], '^': ['Digit6', 54, true],
    '&': ['Digit7', 55, true], '*': ['Digit8', 56, true], '(': ['Digit9', 57, true], ')': ['Digit0', 48, true],
  };
  let spec = named[base];
  if (!spec && /^F([1-9]|1[0-2])$/.test(base)) {
    const n = Number(base.slice(1));
    spec = [base, base, 111 + n];
  }
  if (!spec && base.length === 1 && /^[a-zA-Z0-9]$/.test(base)) {
    const up = base.toUpperCase();
    const key = (modifiers & 8) ? up : ((modifiers & 7) ? base.toLowerCase() : base);
    const code = /^\d$/.test(up) ? `Digit${up}` : `Key${up}`;
    spec = [key, code, up.charCodeAt(0)];
  }
  if (!spec && base.length === 1 && punct[base]) {
    const [code, vk, shift] = punct[base];
    if (shift) modifiers |= 8;
    spec = [base, code, vk];
  }
  if (!spec) return null;
  const [key, code, vk] = spec;
  let command = null;
  if (modifiers === 2 || modifiers === 4) {
    if (vk === 65) command = 'selectAll';
    else if (vk === 67) command = 'copy';
    else if (vk === 88) command = 'cut';
    else if (vk === 86) command = 'paste';
    else if (vk === 90) command = 'undo';
    else if (vk === 89) command = 'redo';
  } else if ((modifiers === (2 | 8) || modifiers === (4 | 8)) && vk === 90) {
    command = 'redo';
  }
  return { key, code, vk, modifiers, command };
}

async function moveCursor(tabId, x, y, durationMs) {
  const st = getState(tabId);
  st.cursorActive = true;
  await evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.cursor.moveTo(${x.toFixed(1)},${y.toFixed(1)},${durationMs})`).catch(() => {});
  st.cursor = [x, y];
  await cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
}

async function clickPoint(tabId, x, y, button = 'left', clicks = 1) {
  const st = getState(tabId);
  await evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.cursor.click(${x.toFixed(1)},${y.toFixed(1)})`).catch(() => {});
  const count = Math.max(1, Math.min(2, clicks));
  for (let n = 1; n <= count; n++) {
    // Pipeline mousePressed + mouseReleased in FIFO order to save 1 full CDP IPC RTT per click!
    await Promise.all([
      cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button, clickCount: n }),
      cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button, clickCount: n }),
    ]);
  }
}

async function pressKey(tabId, keyName, showBadge = true) {
  const spec = parseKeySpec(keyName);
  if (!spec) throw Error(`不支持的按键：${keyName}`);
  const st = getState(tabId);
  if (showBadge && st.mainFrameId) {
    const expr = `__novaBrowser.cursor.badge(${JSON.stringify(keyName)})`;
    await evalFrame(tabId, null, st.mainFrameId, expr).catch(() => {});
  }
  const down = { type: 'keyDown', key: spec.key, code: spec.code, windowsVirtualKeyCode: spec.vk, modifiers: spec.modifiers };
  if (spec.command) down.commands = [spec.command];
  const up = { type: 'keyUp', key: spec.key, code: spec.code, windowsVirtualKeyCode: spec.vk, modifiers: spec.modifiers };
  // Pipeline keyDown + keyUp in FIFO order to save 1 full CDP IPC RTT per keypress!
  await Promise.all([
    cdp(tabId, 'Input.dispatchKeyEvent', down),
    cdp(tabId, 'Input.dispatchKeyEvent', up),
  ]);
}

function recentErrorSummary(st, sinceMs = 0) {
  const log = st?.devtools;
  if (!log) return null;
  const consoleErrs = log.console
    .filter(e => (e.level === 'error' || e.source === 'exception') && (!sinceMs || (e.time || 0) * 1000 >= sinceMs - 2000 || !e.time))
    .slice(-5)
    .map(e => clip(e.text, 240));
  const netErrs = [...log.network.values()]
    .filter(e => (e.failed || e.status >= 400) && (!sinceMs || (e.startedAt || 0) >= sinceMs - 2000))
    .slice(-5)
    .map(e => `${e.method || 'REQ'} ${e.status || e.errorText || 'ERR'} ${clip(e.url, 160)}`);
  if (!consoleErrs.length && !netErrs.length) return null;
  return { ...(consoleErrs.length ? { console: consoleErrs } : {}), ...(netErrs.length ? { network: netErrs } : {}) };
}

async function doAct(tab, args, cancelToken = null) {
  const started = Date.now();
  const st = await attach(tab);
  const steps = Array.isArray(args.steps) ? args.steps : [];
  let seenMutationSeq = tabMutationSeq;
  const beforeTabs = await inventory();
  const beforeTags = new Set(beforeTabs.map(t => t.tag));
  const sourceTag = args.tabTag;
  const isMac = navigator.userAgent.includes('Macintosh');

  // Stale-snapshot coordinate guard: if any step targets raw x/y pixels and caller passed expectState, verify URL & scroll first
  const usesRawCoords = steps.some(s =>
    ((s.op === 'click' || s.op === 'hover' || s.op === 'type') && (s.id === undefined || s.id === null) && typeof s.x === 'number' && typeof s.y === 'number')
    || (s.op === 'drag' && s.fromId === undefined && s.toId === undefined && typeof s.x1 === 'number')
  );
  if (usesRawCoords && args.expectState && !st.dialog && st.mainFrameId) {
    const qs = await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.quickState()').catch(() => null);
    if (qs) {
      const exp = args.expectState;
      if (exp.url && qs.url && exp.url !== qs.url) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: '页面已跳转，旧截图坐标已失效，请按最新视图重新操作', actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
      if (Number.isFinite(exp.scrollY) && Math.abs((qs.scrollY ?? 0) - exp.scrollY) > 24) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: `页面已滚动（原 y=${Math.round(exp.scrollY)} -> 现 y=${Math.round(qs.scrollY)}），旧截图坐标已失效，请按最新视图重新操作`, actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
    }
  }

  const actions = [];
  const expectResults = [];
  let collected = null;
  let completed = 0;
  let error = null;
  let mayNavigate = false;
  let didHover = false;

  for (let stepIdx = 0; stepIdx < steps.length; stepIdx++) {
    if (cancelToken?.isCancelled()) {
      error = '操作已取消';
      break;
    }
    const step = steps[stepIdx];
    // Crisp short glide (35ms) on intermediate steps of a multi-step batch; keep first & last step smoothly visible
    const isMiddleStep = steps.length > 2 && stepIdx > 0 && stepIdx < steps.length - 1;
    const glideMs = isMiddleStep ? 35 : (steps.length > 1 ? 85 : 125);
    try {
      if (st.dialog && step.op !== 'dialog') {
        throw Error(`当前页面存在未处理的原生弹窗（${st.dialog.type}: "${clip(st.dialog.message || '', 120)}"），请先使用 op="dialog"（accept=true/false）处理`);
      }
      if (step.op === 'dialog') {
        const accept = step.accept !== false;
        const params = { accept };
        if (typeof step.promptText === 'string') params.promptText = step.promptText;
        const handledSeq = st.dialog?.seq || 0;
        const kind = st.dialog?.type || 'dialog';
        await cdp(tab.id, 'Page.handleJavaScriptDialog', params);
        // Only clear st.dialog if a second chained dialog hasn't already superseded handledSeq!
        if (st.dialog && (!handledSeq || st.dialog.seq === handledSeq)) {
          st.dialog = null;
        }
        mayNavigate = true;
        actions.push(`${accept ? 'accepted' : 'dismissed'} ${kind} dialog`);
      } else if (step.op === 'click') {
        mayNavigate = true;
        let x = step.x, y = step.y, desc = 'target';
        if (step.id !== undefined && step.id !== null) {
          const r = await resolveElement(tab.id, step.id, 'click');
          x = r.x; y = r.y;
          desc = `[${step.id}] "${r.name || ''}"`;
        }
        await moveCursor(tab.id, x, y, glideMs);
        const btn = step.button || 'left';
        const cnt = step.clicks || 1;
        await clickPoint(tab.id, x, y, btn, cnt);
        actions.push(`clicked ${desc}`);
      } else if (step.op === 'type') {
        let targetDesc = 'focused';
        let isSelect = false;
        let isDateLike = false;
        let beforeVal = null;
        const hasId = step.id !== undefined && step.id !== null;
        const route = hasId ? st.frameRoutes.get(Number(step.id)) : null;
        const isAx = hasId && st.axRoutes.has(Number(step.id));
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        if (hasId) {
          const r = await resolveElement(tab.id, step.id, 'type');
          isSelect = r?.tag === 'select';
          isDateLike = r?.tag === 'input' && DATE_LIKE_TYPES.has(r?.inputType || '');
          if (typeof r?.currentValue === 'string') beforeVal = r.currentValue;
          await moveCursor(tab.id, r.x, r.y, glideMs);
          if (!isSelect && !isDateLike) {
            await clickPoint(tab.id, r.x, r.y, 'left', 1);
            await sleep(15);
            if (!isAx) {
              await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.focusEditableTarget(${Number(step.id)})`).catch(() => {});
            }
          }
          targetDesc = `[${step.id}]`;
        } else if (typeof step.x === 'number' && typeof step.y === 'number') {
          await moveCursor(tab.id, step.x, step.y, glideMs);
          await clickPoint(tab.id, step.x, step.y, 'left', 1);
          await sleep(15);
          targetDesc = 'target';
        }
        if (isSelect) {
          const sel = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.selectOption(${Number(step.id)},${JSON.stringify(step.text || '')})`);
          actions.push(`selected "${sel?.selected || step.text || ''}" in ${targetDesc}`);
        } else if (isDateLike) {
          const dl = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.setDateLikeValue(${Number(step.id)},${JSON.stringify(step.text || '')})`);
          actions.push(`set date/time "${dl?.value || step.text || ''}" in ${targetDesc}`);
        } else {
          if (beforeVal === null && !isAx && !step.submit && step.text) {
            const pre = await evalFrame(tab.id, targetSid, targetFid, '__novaBrowser.readEditableValue?.(null) ?? null').catch(() => null);
            if (typeof pre === 'string') beforeVal = pre;
          }
          // Skip redundant 5-RTT clear sequence when input is already known empty!
          const alreadyEmpty = typeof beforeVal === 'string' && beforeVal.length === 0;
          if (step.clear !== false && !alreadyEmpty) {
            await pressKey(tab.id, isMac ? 'Meta+A' : 'Ctrl+A', false);
            await pressKey(tab.id, 'Backspace', false);
            await evalFrame(tab.id, targetSid, targetFid, '__novaBrowser.ensureCleared()').catch(() => {});
          }
          if (step.text) {
            await cdp(tab.id, 'Input.insertText', { text: step.text });
          }
          if (!isAx && !step.submit && step.text) {
            const ver = await evalFrame(
              tab.id,
              targetSid,
              targetFid,
              `__novaBrowser.verifyTyped(${hasId ? Number(step.id) : 'null'},${JSON.stringify(step.text)},${step.clear !== false},${JSON.stringify(beforeVal)})`,
            ).catch(() => null);
            if (ver && ver.ok === false) {
              throw Error(`向 ${targetDesc} 输入失败：${ver.reason || '值未写入或焦点丢失'}`);
            }
          }
          if (step.submit === true) {
            mayNavigate = true;
            await sleep(15);
            await pressKey(tab.id, 'Enter', true);
          }
          actions.push(`typed "${String(step.text || '').slice(0, 40)}" into ${targetDesc}${step.submit ? ' + Enter' : ''}`);
        }
      } else if (step.op === 'hover') {
        didHover = true;
        let x = step.x, y = step.y, desc = 'target';
        if (step.id !== undefined && step.id !== null) {
          const r = await resolveElement(tab.id, step.id, 'hover');
          x = r.x; y = r.y; desc = `[${step.id}]`;
        }
        await moveCursor(tab.id, x, y, glideMs);
        actions.push(`hovered ${desc}`);
      } else if (step.op === 'drag') {
        let x1 = step.x1, y1 = step.y1, x2 = step.x2, y2 = step.y2;
        if (step.fromId !== undefined && step.fromId !== null) {
          const r1 = await resolveElement(tab.id, step.fromId, 'click');
          x1 = r1.x; y1 = r1.y;
        }
        if (step.toId !== undefined && step.toId !== null) {
          const r2 = await resolveElement(tab.id, step.toId, 'hover');
          x2 = r2.x; y2 = r2.y;
        }
        if (!Number.isFinite(x1) || !Number.isFinite(y1) || !Number.isFinite(x2) || !Number.isFinite(y2)) {
          throw Error('drag 需提供 x1/y1/x2/y2 或 fromId/toId');
        }
        const dragMode = step.mode || 'auto';
        let useHtml5 = dragMode === 'html5';
        if (dragMode === 'auto' && st.mainFrameId) {
          const fromArg = step.fromId !== undefined && step.fromId !== null ? Number(step.fromId) : 'null';
          useHtml5 = Boolean(await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.isHtml5Draggable(${fromArg},${x1.toFixed(1)},${y1.toFixed(1)})`).catch(() => false));
        }
        await moveCursor(tab.id, x1, y1, glideMs);
        if (useHtml5) {
          const fArg = step.fromId !== undefined && step.fromId !== null ? Number(step.fromId) : 'null';
          const tArg = step.toId !== undefined && step.toId !== null ? Number(step.toId) : 'null';
          const hres = await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.html5DragDrop(${fArg},${x1.toFixed(1)},${y1.toFixed(1)},${tArg},${x2.toFixed(1)},${y2.toFixed(1)})`).catch(() => null);
          await moveCursor(tab.id, x2, y2, 80);
          if (hres?.ok) {
            actions.push('dragged (html5 DataTransfer)');
          } else {
            useHtml5 = false;
          }
        }
        if (!useHtml5) {
          const dur = Math.max(80, Math.min(1500, step.durationMs || 240));
          const segs = Math.max(6, Math.min(14, Math.round(dur / 24)));
          await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.glideDrag(${x1.toFixed(1)},${y1.toFixed(1)},${x2.toFixed(1)},${y2.toFixed(1)},${dur})`).catch(() => {});
          await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mousePressed', x: x1, y: y1, button: 'left', buttons: 1, clickCount: 1 });
          for (let i = 1; i <= segs; i++) {
            if (cancelToken?.isCancelled()) break;
            const t = i / segs;
            const ease = t * t * (3 - 2 * t);
            const nx = x1 + (x2 - x1) * ease;
            const ny = y1 + (y2 - y1) * ease;
            await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x: nx, y: ny, button: 'left', buttons: 1 });
            await sleep(Math.round(dur / segs));
          }
          await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseReleased', x: x2, y: y2, button: 'left', clickCount: 1 });
          await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.drag('end',${x2.toFixed(1)},${y2.toFixed(1)})`).catch(() => {});
          st.cursor = [x2, y2];
          actions.push('dragged');
        }
      } else if (step.op === 'scroll') {
        const dx = Number(step.dx) || 0;
        const dy = Number(step.dy) || 0;
        const axis = step.axis === 'x' || (dx !== 0 && dy === 0) ? 'x' : 'y';
        const targetId = step.id !== undefined && step.id !== null ? Number(step.id) : null;
        const hasCoords = typeof step.x === 'number' && typeof step.y === 'number';
        const route = targetId !== null
          ? st.frameRoutes.get(targetId) || null
          : (!hasCoords ? st.scrollFrame : null);
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        const atXArg = hasCoords ? step.x.toFixed(1) : 'null';
        const atYArg = hasCoords ? step.y.toFixed(1) : 'null';
        const info = await evalFrame(
          tab.id,
          targetSid,
          targetFid,
          `__novaBrowser.scrollTarget(${targetId === null ? 'null' : targetId},${atXArg},${atYArg},${JSON.stringify(axis)})`,
        ).catch(() => null);
        let x = hasCoords ? step.x : (info?.x ?? 640);
        let y = hasCoords ? step.y : (info?.y ?? 400);
        if (route && info && !hasCoords) {
          const [ox, oy, sx, sy] = await iframeTransform(tab.id, route.chain).catch(() => [0, 0, 1, 1]);
          x = ox + x * sx;
          y = oy + y * sy;
        } else if (targetId !== null && !info) {
          const r = await resolveElement(tab.id, targetId);
          x = r.x; y = r.y;
        }
        const beforeTop = Number(info?.top ?? 0);
        const beforeLeft = Number(info?.left ?? 0);
        await moveCursor(tab.id, x, y, 50);
        await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: dx, deltaY: dy });
        await sleep(50);
        const after = await evalFrame(tab.id, targetSid, targetFid,
          `__novaBrowser.verifyOrFallbackScroll(${targetId === null ? 'null' : targetId},${dx},${dy},${beforeTop},${beforeLeft},${hasCoords || axis === 'x'})`).catch(() => null);
        if (after && axis === 'x' && Number.isFinite(after.afterLeft)) {
          actions.push(`scrolled x: ${after.beforeLeft} -> ${after.afterLeft}/${after.maxX ?? 0}`);
        } else if (after && Number.isFinite(after.afterTop)) {
          actions.push(`scrolled y: ${after.beforeTop} -> ${after.afterTop}/${after.maxY}`);
        } else {
          actions.push(`scrolled dx=${dx} dy=${dy}`);
        }
      } else if (step.op === 'press') {
        if (String(step.key || '').toLowerCase() === 'enter') mayNavigate = true;
        await pressKey(tab.id, step.key, true);
        actions.push(`pressed ${step.key}`);
      } else if (step.op === 'dismiss') {
        mayNavigate = true;
        let ovRoute = null;
        let ov = await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.overlayState()').catch(() => ({ open: false }));
        if (!ov?.open && st.overlayFrame) {
          const fov = await evalFrame(tab.id, st.overlayFrame.sessionId, st.overlayFrame.frameId, '__novaBrowser.overlayState()').catch(() => null);
          if (fov?.open) {
            ovRoute = st.overlayFrame;
            const [ox, oy, sx, sy] = await iframeTransform(tab.id, ovRoute.chain).catch(() => [0, 0, 1, 1]);
            ov = { ...fov };
            if (Array.isArray(ov.outsidePoint) && ov.outsidePoint.length === 2) {
              ov.outsidePoint = [ox + ov.outsidePoint[0] * sx, oy + ov.outsidePoint[1] * sy];
            }
          }
        }
        const pt = (ov?.open && Array.isArray(ov.outsidePoint) && ov.outsidePoint.length === 2)
          ? ov.outsidePoint
          : (Array.isArray(ov?.safeBlankPoint) && ov.safeBlankPoint.length === 2 ? ov.safeBlankPoint : null);
        if (pt) {
          const [ox, oy] = pt;
          await moveCursor(tab.id, ox, oy, glideMs);
          await clickPoint(tab.id, ox, oy, 'left', 1);
          await sleep(140);
          const checkSid = ovRoute ? ovRoute.sessionId : null;
          const checkFid = ovRoute ? ovRoute.frameId : st.mainFrameId;
          const after = await evalFrame(tab.id, checkSid, checkFid, '__novaBrowser.overlayState()').catch(() => ({ open: false }));
          if (ov?.open && after?.open) {
            await pressKey(tab.id, 'Escape', true);
            await sleep(80);
            actions.push('dismissed overlay (clicked blank space + Escape)');
          } else {
            actions.push('dismissed overlay by clicking blank space');
          }
        } else {
          await pressKey(tab.id, 'Escape', true);
          await sleep(80);
          actions.push('pressed Escape to dismiss overlay');
        }
      } else if (step.op === 'wait') {
        await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser?.cursor?.keepAlive?.()').catch(() => {});
        const total = Math.min(10000, Math.max(0, Number(step.ms) || 250));
        if (cancelToken) {
          const aborted = await cancelToken.sleep(total);
          if (aborted) throw Error('操作已取消');
        } else {
          await sleep(total);
        }
        actions.push(`waited ${step.ms || 250}ms`);
      } else if (step.op === 'wait_until') {
        const timeoutMs = Math.min(60000, Math.max(100, Number(step.timeoutMs) || 10000));
        const deadline = Date.now() + timeoutMs;
        let matched = false;
        let lastDetail = '超时未满足条件';
        let idleSince = 0;
        const spec = {
          ...(step.selector ? { selector: step.selector } : {}),
          ...(step.text ? { text: step.text } : {}),
          ...(step.goneText ? { goneText: step.goneText } : {}),
          ...(step.urlContains ? { urlContains: step.urlContains } : {}),
        };
        const needDomCheck = Object.keys(spec).length > 0;
        while (Date.now() <= deadline) {
          if (cancelToken?.isCancelled()) throw Error('操作已取消');
          if (st.dialog) throw Error(`等待期间弹出原生弹窗（${st.dialog.type}），请先处理`);
          let okNow = true;
          if (step.networkIdle === true) {
            if (st.netInFlight.size === 0) {
              if (!idleSince) idleSince = Date.now();
              if (Date.now() - idleSince < 300) okNow = false;
            } else {
              idleSince = 0;
              okNow = false;
              lastDetail = `仍有 ${st.netInFlight.size} 个网络请求进行中`;
            }
          }
          if (okNow && needDomCheck && st.mainFrameId) {
            const chk = await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.checkExpect(${JSON.stringify(spec)})`, 3000).catch(() => null);
            if (!chk?.ok) {
              okNow = false;
              if (chk?.detail) lastDetail = chk.detail;
            }
          }
          if (okNow) { matched = true; break; }
          const left = Math.min(160, Math.max(20, deadline - Date.now()));
          if (cancelToken) {
            if (await cancelToken.sleep(left)) throw Error('操作已取消');
          } else {
            await sleep(left);
          }
        }
        if (!matched) throw Error(`wait_until 超时（${timeoutMs}ms）：${lastDetail}`);
        actions.push(`wait_until satisfied`);
      } else if (step.op === 'expect') {
        const hasId = step.id !== undefined && step.id !== null;
        const route = hasId ? st.frameRoutes.get(Number(step.id)) : null;
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        const spec = {
          ...(step.selector ? { selector: step.selector } : {}),
          ...(step.text ? { text: step.text } : {}),
          ...(step.goneText ? { goneText: step.goneText } : {}),
          ...(step.urlContains ? { urlContains: step.urlContains } : {}),
          ...(hasId ? { id: Number(step.id) } : {}),
          ...(typeof step.value === 'string' ? { value: step.value } : {}),
        };
        const chk = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.checkExpect(${JSON.stringify(spec)})`, 5000);
        expectResults.push(chk || { ok: false, detail: '断言执行失败' });
        actions.push(`expect ${chk?.ok ? 'passed' : `failed (${chk?.detail || ''})`}`);
      } else if (step.op === 'collect_list') {
        const hasId = step.id !== undefined && step.id !== null;
        const route = hasId ? st.frameRoutes.get(Number(step.id)) : null;
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        const spec = {
          ...(hasId ? { id: Number(step.id) } : {}),
          ...(step.containerSelector ? { containerSelector: step.containerSelector } : {}),
          ...(step.itemSelector ? { itemSelector: step.itemSelector } : {}),
          ...(step.maxItems ? { maxItems: step.maxItems } : {}),
          ...(step.maxScrolls ? { maxScrolls: step.maxScrolls } : {}),
          ...(step.scrollStep ? { scrollStep: step.scrollStep } : {}),
        };
        collected = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.collectList(${JSON.stringify(spec)})`, 45000);
        actions.push(`collected ${collected?.totalCollected ?? 0} list item(s)`);
      } else if (step.op === 'upload') {
        const hasId = step.id !== undefined && step.id !== null;
        const hasSel = typeof step.selector === 'string' && step.selector.trim().length > 0;
        // Fast path: if CDP intercepted a native fileChooserOpened and caller did not override with selector/id, fulfill it directly!
        if (!hasId && !hasSel && st.fileChooser?.backendNodeId) {
          const fc = st.fileChooser;
          await cdp(tab.id, 'DOM.setFileInputFiles', { backendNodeId: fc.backendNodeId, files: step.files }, fc.sessionId || null);
          st.fileChooser = null;
          actions.push(`uploaded ${step.files.length} file(s) via intercepted fileChooser`);
        } else {
          const selArg = hasSel ? JSON.stringify(step.selector) : 'null';
          const idArg = hasId ? String(Number(step.id)) : 'null';
          const expr = `__novaBrowser.findFileInput(${selArg},${idArg})`;
          const targets = [];
          if (hasId && st.frameRoutes.has(Number(step.id))) {
            const r = st.frameRoutes.get(Number(step.id));
            targets.push({ sid: r.sessionId, fid: r.frameId });
          } else {
            targets.push({ sid: null, fid: st.mainFrameId });
            const seenFrames = new Set([`:${st.mainFrameId}`]);
            for (const r of [...st.allFrames.values(), ...st.frameRoutes.values()]) {
              const k = `${r.sessionId || ''}:${r.frameId}`;
              if (!seenFrames.has(k)) { seenFrames.add(k); targets.push({ sid: r.sessionId, fid: r.frameId }); }
            }
          }
          let uploaded = false, lastErr = null;
          for (const t of targets) {
            try {
              const ctx = await ensureWorld(tab.id, t.sid, t.fid);
              const rep = await cdp(tab.id, 'Runtime.evaluate', { expression: expr, contextId: ctx, returnByValue: false }, t.sid, 6000, { abortOnDialog: true });
              if (rep?.exceptionDetails) {
                lastErr = rep.exceptionDetails.exception?.description || '上传校验失败';
                continue;
              }
              const objectId = rep?.result?.objectId;
              if (!objectId) continue;
              try {
                await cdp(tab.id, 'DOM.setFileInputFiles', { objectId, files: step.files }, t.sid);
                st.fileChooser = null;
                uploaded = true;
                break;
              } finally {
                await cdp(tab.id, 'Runtime.releaseObject', { objectId }, t.sid).catch(() => {});
              }
            } catch (e) {
              lastErr = String(e?.message || e);
            }
          }
          if (!uploaded) throw Error(lastErr || '未找到可用的 file input（支持 selector、元素 id 或自动定位唯一 file input）');
          actions.push(`uploaded ${step.files.length} file(s)`);
        }
      } else {
        throw Error(`未知动作：${step.op}`);
      }
      completed++;
    } catch (err) {
      if ((err?.code === DIALOG_ABORT_TAG || err?.message === DIALOG_ABORT_TAG) && st.dialog) {
        error = `动作期间弹出原生弹窗（${st.dialog.type}: "${clip(st.dialog.message || '', 120)}"），请使用 op="dialog" 处理`;
      } else {
        error = String(err?.message || err);
      }
      break;
    }
    if (completed < steps.length && seenMutationSeq !== tabMutationSeq) {
      seenMutationSeq = tabMutationSeq;
      const curTabs = await inventory();
      const openedNow = curTabs.filter(t => !beforeTags.has(t.tag) && t.openerTag === sourceTag);
      if (openedNow.length) break;
    }
  }

  // Smart event-driven settle (with hover-intent window & SPA network awareness!)
  if (!error && !st.dialog && !cancelToken?.isCancelled()) {
    if (mayNavigate) {
      await sleep(25);
      if (!st.dialog && !cancelToken?.isCancelled()) {
        const freshTab = await chrome.tabs.get(tab.id).catch(() => null);
        if (st.loading || freshTab?.status !== 'complete' || freshTab?.pendingUrl) {
          await waitForLoad(tab.id, 3000, cancelToken);
        } else if (st.mainFrameId) {
          const maxWait = st.netInFlight.size > 0 ? 1200 : 600;
          await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.waitQuiet(80, ${maxWait}, 35)`).catch(() => {});
        }
      }
    } else if (didHover && st.mainFrameId) {
      // Modern hover menus & tooltips often have 120-300ms hover-intent delay!
      await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.waitQuiet(120, 450, 80)').catch(() => {});
    } else {
      await sleep(15);
    }
  }

  const afterTabs = await inventory();
  const openedTabs = afterTabs.filter(t => !beforeTags.has(t.tag) && t.openerTag === sourceTag);
  let targetTab = tab;
  if (openedTabs.length === 1 && openedTabs[0].controllable && !cancelToken?.isCancelled()) {
    try {
      targetTab = await resolveTag(openedTabs[0].tag);
      await waitForLoad(targetTab.id, 3000, cancelToken);
    } catch {}
  }

  let view = null;
  if (args.viewOpts && !cancelToken?.isCancelled()) {
    const vOpts = error ? { ...args.viewOpts, forceShot: true } : args.viewOpts;
    view = await doView(targetTab, vOpts, cancelToken).catch(() => null);
  }
  const recentErrors = recentErrorSummary(st, started);
  const verified = expectResults.length ? expectResults.every(r => r?.ok === true) : null;
  return {
    ok: !error,
    completed,
    error,
    actions,
    openedTabs,
    view,
    actionMs: Date.now() - started,
    dialog: st.dialog,
    fileChooser: st.fileChooser,
    ...(verified !== null ? { verified, expectResults } : {}),
    ...(collected !== null ? { collected } : {}),
    ...(recentErrors ? { recentErrors } : {}),
  };
}

// -------------------- DevTools & Always-On Lightweight XHR/Fetch Ring Buffer --------------------
function recordXhrLight(st, method, params) {
  if (!st) return;
  if (method === 'Network.requestWillBeSent') {
    if (params.type !== 'Fetch' && params.type !== 'XHR') return;
    st.netInFlight.add(params.requestId);
    st.xhrMeta.delete(params.requestId);
    st.xhrMeta.set(params.requestId, {
      requestId: params.requestId,
      method: params.request?.method,
      url: clip(params.request?.url, 2048),
      type: params.type,
      startedAt: Math.round((params.wallTime || 0) * 1000) || Date.now(),
    });
    if (st.xhrMeta.size > XHR_META_LIMIT) st.xhrMeta.delete(st.xhrMeta.keys().next().value);
  } else if (method === 'Network.responseReceived') {
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { status: params.response?.status, statusText: params.response?.statusText, mimeType: params.response?.mimeType });
  } else if (method === 'Network.loadingFinished') {
    st.netInFlight.delete(params.requestId);
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { finished: true, encodedBytes: params.encodedDataLength });
  } else if (method === 'Network.loadingFailed') {
    st.netInFlight.delete(params.requestId);
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { failed: true, errorText: params.errorText });
  }
}

function recordDevtools(tabId, method, params) {
  const st = tabState.get(tabId);
  if (st) recordXhrLight(st, method, params);
  const log = st?.devtools;
  if (!log) return;
  const push = entry => { log.console.push(entry); if (log.console.length > DEVTOOLS_LIMIT) log.console.shift(); };
  if (method === 'Runtime.consoleAPICalled') {
    const text = (params.args || []).map(a => a.type === 'string' ? a.value : (a.description ?? JSON.stringify(a.value))).join(' ');
    push({ source: 'console', level: params.type, text: clip(text), time: params.timestamp });
  } else if (method === 'Runtime.exceptionThrown') {
    const d = params.exceptionDetails || {};
    push({ source: 'exception', level: 'error', text: clip(d.exception?.description || d.text), time: params.timestamp, url: clip(d.url, 2048) });
  } else if (method === 'Log.entryAdded') {
    const e = params.entry || {};
    push({ source: e.source, level: e.level, text: clip(e.text), time: e.timestamp, url: clip(e.url, 2048) });
  } else if (method === 'Network.requestWillBeSent') {
    log.network.delete(params.requestId);
    log.network.set(params.requestId, {
      requestId: params.requestId,
      method: params.request?.method,
      url: clip(params.request?.url, 2048),
      type: params.type,
      startedAt: Math.round((params.wallTime || 0) * 1000),
    });
    if (log.network.size > DEVTOOLS_LIMIT) log.network.delete(log.network.keys().next().value);
  } else {
    const req = log.network.get(params.requestId);
    if (!req) return;
    if (method === 'Network.responseReceived') Object.assign(req, { status: params.response?.status, statusText: params.response?.statusText, mimeType: params.response?.mimeType });
    else if (method === 'Network.loadingFinished') Object.assign(req, { finished: true, encodedBytes: params.encodedDataLength });
    else if (method === 'Network.loadingFailed') Object.assign(req, { failed: true, errorText: params.errorText });
  }
}

async function doDebug(tab, args) {
  const st = await attach(tab);
  if (!st.devtools) {
    st.devtools = { since: Date.now(), console: [], network: new Map(st.xhrMeta) };
    for (const m of ['Runtime.enable', 'Log.enable', 'Network.enable']) {
      await cdp(tab.id, m, {}).catch(() => {});
    }
  }
  if (args.requestId) {
    const { body, base64Encoded } = await cdp(tab.id, 'Network.getResponseBody', { requestId: args.requestId });
    return { tab: args.tabTag, requestId: args.requestId, base64Encoded, bodyLength: body.length, body: clip(body, 65536) };
  }
  const q = args.query ? String(args.query).toLowerCase() : '';
  const lvl = args.level || '';
  const limit = Math.max(1, Math.min(DEVTOOLS_LIMIT, Number(args.limit) || 100));
  const keep = e => (!q || [e.text, e.url].some(v => v?.toLowerCase().includes(q)))
    && (!lvl || e.level === lvl || (lvl === 'error' && (e.failed || e.status >= 400)));
  const pick = list => { const matched = list.filter(keep); return { total: matched.length, items: matched.slice(-limit) }; };
  const res = { tab: args.tabTag, recordingSince: st.devtools.since };
  if (args.kind !== 'network') res.console = pick(st.devtools.console);
  if (args.kind !== 'console') {
    const allNet = [...st.devtools.network.values()];
    res.network = pick(allNet);
    if (q && res.network.total === 0 && allNet.length > 0) {
      res.network.unfilteredTotal = allNet.length;
      res.network.sampleUrls = allNet
        .filter(e => e.type === 'Fetch' || e.type === 'XHR')
        .slice(-6)
        .map(e => e.url);
    }
  }
  if (args.clear === true) { st.devtools.console = []; st.devtools.network.clear(); st.xhrMeta.clear(); }
  return res;
}

// -------------------- Command Router --------------------
async function executeCommand(op, args = {}, cancelToken = null) {
  if (op === 'status') {
    return {
      version: chrome.runtime.getManifest?.().version || '0.2.12',
      incognitoAllowed: await chrome.extension.isAllowedIncognitoAccess(),
    };
  }
  if (op === 'reload_ext') {
    setTimeout(() => chrome.runtime.reload(), 200);
    return { reloading: true };
  }
  if (op === 'cursor_hide') {
    if (args.tabTag) {
      try {
        const t = await resolveTag(args.tabTag);
        await dismissTabCursor(t.id, Boolean(args.immediate));
      } catch {}
    } else {
      for (const tabId of [...attached]) {
        await dismissTabCursor(tabId, Boolean(args.immediate));
      }
    }
    return { hidden: true };
  }
  if (op === 'tabs') {
    const tabs = await inventory();
    const filtered = args.incognito == null ? tabs : tabs.filter(t => t.incognito === args.incognito);
    return { tabs: filtered, incognitoAllowed: await chrome.extension.isAllowedIncognitoAccess() };
  }
  if (op === 'downloads') {
    const query = { orderBy: ['-startTime'], limit: 100 };
    if (args.downloadId) query.id = Number(args.downloadId);
    else query.startedAfter = new Date(args.since ?? Date.now() - 600000).toISOString();
    const items = await chrome.downloads.search(query);
    return {
      downloads: items.map(d => ({
        id: String(d.id), url: clip(d.url, 4096), finalUrl: clip(d.finalUrl, 4096),
        path: d.filename, state: d.state, bytesReceived: d.bytesReceived, totalBytes: d.totalBytes,
        startTime: d.startTime, endTime: d.endTime, error: d.error || null, exists: d.exists, mime: d.mime,
      })),
    };
  }
  if (op === 'open') {
    const url = args.url ? checkUrl(args.url) : 'about:blank';
    let tab;
    if (args.incognito === true) {
      if (!await chrome.extension.isAllowedIncognitoAccess()) {
        throw Error('请在 chrome://extensions 中开启 Nova Chrome 的“允许在无痕模式下运行”');
      }
      const win = await chrome.windows.create({ url, incognito: true });
      [tab] = win.tabs || await chrome.tabs.query({ windowId: win.id });
    } else {
      const normalWindows = (await chrome.windows.getAll({ windowTypes: ['normal'] })).filter(w => !w.incognito);
      let normal = normalWindows[0];
      if (normalWindows.length > 1) {
        let picked = null;
        if (chrome.tabGroups?.query) {
          const novaGroups = await chrome.tabGroups.query({ title: 'Nova' }).catch(() => []);
          picked = normalWindows.find(w => novaGroups.some(g => g.windowId === w.id)) || null;
        }
        if (!picked && chrome.windows.getLastFocused) {
          const focused = await chrome.windows.getLastFocused({ windowTypes: ['normal'] }).catch(() => null);
          if (focused && !focused.incognito) picked = normalWindows.find(w => w.id === focused.id) || null;
        }
        if (picked) normal = picked;
      }
      if (normal) tab = await chrome.tabs.create({ url, windowId: normal.id });
      else { const win = await chrome.windows.create({ url, incognito: false }); [tab] = win.tabs || await chrome.tabs.query({ windowId: win.id }); }
    }
    if (!tab) throw Error('未能创建标签页');
    if (args.focus === true) {
      await chrome.tabs.update(tab.id, { active: true });
      await chrome.windows.update(tab.windowId, { focused: true });
    }
    if (url !== 'about:blank') await waitForLoad(tab.id, 3500, cancelToken);
    const tabs = await inventory();
    const tabTag = model.tabs[tab.id]?.tag;
    const view = args.viewOpts && !cancelToken?.isCancelled() ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
    return { tabTag, tabs, view };
  }
  async function withCookieSession(fn) {
    // 1. Reuse an already-attached tab if any (zero new debugger attach / zero DevTools conflict).
    for (const tabId of attached) {
      try {
        return await fn(tabId);
      } catch {}
    }
    // 2. Prefer a disposable background about:blank tab so we never collide with DevTools on user tabs.
    let tempTab = null;
    try {
      tempTab = await chrome.tabs.create({ url: 'about:blank', active: false });
      await chrome.debugger.attach({ tabId: tempTab.id }, '1.3');
      try {
        return await fn(tempTab.id);
      } finally {
        await chrome.debugger.detach({ tabId: tempTab.id }).catch(() => {});
      }
    } catch {
      // Fallback below if creating/attaching a temp tab is unavailable (e.g. no normal window).
    } finally {
      if (tempTab?.id) await chrome.tabs.remove(tempTab.id).catch(() => {});
    }
    // 3. Fallback: try existing permitted tabs (non-active first to avoid disturbing active/DevTools tabs).
    const tabs = (await chrome.tabs.query({})).filter(t => permittedUrl(t.url));
    tabs.sort((a, b) => Number(a.active) - Number(b.active));
    let lastErr;
    for (const tab of tabs) {
      try {
        await chrome.debugger.attach({ tabId: tab.id }, '1.3');
        try {
          return await fn(tab.id);
        } finally {
          await chrome.debugger.detach({ tabId: tab.id }).catch(() => {});
        }
      } catch (err) {
        lastErr = err;
      }
    }
    throw lastErr || Error('没有可用于同步 Cookie 的标签页');
  }
  async function setCookiesResilient(tabId, cookies) {
    if (!cookies.length) return 0;
    try {
      await cdp(tabId, 'Storage.setCookies', { cookies });
      return cookies.length;
    } catch {
      try {
        await cdp(tabId, 'Network.setCookies', { cookies });
        return cookies.length;
      } catch (err) {
        if (cookies.length === 1) return 0;
        const mid = Math.floor(cookies.length / 2);
        const left = await setCookiesResilient(tabId, cookies.slice(0, mid));
        const right = await setCookiesResilient(tabId, cookies.slice(mid));
        return left + right;
      }
    }
  }
  if (op === 'cookies_export') {
    const cookies = await withCookieSession(async tabId => {
      try {
        const res = await cdp(tabId, 'Storage.getCookies', {});
        if (Array.isArray(res?.cookies)) return res.cookies;
      } catch {}
      await cdp(tabId, 'Network.enable', {}).catch(() => {});
      const res = await cdp(tabId, 'Network.getAllCookies', {});
      return res?.cookies || [];
    });
    return { cookies };
  }
  if (op === 'cookies_import') {
    const cookies = Array.isArray(args.cookies) ? args.cookies : [];
    if (!cookies.length) return { count: 0 };
    const count = await withCookieSession(async tabId => {
      let imported = 0;
      for (let i = 0; i < cookies.length; i += 200) {
        imported += await setCookiesResilient(tabId, cookies.slice(i, i + 200));
      }
      return imported;
    });
    return { count };
  }
  if (op === 'origin_storage_export') {
    const targetOrigin = typeof args.origin === 'string' ? args.origin.trim() : '';
    if (!targetOrigin) return { pairs: [] };
    const tabs = (await chrome.tabs.query({})).filter(t => {
      try { return Boolean(t.url) && new URL(t.url).origin === targetOrigin; } catch { return false; }
    });
    // Prefer active tab of that origin, then most recently accessed.
    tabs.sort((a, b) => (Number(b.active) - Number(a.active)) || ((b.lastAccessed || 0) - (a.lastAccessed || 0)));
    // 1. Prefer content script messaging (zero debugger attach, works even when DevTools is open!).
    for (const tab of tabs) {
      try {
        const reply = await chrome.tabs.sendMessage(tab.id, { type: 'nova-storage-export' });
        if (reply?.ok && Array.isArray(reply.pairs)) {
          return { pairs: reply.pairs };
        }
      } catch {}
    }
    // 2. Fallback: lightweight debugger eval on an unoccupied tab of that origin.
    const expr = `(() => { const p = []; let n = 0; for (let i = 0; i < localStorage.length && p.length < 200; i++) { const k = localStorage.key(i); const v = k != null ? localStorage.getItem(k) : null; if (typeof k === 'string' && typeof v === 'string' && n + k.length + v.length <= 524288) { n += k.length + v.length; p.push([k, v]); } } return JSON.stringify(p); })()`;
    for (const tab of tabs) {
      const already = attached.has(tab.id);
      try {
        if (!already) await chrome.debugger.attach({ tabId: tab.id }, '1.3');
        try {
          const res = await cdp(tab.id, 'Runtime.evaluate', { expression: expr, returnByValue: true });
          const pairs = JSON.parse(res?.result?.value || '[]');
          if (Array.isArray(pairs)) return { pairs };
        } finally {
          if (!already) await chrome.debugger.detach({ tabId: tab.id }).catch(() => {});
        }
      } catch {}
    }
    return { pairs: [] };
  }

  const tab = await resolveTag(args.tabTag);
  if (op === 'select_tab') {
    await chrome.tabs.update(tab.id, { active: true });
    await chrome.windows.update(tab.windowId, { focused: true });
    const view = args.viewOpts && !cancelToken?.isCancelled() ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
    return { tabTag: args.tabTag, tabs: await inventory(), view };
  }
  if (op === 'close_tab') {
    await detach(tab.id);
    await chrome.tabs.remove(tab.id);
    delete model.tabs[tab.id];
    await save();
    return { tabTag: args.tabTag, tabs: await inventory() };
  }
  if (op === 'goto') {
    const st = getState(tab.id);
    st.loading = true; st.contexts.clear(); st.worldReady.clear();
    await chrome.tabs.update(tab.id, { url: checkUrl(args.url) });
    await waitForLoad(tab.id, 3500, cancelToken);
    const view = args.viewOpts && !cancelToken?.isCancelled() ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
    return { tabTag: args.tabTag, tabs: await inventory(), view };
  }
  if (op === 'back' || op === 'forward' || op === 'reload') {
    const st = getState(tab.id);
    st.loading = true; st.contexts.clear(); st.worldReady.clear();
    if (op === 'back') await chrome.tabs.goBack(tab.id);
    else if (op === 'forward') await chrome.tabs.goForward(tab.id);
    else await chrome.tabs.reload(tab.id);
    await waitForLoad(tab.id, 3500, cancelToken);
    const view = args.viewOpts && !cancelToken?.isCancelled() ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
    return { tabTag: args.tabTag, tabs: await inventory(), view };
  }
  if (op === 'stop') {
    await detach(tab.id);
    return { stopped: true };
  }
  if (op === 'view') return doView(tab, args.viewOpts || {}, cancelToken);
  if (op === 'act') return doAct(tab, args, cancelToken);
  if (op === 'eval') {
    const st = await attach(tab);
    if (st.dialog) {
      return { ok: false, error: `页面存在未处理的原生弹窗（${st.dialog.type}），请先用 browser_act(op="dialog") 处理` };
    }
    let targetSid = null;
    let targetFid = st.mainFrameId;
    if (args.elementId !== undefined && args.elementId !== null) {
      const route = st.frameRoutes.get(Number(args.elementId));
      if (route) { targetSid = route.sessionId; targetFid = route.frameId; }
    } else if (typeof args.frameId === 'string' && args.frameId.trim()) {
      const fid = args.frameId.trim();
      const found = st.allFrames.get(fid);
      if (found) { targetSid = found.sessionId; targetFid = found.frameId; }
      else if (fid !== st.mainFrameId) return { ok: false, error: `未找到框架 frameId="${fid}"，请先 browser_view 获取最新 frames 列表` };
    }
    const res = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.evalCode(${JSON.stringify(args.code)},5800)`, 6200);
    const out = res?.ok ? { ok: true, value: res.value, ...(res.jsonBytes ? { jsonBytes: res.jsonBytes } : {}) } : { ok: false, error: res?.error || '脚本执行失败' };
    if (args.withView) out.view = await doView(tab, args.viewOpts || {}, cancelToken).catch(() => null);
    return out;
  }
  if (op === 'debug') return doDebug(tab, args);
  if (op === 'apply_storage') {
    await waitForLoad(tab.id, 6000);
    await attach(tab);
    const items = JSON.stringify(args.pairs || []);
    const expr = `(()=>{const items=${items};for(const [k,v] of items){try{localStorage.setItem(k,v)}catch(e){}}return items.length})()`;
    const r = await cdp(tab.id, 'Runtime.evaluate', { expression: expr, returnByValue: true });
    await chrome.tabs.reload(tab.id);
    return { count: r?.result?.value || 0 };
  }
  throw Error(`未知浏览器指令：${op}`);
}

// -------------------- Persistent WebSocket Loop (Ports 47653-47662) --------------------
const newer = (a, b) => {
  const [x, y] = [a, b].map(v => String(v || '0').split('.').map(Number));
  for (let i = 0; i < 4; i++) if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) > (y[i] || 0);
  return false;
};

let cmdQueue = Promise.resolve();
const hasOpenSocket = () => [...sockets.values()].some(c => c.open);

function clearIdleReconnectTimers() {
  for (const [origin, timer] of reconnects) {
    if (!sockets.get(origin)?.open) {
      clearTimeout(timer);
      reconnects.delete(origin);
    }
  }
}

function discover() {
  for (let port = 47653; port <= 47662; port++) void connectPort(port);
}

async function probePort(origin) {
  if (typeof fetch !== 'function') return true;
  const controller = typeof AbortController === 'function' ? new AbortController() : null;
  const timer = controller ? setTimeout(() => controller.abort(), 1200) : null;
  try {
    const res = await fetch(`${origin}/health`, {
      method: 'GET',
      cache: 'no-store',
      signal: controller?.signal,
    });
    if (!res.ok) return false;
    const data = await res.json().catch(() => null);
    return data?.ok === true && data?.app === 'nova';
  } catch {
    return false;
  } finally {
    if (timer) clearTimeout(timer);
  }
}

function base64ToUint8Array(b64) {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function packBinaryReply(reply) {
  if (!reply || reply.error || !reply.result || typeof TextEncoder !== 'function' || typeof atob !== 'function') return null;
  let b64 = null;
  let metaResult = reply.result;
  if (typeof reply.result.screenshotB64 === 'string' && reply.result.screenshotB64.length > 0) {
    b64 = reply.result.screenshotB64;
    metaResult = { ...reply.result, screenshotB64: null };
  } else if (typeof reply.result.view?.screenshotB64 === 'string' && reply.result.view.screenshotB64.length > 0) {
    b64 = reply.result.view.screenshotB64;
    metaResult = { ...reply.result, view: { ...reply.result.view, screenshotB64: null } };
  }
  if (!b64) return null;
  try {
    const jpegBytes = base64ToUint8Array(b64);
    const metaBytes = new TextEncoder().encode(JSON.stringify({ type: 'reply_bin', id: reply.id, result: metaResult }));
    const frame = new Uint8Array(4 + metaBytes.length + jpegBytes.length);
    new DataView(frame.buffer).setUint32(0, metaBytes.length, false);
    frame.set(metaBytes, 4);
    frame.set(jpegBytes, 4 + metaBytes.length);
    return frame;
  } catch {
    return null;
  }
}

async function connectPort(port, attempt = 0) {
  const origin = `http://127.0.0.1:${port}`;
  if (sockets.has(origin) || connecting.has(origin)) return;
  connecting.add(origin);
  clearTimeout(reconnects.get(origin));
  reconnects.delete(origin);

  let alive = false;
  try {
    await ready();
    alive = await probePort(origin);
  } finally {
    connecting.delete(origin);
  }
  if (sockets.has(origin)) return;
  if (!alive) {
    // Avoid hammering 9 unused loopback ports every 6s once connected to an active Nova instance
    if (!hasOpenSocket()) scheduleReconnect(port, attempt);
    return;
  }

  const hashParam = pageRuntime && pageRuntimeHash ? `&runtimeHash=${encodeURIComponent(pageRuntimeHash)}` : '';
  const wsUrl = `ws://127.0.0.1:${port}/ws?clientId=${encodeURIComponent(model.clientId)}${hashParam}`;
  let ws;
  try {
    ws = new WebSocket(wsUrl);
  } catch {
    if (!hasOpenSocket()) scheduleReconnect(port, attempt);
    return;
  }
  const pendingOut = new Map();
  let nextOut = 1;
  let pingTimer;
  let lastPongAt = Date.now();
  const conn = {
    origin,
    ws,
    open: false,
    binaryFrames: false,
    callHost(type, payload = {}) {
      return new Promise((resolve, reject) => {
        if (!conn.open) { reject(Error('Nova 未连接')); return; }
        const id = `ext-${nextOut++}`;
        const t = setTimeout(() => { pendingOut.delete(id); reject(Error('Nova 响应超时')); }, 5000);
        pendingOut.set(id, { resolve: v => { clearTimeout(t); resolve(v); }, reject: e => { clearTimeout(t); reject(e); } });
        ws.send(JSON.stringify({ type, id, ...payload }));
      });
    },
  };
  sockets.set(origin, conn);

  ws.onopen = () => {
    conn.open = true;
    attempt = 0;
    lastPongAt = Date.now();
    clearIdleReconnectTimers();
    pingTimer = setInterval(() => {
      if (ws.readyState !== WebSocket.OPEN) return;
      if (Date.now() - lastPongAt > 45000) {
        try { ws.close(); } catch {}
        return;
      }
      void chrome.runtime.getPlatformInfo?.().catch(() => {});
      ws.send('{"type":"ping"}');
    }, 20000);
  };

  ws.onmessage = async event => {
    lastPongAt = Date.now();
    let msg;
    try { msg = JSON.parse(event.data); } catch { return; }
    if (msg.type === 'pong') return;
    if (msg.type === 'hello') {
      conn.binaryFrames = msg.binaryFrames === true;
      if (typeof msg.runtime === 'string' && msg.runtime) {
        if (pageRuntime !== msg.runtime || (typeof msg.runtimeHash === 'string' && msg.runtimeHash && pageRuntimeHash !== msg.runtimeHash)) {
          pageRuntime = msg.runtime;
          pageRuntimeHash = typeof msg.runtimeHash === 'string' ? msg.runtimeHash : '';
          void chrome.storage.session.set({ pageRuntime, pageRuntimeHash }).catch(() => {});
          // Force attached tabs to upgrade isolated worlds AND re-register OnNewDocument so future navigations get the new runtime!
          for (const [tabId, st] of tabState.entries()) {
            st.contexts.clear();
            st.worldReady.clear();
            if (attached.has(tabId)) {
              void cdp(tabId, 'Page.addScriptToEvaluateOnNewDocument', { source: pageRuntime, worldName: 'nova' }).catch(() => {});
            }
          }
        }
      } else if (typeof msg.runtimeHash === 'string' && msg.runtimeHash) {
        pageRuntimeHash = msg.runtimeHash;
      }
      const myVer = chrome.runtime.getManifest?.().version;
      if (msg.version && myVer && newer(msg.version, myVer)) {
        const stored = await chrome.storage.local.get('reloadedFor').catch(() => ({}));
        if (stored.reloadedFor !== msg.version) {
          await chrome.storage.local.set({ reloadedFor: msg.version }).catch(() => {});
          chrome.runtime.reload();
        }
      }
      return;
    }
    if (msg.type === 'cancel' && msg.id) {
      triggerCancel(msg.id);
      return;
    }
    if (msg.type === 'host_reply' && msg.id && pendingOut.has(msg.id)) {
      const p = pendingOut.get(msg.id);
      pendingOut.delete(msg.id);
      if (msg.error) p.reject(Error(msg.error)); else p.resolve(msg.result);
      return;
    }
    if (msg.type === 'cmd' && msg.id) {
      const cancelToken = makeCancelToken(msg.id);
      let task;
      if (READONLY_OPS.has(msg.op)) {
        // Read-only queries run immediately without waiting behind slow act/goto in cmdQueue
        task = executeCommand(msg.op, msg.args || {}, cancelToken);
      } else {
        task = cmdQueue.then(() => {
          if (cancelToken.isCancelled()) throw Error('操作已取消');
          return executeCommand(msg.op, msg.args || {}, cancelToken);
        });
        cmdQueue = task.catch(() => {});
      }
      let reply;
      try { reply = { type: 'reply', id: msg.id, result: await task }; }
      catch (err) { reply = { type: 'reply', id: msg.id, error: String(err?.message || err) }; }
      finally {
        cancelledCmds.delete(msg.id);
        cancelWaiters.delete(msg.id);
      }
      if (ws.readyState === WebSocket.OPEN) {
        const binFrame = conn.binaryFrames ? packBinaryReply(reply) : null;
        if (binFrame) ws.send(binFrame);
        else ws.send(JSON.stringify(reply));
      }
    }
  };

  const cleanup = () => {
    clearInterval(pingTimer);
    conn.open = false;
    for (const p of pendingOut.values()) p.reject(Error('连接已断开'));
    pendingOut.clear();
    if (sockets.get(origin) === conn) sockets.delete(origin);
    if (!hasOpenSocket()) {
      for (const tabId of [...attached]) void dismissTabCursor(tabId, false);
      scheduleReconnect(port, attempt);
    }
  };
  ws.onclose = cleanup;
  ws.onerror = () => { try { ws.close(); } catch {} };
}

function scheduleReconnect(port, attempt) {
  const origin = `http://127.0.0.1:${port}`;
  clearTimeout(reconnects.get(origin));
  const delay = Math.min(500 * Math.pow(2, Math.min(attempt, 4)), 6000);
  reconnects.set(origin, setTimeout(() => void connectPort(port, attempt + 1), delay));
}

// -------------------- Miniapp Launchers & Popup Support --------------------
const escapeRegExp = s => s.replace(/[.+?^${}()|[\]\\]/g, '\\$&');
const globMatch = (pattern, url) => new RegExp('^' + pattern.split('*').map(escapeRegExp).join('.*') + '$').test(url);

async function miniappMatches(url) {
  if (!/^https?:\/\//i.test(url || '')) return [];
  const openConns = [...sockets.values()].filter(c => c.open);
  const found = [];
  await Promise.all(openConns.map(async conn => {
    try {
      const res = await conn.callHost('miniapp_triggers');
      for (const trigger of Array.isArray(res?.triggers) ? res.triggers : []) {
        if (typeof trigger?.appId === 'string' && Array.isArray(trigger.match) && trigger.match.some(p => typeof p === 'string' && globMatch(p, url))) {
          found.push({ origin: conn.origin, appId: trigger.appId, name: String(trigger.name || '') });
        }
      }
    } catch {}
  }));
  return found;
}

async function launchMiniapp(message, tab) {
  const conn = sockets.get(message.origin);
  if (!conn?.open || !tab) throw Error('Nova 未连接');
  await inventory();
  const tabTag = model.tabs[tab.id]?.tag;
  if (!tabTag) throw Error('启动应用的标签页已关闭');
  await conn.callHost('miniapp_launch', { appId: message.appId, url: tab.url, title: tab.title || '', tabTag });
  return { ok: true };
}

// -------------------- Chrome Event Listeners --------------------
chrome.debugger.onEvent.addListener((source, method, params) => {
  const st = tabState.get(source.tabId);
  if (!source.sessionId) recordDevtools(source.tabId, method, params);
  if (!st) return;
  if (method === 'Target.attachedToTarget' && params.targetInfo?.type === 'iframe') {
    st.childFrames.set(params.targetInfo.targetId, { targetInfo: params.targetInfo, sessionId: params.sessionId });
    // Recursively auto-attach nested grandchild OOPIFs (3+ nesting levels)!
    void cdp(source.tabId, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, params.sessionId).catch(() => {});
  } else if (method === 'Target.detachedFromTarget') {
    for (const [id, f] of st.childFrames) if (f.sessionId === params.sessionId) st.childFrames.delete(id);
  } else if (method === 'Runtime.executionContextCreated') {
    const ctx = params.context;
    const fid = ctx?.auxData?.frameId;
    if (ctx?.name === 'nova' && fid && typeof ctx.id === 'number') {
      const key = `${source.sessionId || ''}:${fid}`;
      st.contexts.set(key, ctx.id);
      // Wait for ensureWorld probe on first use unless pageRuntime is empty (keeps hot-upgrade safe!).
      st.worldReady.delete(ctx.id);
    }
  } else if (method === 'Runtime.executionContextDestroyed') {
    const deadId = params.executionContextId;
    if (typeof deadId === 'number') {
      st.worldReady.delete(deadId);
      for (const [k, v] of st.contexts) if (v === deadId) st.contexts.delete(k);
    }
  } else if (method === 'Page.fileChooserOpened') {
    st.fileChooser = {
      mode: params.mode || 'selectSingle',
      backendNodeId: params.backendNodeId || null,
      frameId: params.frameId || null,
      sessionId: source.sessionId || null,
      openedAt: Date.now(),
    };
  } else if (method === 'Page.frameStartedLoading' && params.frameId === st.mainFrameId) {
    st.loading = true;
    st.fileChooser = null;
  } else if (method === 'Page.frameNavigated') {
    if (params.frame?.id === st.mainFrameId) {
      st.contexts.clear();
      st.worldReady.clear();
      st.childFrames.clear();
      st.fileChooser = null;
      st.netInFlight.clear();
    } else {
      for (const k of [...st.contexts.keys()]) {
        if (k.endsWith(`:${params.frame?.id}`)) {
          st.worldReady.delete(st.contexts.get(k));
          st.contexts.delete(k);
        }
      }
    }
  } else if (method === 'Page.javascriptDialogOpening') {
    st.dialogSeq = (st.dialogSeq || 0) + 1;
    st.dialog = {
      seq: st.dialogSeq,
      type: params.type || 'alert',
      message: clip(params.message || '', 1000),
      defaultPrompt: params.defaultPrompt ?? '',
      url: clip(params.url || '', 512),
    };
    st.loading = false;
    abortDialogWaiters(source.tabId);
    notifyLoad(source.tabId);
  } else if (method === 'Page.javascriptDialogClosed') {
    st.dialog = null;
  } else if (method === 'Page.domContentEventFired' || method === 'Page.loadEventFired' || (method === 'Page.frameStoppedLoading' && params.frameId === st.mainFrameId)) {
    st.loading = false;
    notifyLoad(source.tabId);
  }
});

chrome.debugger.onDetach.addListener(source => forget(source.tabId));
chrome.webNavigation?.onCreatedNavigationTarget.addListener(({ tabId, sourceTabId }) => {
  navigationOpeners.set(tabId, sourceTabId);
  tabMutationSeq++;
});
chrome.tabs.onCreated?.addListener(() => { tabMutationSeq++; });
chrome.tabs.onRemoved.addListener(id => {
  tabMutationSeq++;
  navigationOpeners.delete(id);
  forget(id);
  void ready().then(async () => { delete model.tabs[id]; await save(); });
});
chrome.tabs.onReplaced.addListener((added, removed) => {
  tabMutationSeq++;
  void ready().then(async () => {
    const opener = navigationOpeners.get(removed);
    if (opener !== undefined) { navigationOpeners.set(added, opener); navigationOpeners.delete(removed); }
    if (model.tabs[removed]) { model.tabs[added] = model.tabs[removed]; delete model.tabs[removed]; await save(); }
    forget(removed);
  });
});
chrome.tabs.onUpdated.addListener((id, change) => {
  if (change.url) void chrome.tabs.sendMessage(id, { type: 'miniapp-refresh' }).catch(() => {});
  if (change.status === 'complete') notifyLoad(id);
});

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id) return;
  const task = async () => {
    await ready();
    if (message.type === 'miniapp-match') return { apps: await miniappMatches(sender.tab?.url) };
    if (message.type === 'miniapp-launch') return launchMiniapp(message, sender.tab);
    if (message.type !== 'status' && message.type !== 'reconnect') throw Error('未知请求');
    discover();
    const tabs = await inventory();
    const [active] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
    const count = [...sockets.values()].filter(c => c.open).length;
    return { tab: active ? tabs.find(t => t.tag === model.tabs[active.id]?.tag) : null, connection: { connected: count > 0, count } };
  };
  task().then(reply, err => reply({ error: String(err?.message || err) }));
  return true;
});

function ensureReconnectAlarm() {
  void chrome.alarms.create('nova-reconnect', { periodInMinutes: 0.5 });
}
chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === 'nova-reconnect' && !hasOpenSocket()) discover(); });
chrome.runtime.onInstalled.addListener(() => { ensureReconnectAlarm(); discover(); });
chrome.runtime.onStartup.addListener(() => { ensureReconnectAlarm(); discover(); });
ensureReconnectAlarm();
discover();
