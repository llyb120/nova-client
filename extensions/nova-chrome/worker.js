// Nova Chrome Extension v0.2.24 — Zero-Focus Background, Anthropomorphic Drag & Jianlai Co-Op Executor.
// Receives hash-stamped page_runtime.js from Nova on WS hello (single source of truth).
let model, loading;
const sockets = new Map(); // origin -> { ws, open, binaryFrames, callHost }
const reconnects = new Map();
const connecting = new Set();
const PORT_MIN = 47653;
const PORT_MAX = 47662;
const KNOWN_PORT_FAST_RETRY_TTL_MS = 10 * 60 * 1000;
const SECONDARY_PROBE_INTERVAL_MS = 1500;
const FOCUS_DISCOVER_THROTTLE_MS = 3000;
const OFFLINE_DISCOVER_THROTTLE_MS = 3000;
const OFFLINE_SW_KEEPALIVE_MS = 20000;
const RELOAD_ATTEMPT_TTL_MS = 120000;
const knownHostPorts = new Map(); // port -> lastOpenAt (ms)
let secondaryProbeTimer = null;
let secondaryProbeTick = 0;
let lastFocusDiscoverAt = 0;
let lastOfflineDiscoverAt = 0;
let lastOfflineKeepaliveAt = 0;
let browserStartedUp = false;
let restoredFromLocalWithoutSession = false;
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
const READONLY_OPS = new Set(['status', 'tabs', 'downloads', 'debug', 'cookies_export', 'origin_storage_export']);
let cookieSessionQueue = Promise.resolve();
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

function nextTagFloor(tabsObj) {
  let maxNum = 0;
  for (const entry of Object.values(tabsObj || {})) {
    const m = /^C(\d+)-/.exec(entry?.tag || '');
    if (m) {
      const n = Number(m[1]);
      if (Number.isInteger(n) && n > maxNum) maxNum = n;
    }
  }
  return maxNum + 1;
}

function normalizeSavedTabs(rawTabs, { stripIncognitoUrls = false } = {}) {
  const out = {};
  if (!rawTabs || typeof rawTabs !== 'object') return out;
  for (const [id, entry] of Object.entries(rawTabs)) {
    if (entry && typeof entry.tag === 'string' && entry.tag) {
      const incognito = entry.incognito === true;
      const url = incognito && stripIncognitoUrls
        ? ''
        : (typeof entry.url === 'string' ? entry.url : undefined);
      out[id] = {
        tag: entry.tag,
        ...(url !== undefined ? { url } : {}),
        ...(incognito ? { incognito: true } : {}),
      };
    }
  }
  return out;
}

function isRestorableStartupUrl(url) {
  return typeof url === 'string' && Boolean(url) && !/^(?:chrome|edge|brave|about):/i.test(url);
}

function matchTabsAfterBrowserStartup(savedTabs, liveTabs) {
  const out = {};
  const usedTags = new Set();
  const list = Array.isArray(liveTabs) ? liveTabs : [];
  for (const tab of list) {
    if (!tab || tab.id == null || tab.incognito === true) continue;
    const liveUrl = tab.url || tab.pendingUrl || '';
    const direct = savedTabs[tab.id];
    if (direct?.tag && direct.incognito !== true && isRestorableStartupUrl(liveUrl) && direct.url === liveUrl) {
      out[tab.id] = { tag: direct.tag, url: liveUrl };
      usedTags.add(direct.tag);
    }
  }
  const remainingSaved = Object.values(savedTabs).filter(
    e => e?.tag && e.incognito !== true && !usedTags.has(e.tag) && isRestorableStartupUrl(e.url),
  );
  for (const tab of list) {
    if (!tab || tab.id == null || tab.incognito === true || out[tab.id]) continue;
    const liveUrl = tab.url || tab.pendingUrl || '';
    if (!isRestorableStartupUrl(liveUrl)) continue;
    const idx = remainingSaved.findIndex(e => e.url === liveUrl);
    if (idx >= 0) {
      const picked = remainingSaved.splice(idx, 1)[0];
      out[tab.id] = { tag: picked.tag, url: liveUrl };
      usedTags.add(picked.tag);
    }
  }
  return out;
}

const ready = () => (loading ??= (async () => {
  const { model: saved, pageRuntime: rt, pageRuntimeHash: rth } =
    await chrome.storage.session.get(['model', 'pageRuntime', 'pageRuntimeHash']);
  if (!pageRuntime && typeof rt === 'string' && rt) {
    pageRuntime = rt;
    pageRuntimeHash = typeof rth === 'string' ? rth : '';
  }
  if (saved && typeof saved === 'object' && typeof saved.clientId === 'string' && saved.clientId) {
    const tabs = normalizeSavedTabs(saved.tabs);
    const next = Math.max(Number.isInteger(saved.next) && saved.next >= 1 ? saved.next : 1, nextTagFloor(tabs));
    model = { clientId: saved.clientId, next, tabs };
    return model;
  }
  const localData = await chrome.storage.local.get(['novaClientId', 'novaModel']).catch(() => ({}));
  const localModel = localData?.novaModel && typeof localData.novaModel === 'object' ? localData.novaModel : null;
  const savedClientId =
    (typeof localData?.novaClientId === 'string' && localData.novaClientId) ||
    (typeof localModel?.clientId === 'string' && localModel.clientId) ||
    crypto.randomUUID();
  const savedTabs = normalizeSavedTabs(localModel?.tabs, { stripIncognitoUrls: true });
  const baseNext = Math.max(
    Number.isInteger(localModel?.next) && localModel.next >= 1 ? localModel.next : 1,
    nextTagFloor(savedTabs),
  );
  const hadLocal = Boolean(localData?.novaClientId || localModel);
  if (browserStartedUp) {
    const liveTabs = await chrome.tabs.query({}).catch(() => []);
    const matchedTabs = matchTabsAfterBrowserStartup(savedTabs, liveTabs);
    model = {
      clientId: savedClientId,
      next: Math.max(baseNext, nextTagFloor(matchedTabs)),
      tabs: matchedTabs,
    };
  } else {
    model = {
      clientId: savedClientId,
      next: baseNext,
      tabs: savedTabs,
    };
    if (Object.keys(savedTabs).length > 0) {
      restoredFromLocalWithoutSession = true;
    }
  }
  if (hadLocal) {
    await chrome.storage.session.set({ model }).catch(() => {});
  } else {
    void chrome.storage.local.set({ novaClientId: savedClientId }).catch(() => {});
  }
  return model;
})());
const save = async () => {
  await chrome.storage.session.set({ model });
  if (model?.clientId) {
    await chrome.storage.local.set({
      novaClientId: model.clientId,
      novaModel: {
        clientId: model.clientId,
        next: model.next,
        // Never persist incognito tab URLs to disk; keep `{ tag, url: '', incognito: true }` so
        // `chrome.runtime.reload()` still preserves tab tags within the same browser session.
        tabs: normalizeSavedTabs(model.tabs, { stripIncognitoUrls: true }),
      },
    }).catch(() => {});
  }
};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const permittedUrl = url => /^https?:\/\//i.test(url || '') || url === 'about:blank';
const clip = (s, max = 2000) => { s = String(s ?? ''); return s.length > max ? s.slice(0, max) + `…(+${s.length - max})` : s; };

function isControllableUrl(rawUrl) {
  const u = typeof rawUrl === 'string' ? rawUrl.trim() : '';
  if (!u) return false;
  let parsed;
  try {
    parsed = new URL(u);
  } catch {
    return false;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
  const host = parsed.hostname.toLowerCase();
  const path = parsed.pathname.toLowerCase();
  if (
    host === 'chromewebstore.google.com' ||
    (host === 'chrome.google.com' && (path === '/webstore' || path.startsWith('/webstore/'))) ||
    (host === 'microsoftedge.microsoft.com' && (path === '/addons' || path.startsWith('/addons/'))) ||
    host === 'addons.opera.com'
  ) {
    return false;
  }
  if (path.endsWith('.pdf')) return false;
  return true;
}

async function collectActiveTabs() {
  const [queried, wins] = await Promise.all([
    chrome.tabs.query({ active: true }).catch(() => []),
    chrome.windows?.getAll?.().catch(() => []) ?? Promise.resolve([]),
  ]);
  const focusedWinIds = new Set(
    (Array.isArray(wins) ? wins : []).filter(w => w?.focused).map(w => w.id),
  );
  const activeList = (Array.isArray(queried) ? queried : []).filter(t => t && t.active !== false);
  activeList.sort((a, b) => Number(focusedWinIds.has(b.windowId)) - Number(focusedWinIds.has(a.windowId)));
  return activeList.map(tab => {
    const url = tab.url || tab.pendingUrl || '';
    const entry = {
      title: clip(tab.title || '', 512),
      url: clip(url, 2048),
      controllable: isControllableUrl(url),
    };
    if (typeof tab.windowId === 'number') entry.windowId = tab.windowId;
    if (focusedWinIds.size > 0) entry.focused = focusedWinIds.has(tab.windowId);
    return entry;
  });
}

let activeTabsPushTimer = null;
let lastActiveTabsSig = '';

async function pushActiveTabsNow(force = false) {
  if (!hasOpenSocket()) return;
  const activeTabs = await collectActiveTabs();
  if (!hasOpenSocket()) return;
  const sig = JSON.stringify(activeTabs);
  if (!force && sig === lastActiveTabsSig) return;
  lastActiveTabsSig = sig;
  const payload = JSON.stringify({ type: 'active_tabs', activeTabs });
  for (const conn of sockets.values()) {
    if (conn.open && (conn.ws?.readyState === 1 || conn.ws?.readyState === WebSocket.OPEN)) {
      try { conn.ws.send(payload); } catch {}
    }
  }
}

function schedulePushActiveTabs(delayMs = 35, force = false) {
  if (!hasOpenSocket()) return;
  clearTimeout(activeTabsPushTimer);
  activeTabsPushTimer = setTimeout(() => {
    activeTabsPushTimer = null;
    void pushActiveTabsNow(force);
  }, Math.max(0, delayMs));
}

function detectUserAgent() {
  if (typeof navigator === 'undefined' || !navigator) return '';
  const ua = typeof navigator.userAgent === 'string' ? navigator.userAgent.trim() : '';
  const brands = Array.isArray(navigator.userAgentData?.brands)
    ? navigator.userAgentData.brands.map(b => b?.brand || '').join(' ')
    : '';
  const isBrave = Boolean(navigator.brave || /\bBrave\b/i.test(brands));
  if (isBrave && !/\bBrave\b/i.test(ua)) return ua ? `${ua} Brave` : 'Brave';
  return ua;
}

function getState(tabId) {
  let st = tabState.get(tabId);
  if (!st) {
    st = {
      mainFrameId: '',
      contexts: new Map(),
      worldReady: new Set(),
      loading: false,
      navSeq: 0,
      detached: false,
      justAttached: false,
      infobarSettled: false,
      dialogSeq: 0,
      dialog: null,
      dialogWaiters: new Set(),
      fileChooser: null,
      fileChooserWaiters: new Set(),
      loadWaiters: [],
      netWaiters: new Set(),
      frameWaiters: new Set(),
      lastViewport: null,
      cursor: null,
      cursorActive: false,
      childFrames: new Map(), // targetId -> { sessionId, targetInfo }
      allFrames: new Map(), // frameId -> { frameId, sessionId, chain, url, title }
      framesDirty: false,
      frameRoutes: new Map(), // elementId -> { frameId, sessionId, chain }
      axRoutes: new Map(), // elementId -> { backendNodeId, x, y, rect, role, name }
      overlayFrame: null,
      scrollFrame: null,
      devtools: null,
      xhrMeta: new Map(), // lightweight always-on Fetch/XHR metadata ring buffer (max 100)
      netInFlight: new Map(), // active Fetch/XHR requestId -> { startedAt, frameId, sessionId }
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

const NET_IN_FLIGHT_TTL_MS = 15000;

function pruneNetInFlight(st, now = Date.now()) {
  if (!st || !st.netInFlight?.size) return 0;
  let removed = false;
  for (const [rid, info] of st.netInFlight) {
    const startedAt = typeof info === 'number' ? info : (info?.startedAt ?? now);
    if (now - startedAt > NET_IN_FLIGHT_TTL_MS) {
      st.netInFlight.delete(rid);
      removed = true;
    }
  }
  if (removed) notifyNet(st);
  return st.netInFlight.size;
}

function clearNetInFlightForFrame(st, { frameId = null, sessionId = null } = {}) {
  if (!st || !st.netInFlight?.size) return;
  let removed = false;
  for (const [rid, info] of st.netInFlight) {
    if (!info || typeof info !== 'object') continue;
    if ((frameId && info.frameId === frameId) || (sessionId && info.sessionId === sessionId)) {
      st.netInFlight.delete(rid);
      removed = true;
    }
  }
  if (removed) notifyNet(st);
}

function notifyNet(st) {
  if (!st || !st.netWaiters.size) return;
  for (const fn of [...st.netWaiters]) fn();
}

function notifyFrame(st) {
  if (!st || !st.frameWaiters.size) return;
  for (const fn of [...st.frameWaiters]) fn();
}

function notifyFileChooser(st) {
  if (!st || !st.fileChooserWaiters.size) return;
  for (const fn of [...st.fileChooserWaiters]) fn();
  st.fileChooserWaiters.clear();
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
    const tabUrl = tab.url || tab.pendingUrl || '';
    const isIncognito = Boolean(tab.incognito);
    const existing = model.tabs[tab.id];
    if (!existing) {
      model.tabs[tab.id] = {
        tag: `C${model.next++}-${model.clientId.replaceAll('-', '').slice(0, 8)}`,
        url: tabUrl,
        ...(isIncognito ? { incognito: true } : {}),
      };
      dirty = true;
    } else {
      if ((existing.url || '') !== tabUrl) {
        existing.url = tabUrl;
        dirty = true;
      }
      if (Boolean(existing.incognito) !== isIncognito) {
        if (isIncognito) existing.incognito = true;
        else delete existing.incognito;
        dirty = true;
      }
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
  try {
    return await chrome.tabs.get(Number(entry[0]));
  } catch {
    delete model.tabs[entry[0]];
    await save().catch(() => {});
    throw Error(`标签 ${tag} 不存在或已关闭`);
  }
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
    notifyFileChooser(st);
    notifyNet(st);
    notifyFrame(st);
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

function parseJpegDimensionsFromBase64(b64) {
  if (typeof b64 !== 'string' || b64.length < 16 || typeof atob !== 'function') return null;
  try {
    const headLen = Math.min(b64.length, 32768) & ~3;
    if (headLen < 16) return null;
    const bin = atob(b64.slice(0, headLen));
    const n = bin.length;
    if (n < 12 || bin.charCodeAt(0) !== 0xff || bin.charCodeAt(1) !== 0xd8) return null;
    let i = 2;
    while (i + 3 < n) {
      while (i < n && bin.charCodeAt(i) !== 0xff) i++;
      while (i < n && bin.charCodeAt(i) === 0xff) i++;
      if (i >= n) break;
      const marker = bin.charCodeAt(i++);
      if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd9)) continue;
      if (marker === 0xda) break;
      if (i + 1 >= n) break;
      const segLen = (bin.charCodeAt(i) << 8) | bin.charCodeAt(i + 1);
      if (segLen < 2 || i + segLen > n) break;
      if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
        if (segLen >= 7) {
          const height = (bin.charCodeAt(i + 3) << 8) | bin.charCodeAt(i + 4);
          const width = (bin.charCodeAt(i + 5) << 8) | bin.charCodeAt(i + 6);
          if (width > 0 && height > 0) return { width, height };
        }
        break;
      }
      i += segLen;
    }
  } catch {}
  return null;
}

async function waitInfobarSettle(tabId, st, maxMs = 200, minQuietMs = 80) {
  const resizeExpr = `new Promise(done=>{` +
    `const t0=performance.now();let lastH=innerHeight,lastChg=t0,saw=false,stable=0,finished=false,cap=0;` +
    `const onR=()=>{if(innerHeight!==lastH){lastH=innerHeight;lastChg=performance.now();saw=true;stable=0;}};` +
    `const finish=(v,hid)=>{if(finished)return;finished=true;clearTimeout(cap);removeEventListener('resize',onR);done({saw:v,hidden:hid,h:lastH});};` +
    `if(document.hidden){finish(false,true);return;}` +
    `cap=setTimeout(()=>finish(saw,false),${maxMs});` +
    `addEventListener('resize',onR);` +
    `const tick=()=>{if(finished)return;const now=performance.now();` +
    `if(innerHeight!==lastH){lastH=innerHeight;lastChg=now;saw=true;stable=0;}` +
    `else{stable++;}` +
    `if(saw){if(stable>=2&&(now-lastChg)>=60){finish(true,false);return;}}` +
    `else if((now-t0)>=${minQuietMs}&&stable>=2){finish(false,false);return;}` +
    `requestAnimationFrame(tick);};` +
    `requestAnimationFrame(tick);})`;
  const res = await cdp(
    tabId,
    'Runtime.evaluate',
    { expression: resizeExpr, awaitPromise: true, returnByValue: true, silent: true },
    null,
    maxMs + 200,
    { abortOnDialog: true },
  ).catch(() => null);
  const val = res?.result?.value;
  if (val && val.hidden !== true) {
    st.infobarSettled = true;
  }
  return val;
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
    let reusedExisting = false;
    try {
      await chrome.debugger.attach({ tabId: tab.id }, '1.3');
    } catch (err) {
      const msg = String(err?.message || err);
      if (msg.includes('Another debugger is already attached')) {
        // MV3 service worker wake resilience: probe whether our own debugger session is still attached!
        const probeTree = await cdp(tab.id, 'Page.getFrameTree', {}, null, 1200).catch(() => null);
        if (probeTree?.frameTree?.frame?.id) {
          reusedExisting = true;
        } else {
          throw Error('该标签页已打开 DevTools 或被其他调试器占用，请关闭该标签页的开发者工具或新建标签页重试');
        }
      } else {
        throw err;
      }
    }

    const st = getState(tab.id);
    st.detached = false;
    try {
      const [, , , , , , , tree] = await Promise.all([
        shouldMark ? markTab(tab) : Promise.resolve(),
        cdp(tab.id, 'Page.enable', {}),
        cdp(tab.id, 'Page.setInterceptFileChooserDialog', { enabled: true }).catch(() => {}),
        cdp(tab.id, 'Runtime.enable', {}).catch(() => {}),
        cdp(tab.id, 'Network.enable', { maxTotalBufferSize: 4 * 1024 * 1024, maxResourceBufferSize: 1024 * 1024 }).catch(() => {}),
        cdp(tab.id, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }).catch(() => {}),
        pageRuntime
          ? cdp(tab.id, 'Page.addScriptToEvaluateOnNewDocument', { source: pageRuntime, worldName: 'nova' }).catch(() => {})
          : Promise.resolve(),
        cdp(tab.id, 'Page.getFrameTree', {}),
      ]);
      st.mainFrameId = tree?.frameTree?.frame?.id || '';
      attached.add(tab.id);
      refreshIdleDetach(tab.id);
    } catch (err) {
      forget(tab.id);
      if (!reusedExisting) {
        await chrome.debugger.detach({ tabId: tab.id }).catch(() => {});
      }
      throw err;
    }

    // First-attach Chrome debugging infobar layout settle:
    // Chrome's "started debugging this browser" infobar slides down over ~100-260ms and shrinks
    // window.innerHeight by ~56 CSS px. Wait for >=160ms quiet (or 2 stable rAFs + >=60ms after
    // innerHeight shifts, cap 340ms); if the tab was hidden during attach, `doView` re-runs this
    // right after `ensureVisibleForShot` makes the tab active!
    if (!reusedExisting) {
      st.justAttached = true;
      st.infobarSettled = false;
      await waitInfobarSettle(tab.id, st, 200, 80);
    }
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
  let activeFid = frameId || st.mainFrameId;
  let key = `${cdpSessionId || ''}:${activeFid}`;
  let ctx = null;
  if (st.contexts.has(key)) {
    const existing = st.contexts.get(key);
    if (st.worldReady.has(existing)) return existing;
    if (!pageRuntime) {
      ctx = existing;
    } else {
      const probeExpr = pageRuntimeHash
        ? `globalThis.__novaBrowser?.h === ${JSON.stringify(pageRuntimeHash)}`
        : 'globalThis.__novaBrowser?.v >= 10';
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
    let created;
    try {
      created = await cdp(tabId, 'Page.createIsolatedWorld', { frameId: activeFid, worldName: 'nova' }, cdpSessionId);
    } catch (err) {
      // BFcache / prerender activation can swap top-level frameId; refresh Page.getFrameTree and retry once!
      if (!cdpSessionId) {
        const tree = await cdp(tabId, 'Page.getFrameTree', {}).catch(() => null);
        const freshFid = tree?.frameTree?.frame?.id || '';
        if (freshFid && freshFid !== activeFid) {
          st.mainFrameId = freshFid;
          activeFid = freshFid;
          key = `:${activeFid}`;
          created = await cdp(tabId, 'Page.createIsolatedWorld', { frameId: activeFid, worldName: 'nova' }, null);
        } else {
          throw err;
        }
      } else {
        throw err;
      }
    }
    ctx = created?.executionContextId;
    if (!ctx) throw Error('无法创建页面隔离上下文');
    if (pageRuntime) {
      const probeExpr = pageRuntimeHash
        ? `globalThis.__novaBrowser?.h === ${JSON.stringify(pageRuntimeHash)}`
        : 'globalThis.__novaBrowser?.v >= 10';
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
  if (!cdpSessionId && activeFid === st.mainFrameId && (st.cursorActive || st.cursor)) {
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
    // When an SPA shell completes HTML parsing while bootstrap XHR/Fetch requests are still running
    // and the body is blank — OR when a dominant same-origin content iframe (>=300x200) is still
    // loading/blank (micro-frontend / console-shell pattern) — wait briefly within remaining budget
    // so goto does not return an empty white frame before the shell/iframe mounts.
    const hydrateStateExpr = '(()=>{const b=document.body;if(!b)return "blank";const fs=b.querySelectorAll("iframe,frame");for(const fr of fs){if(fr.hasAttribute?.("data-nova-ignore"))continue;const r=fr.getBoundingClientRect?.();if(r&&r.width>=300&&r.height>=200){try{const d=fr.contentDocument;if(d){if(d.readyState==="loading")return "iframe_loading";const ib=d.body;if(!ib||((ib.innerText||"").trim().length===0&&!ib.querySelector("iframe,frame,canvas,img,video,svg,input,textarea,button")))return "iframe_loading";}}catch{}}}if((b.innerText||"").trim().length>0)return "ready";return fs.length===0&&!b.querySelector("canvas,img,video,svg,input,textarea,button")?"blank":"ready";})()';
    const spaDeadline = Math.min(deadline, Date.now() + 1200);
    while (
      Date.now() < spaDeadline
      && (pruneNetInFlight(st) > 0 || st.framesDirty)
      && !cancelToken?.isCancelled()
      && !st.detached
      && !st.dialog
      && attached.has(tabId)
      && st.mainFrameId
    ) {
      const state = await evalFrame(tabId, null, st.mainFrameId, hydrateStateExpr, 800).catch(() => 'ready');
      if (state === 'iframe_loading') {
        // Dominant same-origin iframe is still loading HTML/JS or rendering its first paint.
      } else if (state === 'blank' && pruneNetInFlight(st) > 0) {
        // Top-level SPA shell is blank while bootstrap XHR/Fetch is active.
      } else {
        break;
      }
      const left = Math.max(20, Math.min(80, spaDeadline - Date.now()));
      await new Promise(resolve => {
        let done = false;
        const finish = () => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          st.netWaiters.delete(finish);
          st.frameWaiters.delete(finish);
          resolve();
        };
        const timer = setTimeout(finish, left);
        st.netWaiters.add(finish);
        st.frameWaiters.add(finish);
      });
    }
  }
}

async function iframeTransform(tabId, chain) {
  let ox = 0, oy = 0, sx = 1, sy = 1;
  let clip = [0, 0, Infinity, Infinity];
  let hasClip = false;
  for (const { childFrameId, parentSessionId } of chain) {
    const owner = await cdp(tabId, 'DOM.getFrameOwner', { frameId: childFrameId }, parentSessionId);
    let arr = null;
    // Fast 2-RPC path via DOM.getBoxModel (content quad already excludes border & padding!).
    const box = await cdp(tabId, 'DOM.getBoxModel', { backendNodeId: owner.backendNodeId }, parentSessionId, 1500).catch(() => null);
    const q = box?.model?.content;
    if (Array.isArray(q) && q.length >= 8) {
      const xs = [q[0], q[2], q[4], q[6]], ys = [q[1], q[3], q[5], q[7]];
      const fx = Math.min(...xs), fy = Math.min(...ys);
      const fcw = Math.max(0, Math.max(...xs) - fx), fch = Math.max(0, Math.max(...ys) - fy);
      arr = [fx, fy, 1, 1, fcw, fch];
    } else {
      // Fallback for CSS-transformed/foreignObject frames or mock harnesses without DOM.getBoxModel.
      const resolved = await cdp(tabId, 'DOM.resolveNode', { backendNodeId: owner.backendNodeId }, parentSessionId);
      const objectId = resolved?.object?.objectId;
      if (!objectId) throw Error('框架元素不可访问');
      try {
        const rectRes = await cdp(tabId, 'Runtime.callFunctionOn', {
          objectId,
          returnByValue: true,
          functionDeclaration: 'function(){const r=this.getBoundingClientRect();const cs=getComputedStyle(this);const sx=this.offsetWidth?r.width/this.offsetWidth:1;const sy=this.offsetHeight?r.height/this.offsetHeight:1;const pl=parseFloat(cs.paddingLeft)||0,pt=parseFloat(cs.paddingTop)||0,pr=parseFloat(cs.paddingRight)||0,pb=parseFloat(cs.paddingBottom)||0;const bl=this.clientLeft||0,bt=this.clientTop||0;return [r.x+(bl+pl)*sx,r.y+(bt+pt)*sy,sx,sy,Math.max(0,(this.clientWidth-pl-pr)*sx),Math.max(0,(this.clientHeight-pt-pb)*sy)];}',
        }, parentSessionId);
        arr = rectRes?.result?.value || [0, 0, 1, 1];
      } finally {
        await cdp(tabId, 'Runtime.releaseObject', { objectId }, parentSessionId).catch(() => {});
      }
    }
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

async function refreshChildFrames(tabId) {
  const st = getState(tabId);
  await cdp(tabId, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }).catch(() => {});
  // Also ensure recursive auto-attach on already-attached child OOPIF sessions (for 3+ level nesting!)
  await Promise.all([...st.childFrames.values()].map(c =>
    cdp(tabId, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, c.sessionId).catch(() => {}),
  ));
  const tree = await cdp(tabId, 'Page.getFrameTree', {}).catch(() => null);
  const children = [];
  const frameSessions = new Map();
  if (tree?.frameTree?.frame?.id && !st.mainFrameId) {
    st.mainFrameId = tree.frameTree.frame.id;
  }
  collectChildFrames(tree?.frameTree, null, [], children, frameSessions);
  // Include OOPIF child sessions (recursively up to 6 nesting levels) via frame.parentId
  const oopifTrees = await Promise.all([...st.childFrames.values()].map(async child => {
    const ctree = await cdp(tabId, 'Page.getFrameTree', {}, child.sessionId).catch(() => null);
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
  if (tree?.frameTree || oopifTrees.some(Boolean)) {
    st.allFrames.clear();
    for (const c of children) {
      st.allFrames.set(c.frameId, c);
    }
    st.framesDirty = false;
  }
  return children;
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

async function resolveStepTarget(tabId, step, actionKind = '') {
  if (step.id !== undefined && step.id !== null) {
    const r = await resolveElement(tabId, step.id, actionKind);
    return { ...r, id: Number(step.id) };
  }
  if (step.target && typeof step.target === 'object') {
    const st = getState(tabId);
    const expr = `__novaBrowser.locateTarget(${JSON.stringify(step.target)},${JSON.stringify(actionKind)})`;
    const mainHit = st.mainFrameId ? await evalFrame(tabId, null, st.mainFrameId, expr).catch(err => ({ error: String(err?.message || err) })) : null;
    if (mainHit?.error && /selector 无效|TARGET_BLOCKED:/.test(mainHit.error)) throw Error(mainHit.error);
    if (mainHit && !mainHit.notFound && !mainHit.error && Number.isFinite(mainHit.x)) {
      return mainHit;
    }
    if (st.framesDirty || st.allFrames.size === 0) {
      await refreshChildFrames(tabId).catch(() => null);
    }
    const scanChildren = async () => {
      let hadEvalErr = false;
      for (const child of [...st.allFrames.values()]) {
        const subSpec = { ...step.target, timeoutMs: 220 };
        const subHit = await evalFrame(tabId, child.sessionId, child.frameId, `__novaBrowser.locateTarget(${JSON.stringify(subSpec)},${JSON.stringify(actionKind)})`).catch(err => {
          if (String(err?.message || err).includes('TARGET_BLOCKED:')) throw err;
          hadEvalErr = true;
          return null;
        });
        if (subHit && !subHit.notFound && Number.isFinite(subHit.x)) {
          const [ox, oy, sx, sy] = await iframeTransform(tabId, child.chain);
          subHit.x = ox + subHit.x * sx;
          subHit.y = oy + subHit.y * sy;
          if (Array.isArray(subHit.rect) && subHit.rect.length === 4) {
            subHit.rect = [ox + subHit.rect[0] * sx, oy + subHit.rect[1] * sy, subHit.rect[2] * sx, subHit.rect[3] * sy];
          }
          if (subHit.id !== undefined && subHit.id !== null) {
            st.frameRoutes.set(Number(subHit.id), child);
          }
          return { hit: subHit, hadEvalErr };
        }
      }
      return { hit: null, hadEvalErr };
    };
    let firstScan = await scanChildren();
    if (firstScan.hit) return firstScan.hit;
    if (firstScan.hadEvalErr) {
      await refreshChildFrames(tabId).catch(() => null);
      const retryScan = await scanChildren();
      if (retryScan.hit) return retryScan.hit;
    }
    throw Error(mainHit?.reason || mainHit?.error || `未找到匹配目标 (${JSON.stringify(step.target)})`);
  }
  return null;
}

const AX_INTERACTIVE_ROLES = new Set(['button', 'link', 'textbox', 'searchbox', 'combobox', 'checkbox', 'radio', 'switch', 'tab', 'menuitem', 'option']);
const AX_VIS_OBJECT_GROUP = 'nova-ax-vis';

const AX_BATCH_VIS_FN = `function(vw, vh, ...els) {
  const isIgnored = n => !n || n.nodeType !== 1 || Boolean(n.closest && n.closest('[data-nova-ignore]'));
  const parentOf = n => n && (n.assignedSlot || n.parentElement || (n.getRootNode && n.getRootNode().host) || null);
  const containsInRoot = (anc, node) => {
    for (let cur = node; cur; cur = cur.assignedSlot || cur.parentElement || null) {
      if (cur === anc) return true;
    }
    return false;
  };
  const isHiddenClip = st => Boolean(
    st.clipPath && /inset\\(\\s*(?:100%|50%)|rect\\(\\s*0(?:px)?\\s*,\\s*0(?:px)?|circle\\(\\s*0(?:px|%)?\\s*(?:at|\\))/i.test(st.clipPath)
  );
  const isZeroScale = tr => {
    if (!tr || tr === 'none') return false;
    if (/\\bscale(?:3d|x|y)?\\(\\s*0(?:\\.0+)?(?:\\s*,|\\s*\\))/i.test(tr)) return true;
    const m2 = tr.match(/^matrix\\(\\s*([^)]+)\\)$/i);
    if (m2) {
      const p = m2[1].split(',').map(Number);
      if (p.length >= 4 && ((Math.abs(p[0]) < 1e-4 && Math.abs(p[1]) < 1e-4) || (Math.abs(p[2]) < 1e-4 && Math.abs(p[3]) < 1e-4))) return true;
    }
    const m3 = tr.match(/^matrix3d\\(\\s*([^)]+)\\)$/i);
    if (m3) {
      const p = m3[1].split(',').map(Number);
      if (p.length >= 16 && (Math.hypot(p[0], p[1], p[2]) < 1e-4 || Math.hypot(p[4], p[5], p[6]) < 1e-4)) return true;
    }
    return false;
  };
  const styleCache = new WeakMap();
  const rectCache = new WeakMap();
  const styleOf = n => {
    let s = styleCache.get(n);
    if (!s) { s = getComputedStyle(n); styleCache.set(n, s); }
    return s;
  };
  const rectOf = n => {
    let r = rectCache.get(n);
    if (!r) { r = n.getBoundingClientRect(); rectCache.set(n, r); }
    return r;
  };
  const createsFixedBlock = st => Boolean(
    (st.transform && st.transform !== 'none')
    || (st.filter && st.filter !== 'none')
    || (st.perspective && st.perspective !== 'none')
    || (st.contain && /layout|paint|strict|content/.test(st.contain))
  );
  const ancClipFor = (startNode, isFixed) => {
    let l = 0, t = 0, ri = vw, b = vh;
    let skipOverflow = isFixed;
    let hops = 0;
    for (let n = startNode; n && n !== document.documentElement && ++hops < 64; n = parentOf(n)) {
      if (n.hidden || n.inert || (n.getAttribute && n.getAttribute('aria-hidden') === 'true') || (n.hasAttribute && n.hasAttribute('data-nova-ignore'))) {
        return null;
      }
      const st = styleOf(n);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse'
          || parseFloat(st.opacity) <= 0.01 || isHiddenClip(st) || isZeroScale(st.transform)) {
        return null;
      }
      if (skipOverflow && createsFixedBlock(st)) skipOverflow = false;
      if (!skipOverflow && n !== document.body && /hidden|clip|scroll|auto/.test((st.overflow || '') + ' ' + (st.overflowX || '') + ' ' + (st.overflowY || ''))) {
        const r = rectOf(n);
        l = Math.max(l, r.left);
        t = Math.max(t, r.top);
        ri = Math.min(ri, r.right);
        b = Math.min(b, r.bottom);
        if (ri - l < 4 || b - t < 4) return null;
      }
      if (st.position === 'fixed') skipOverflow = true;
    }
    return [l, t, ri, b];
  };
  const stackAt = (root, x, y) => {
    if (!root) return null;
    if (typeof root.elementsFromPoint === 'function') return root.elementsFromPoint(x, y) || [];
    if (typeof root.elementFromPoint === 'function') {
      const h = root.elementFromPoint(x, y);
      return h ? [h] : [];
    }
    return null;
  };
  const isUnoccluded = (el, assocLabel, disabledPtrNone, x, y) => {
    let cur = el;
    let first = true;
    let hops = 0;
    while (cur && ++hops < 16) {
      const root = (cur.getRootNode && cur.getRootNode()) || document;
      const stack = stackAt(root, x, y);
      if (stack) {
        let top = null;
        for (let k = 0; k < stack.length; k++) {
          if (!isIgnored(stack[k])) { top = stack[k]; break; }
        }
        if (!top) {
          if (!document.hidden) return false;
        } else {
          const hitSelf = top === cur || containsInRoot(cur, top);
          const hitLabel = first && assocLabel && (top === assocLabel || containsInRoot(assocLabel, top));
          const hitCanvas = first && String(top.tagName || '').toUpperCase() === 'CANVAS' && containsInRoot(top, cur);
          const hitDisabledParent = first && disabledPtrNone && containsInRoot(top, cur);
          if (!hitSelf && !hitLabel && !hitCanvas && !hitDisabledParent) return false;
        }
      }
      cur = (root !== document && root.host) ? root.host : null;
      first = false;
    }
    return true;
  };
  return els.map(el => {
    if (!el || el.nodeType !== 1 || !el.isConnected) return null;
    if (el.hidden || el.inert || (el.getAttribute && el.getAttribute('aria-hidden') === 'true') || isIgnored(el)) return null;
    const tag = String(el.tagName || '').toUpperCase();
    const role = String((el.getAttribute && el.getAttribute('role')) || '').toLowerCase();
    const st = styleOf(el);
    if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || isZeroScale(st.transform)) return null;
    const checkable = tag === 'INPUT' && (el.type === 'checkbox' || el.type === 'radio');
    const isDisabled = Boolean(el.disabled || (el.getAttribute && el.getAttribute('aria-disabled') === 'true'));
    const isDisabledSemantic = isDisabled && (tag === 'BUTTON' || tag === 'INPUT' || role === 'button');
    const zSelf = parseInt(st.zIndex, 10);
    const disabledPtrNone = isDisabledSemantic && st.pointerEvents === 'none' && !(Number.isFinite(zSelf) && zSelf < 0);
    const r = rectOf(el);
    const hiddenCheckable = checkable && (r.width < 2 || r.height < 2 || parseFloat(st.opacity) <= 0.01 || isHiddenClip(st));
    let target = el;
    let targetStyle = st;
    if (hiddenCheckable) {
      const assoc = (el.closest && el.closest('label')) || (el.labels && el.labels[0]) || null;
      if (!assoc || assoc === el || assoc.hidden || assoc.inert || (assoc.getAttribute && assoc.getAttribute('aria-hidden') === 'true')) return null;
      const lst = styleOf(assoc);
      if (!lst || lst.display === 'none' || lst.visibility === 'hidden' || lst.visibility === 'collapse'
          || parseFloat(lst.opacity) <= 0.01 || lst.pointerEvents === 'none' || isHiddenClip(lst) || isZeroScale(lst.transform)) return null;
      target = assoc;
      targetStyle = lst;
    } else {
      if (parseFloat(st.opacity) <= 0.01 || isHiddenClip(st)) return null;
      if (st.pointerEvents === 'none' && !checkable && !disabledPtrNone) return null;
    }
    const clip = ancClipFor(parentOf(target), targetStyle.position === 'fixed');
    if (!clip) return null;
    const tr = rectOf(target);
    if (tr.width < 4 || tr.height < 4) return null;
    const l = Math.max(clip[0], tr.left), t = Math.max(clip[1], tr.top);
    const ri = Math.min(clip[2], tr.right), b = Math.min(clip[3], tr.bottom);
    const cw = ri - l, ch = b - t;
    if (cw < 4 || ch < 4) return null;
    const cx = (l + ri) * 0.5, cy = (t + b) * 0.5;
    const assocLabel = checkable ? ((el.closest && el.closest('label')) || (el.labels && el.labels[0]) || null) : null;
    if (!isUnoccluded(target, assocLabel, disabledPtrNone, cx, cy)) return null;
    return { rect: [Math.round(l), Math.round(t), Math.round(cw), Math.round(ch)], x: Math.round(cx), y: Math.round(cy) };
  });
}`;

function buildAxBoxOpaqueExpr(boxes) {
  return `((boxes) => {
  const isIgnored = n => !n || n.nodeType !== 1 || Boolean(n.closest && n.closest('[data-nova-ignore]'));
  const isVisible = n => {
    let hops = 0;
    for (let cur = n; cur && cur !== document.documentElement && ++hops < 64; cur = cur.assignedSlot || cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null) {
      if (cur.hidden || cur.inert || (cur.getAttribute && cur.getAttribute('aria-hidden') === 'true')) return false;
      const st = getComputedStyle(cur);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || parseFloat(st.opacity) <= 0.01) return false;
    }
    return true;
  };
  const isOpaqueHost = n => {
    if (!n || n.nodeType !== 1) return false;
    const tag = String(n.tagName || '').toUpperCase();
    if (tag === 'CANVAS' || tag === 'EMBED' || tag === 'OBJECT') return isVisible(n);
    if (tag.includes('-') && !n.shadowRoot) return isVisible(n);
    if (!n.shadowRoot && n.childElementCount === 0 && /^(DIV|SECTION|ARTICLE|MAIN|ASIDE)$/.test(tag) && !(n.textContent || '').trim()) {
      return isVisible(n);
    }
    return false;
  };
  return boxes.map(([l, t, w, h]) => {
    const cx = l + w * 0.5, cy = t + h * 0.5;
    const stack = typeof document.elementsFromPoint === 'function'
      ? (document.elementsFromPoint(cx, cy) || [])
      : (typeof document.elementFromPoint === 'function' ? [document.elementFromPoint(cx, cy)].filter(Boolean) : []);
    let top = null;
    for (let i = 0; i < stack.length; i++) {
      if (!isIgnored(stack[i])) { top = stack[i]; break; }
    }
    return top ? isOpaqueHost(top) : false;
  });
})(${JSON.stringify(boxes)})`;
}

function hasAxHiddenProp(node) {
  const props = node?.properties;
  if (!Array.isArray(props)) return false;
  for (const p of props) {
    if ((p?.name === 'hidden' || p?.name === 'hiddenRoot') && p?.value?.value === true) {
      return true;
    }
  }
  return false;
}

function isAxNodeHidden(node, nodeById, memo) {
  if (!node) return false;
  const nid = node.nodeId;
  if (nid !== undefined && memo.has(nid)) return memo.get(nid);
  if (hasAxHiddenProp(node)) {
    if (nid !== undefined) memo.set(nid, true);
    return true;
  }
  if (nid !== undefined) memo.set(nid, false);
  const pid = node.parentId;
  if (pid !== undefined && pid !== null && nodeById.has(pid)) {
    if (isAxNodeHidden(nodeById.get(pid), nodeById, memo)) {
      if (nid !== undefined) memo.set(nid, true);
      return true;
    }
  }
  return false;
}

function isDuplicateAxRect(rects, l, t, w, h) {
  return rects.some(er =>
    Math.abs(er[0] - l) <= 6 && Math.abs(er[1] - t) <= 6
    && Math.abs(er[2] - w) <= 10 && Math.abs(er[3] - h) <= 10,
  );
}

async function verifyAxCandidatesInPage(tabId, boxCandidates, vw, vh) {
  if (!boxCandidates.length) return [];
  const resolvedList = await Promise.all(boxCandidates.map(c =>
    cdp(tabId, 'DOM.resolveNode', { backendNodeId: c.backendNodeId, objectGroup: AX_VIS_OBJECT_GROUP }, null, 800).catch(() => null),
  ));
  const verified = new Array(boxCandidates.length).fill(null);
  const withObj = [];
  const withoutObj = [];
  for (let i = 0; i < boxCandidates.length; i++) {
    const objectId = resolvedList[i]?.object?.objectId;
    if (objectId) withObj.push({ idx: i, objectId });
    else withoutObj.push({ idx: i, c: boxCandidates[i] });
  }
  try {
    if (withObj.length > 0) {
      const batchRes = await cdp(tabId, 'Runtime.callFunctionOn', {
        objectId: withObj[0].objectId,
        functionDeclaration: AX_BATCH_VIS_FN,
        arguments: [{ value: vw }, { value: vh }, ...withObj.map(w => ({ objectId: w.objectId }))],
        returnByValue: true,
      }, null, 1500).catch(() => null);
      const arr = Array.isArray(batchRes?.result?.value) ? batchRes.result.value : null;
      if (arr && arr.length === withObj.length) {
        for (let k = 0; k < withObj.length; k++) {
          verified[withObj[k].idx] = arr[k] || null;
        }
      } else {
        // Cross-realm / cross-frame fallback: parallel per-node callFunctionOn
        const singles = await Promise.all(withObj.map(w =>
          cdp(tabId, 'Runtime.callFunctionOn', {
            objectId: w.objectId,
            functionDeclaration: AX_BATCH_VIS_FN,
            arguments: [{ value: vw }, { value: vh }, { objectId: w.objectId }],
            returnByValue: true,
          }, null, 900).catch(() => null),
        ));
        for (let k = 0; k < withObj.length; k++) {
          const val = singles[k]?.result?.value;
          verified[withObj[k].idx] = Array.isArray(val) ? (val[0] || null) : null;
        }
      }
    }
    if (withoutObj.length > 0) {
      // Unresolvable virtual AX nodes (e.g. canvas/WebGL/Flutter): keep strictly when topmost hit is a visible opaque host.
      const expr = buildAxBoxOpaqueExpr(withoutObj.map(u => [u.c.l, u.c.t, u.c.w, u.c.h]));
      const fbRes = await cdp(tabId, 'Runtime.evaluate', { expression: expr, returnByValue: true }, null, 1200).catch(() => null);
      const flags = Array.isArray(fbRes?.result?.value) ? fbRes.result.value : null;
      if (flags && flags.length === withoutObj.length) {
        for (let k = 0; k < withoutObj.length; k++) {
          if (flags[k] === true) {
            const { l, t, w, h } = withoutObj[k].c;
            verified[withoutObj[k].idx] = {
              rect: [Math.round(l), Math.round(t), Math.round(w), Math.round(h)],
              x: Math.round(l + w * 0.5),
              y: Math.round(t + h * 0.5),
            };
          }
        }
      }
    }
  } finally {
    if (withObj.length > 0) {
      cdp(tabId, 'Runtime.releaseObjectGroup', { objectGroup: AX_VIS_OBJECT_GROUP }, null, 500).catch(() => {});
    }
  }
  return verified;
}

async function fallbackAxItems(tabId, baseOffset, vw, vh, st, existingItems = []) {
  const out = [];
  try {
    const res = await cdp(tabId, 'Accessibility.getFullAXTree', { depth: 16 }, null, 3000);
    const axNodes = Array.isArray(res?.nodes) ? res.nodes : [];
    const nodeById = new Map();
    for (const node of axNodes) {
      if (node?.nodeId !== undefined && node?.nodeId !== null) nodeById.set(node.nodeId, node);
    }
    const hiddenMemo = new Map();
    const candidates = [];
    for (const node of axNodes) {
      if (candidates.length >= 160) break;
      if (!node || node.ignored || !node.backendDOMNodeId) continue;
      if (isAxNodeHidden(node, nodeById, hiddenMemo)) continue;
      const role = String(node.role?.value || '').toLowerCase();
      if (!AX_INTERACTIVE_ROLES.has(role)) continue;
      candidates.push({ backendNodeId: node.backendDOMNodeId, role, name: clip(node.name?.value || '', 100) });
    }
    const existingRects = existingItems.filter(it => Array.isArray(it.rect) && it.rect.length === 4).map(it => it.rect);
    const boxCandidates = [];
    // 16-way parallel DOM.getBoxModel batches instead of serial N+1 stalls!
    for (let i = 0; i < candidates.length && boxCandidates.length < 64; i += 16) {
      const batch = candidates.slice(i, i + 16);
      const boxes = await Promise.all(batch.map(c =>
        cdp(tabId, 'DOM.getBoxModel', { backendNodeId: c.backendNodeId }, null, 800).catch(() => null),
      ));
      for (let j = 0; j < batch.length && boxCandidates.length < 64; j++) {
        const c = batch[j];
        const box = boxes[j];
        const q = box?.model?.border || box?.model?.content;
        if (!Array.isArray(q) || q.length < 8) continue;
        const xs = [q[0], q[2], q[4], q[6]], ys = [q[1], q[3], q[5], q[7]];
        const l = Math.min(...xs), r = Math.max(...xs), t = Math.min(...ys), b = Math.max(...ys);
        const w = r - l, h = b - t;
        if (w < 4 || h < 4 || r <= 0 || l >= vw || b <= 0 || t >= vh) continue;
        // Deduplicate against Light DOM items covering the same box
        if (isDuplicateAxRect(existingRects, l, t, w, h)) continue;
        boxCandidates.push({ ...c, l, t, w, h });
      }
    }
    // Single batched in-page visibility / ancestor-clip / occlusion verification drops ghost boxes.
    const verified = await verifyAxCandidatesInPage(tabId, boxCandidates, vw, vh);
    let id = baseOffset;
    for (let i = 0; i < boxCandidates.length && out.length < 40; i++) {
      const v = verified[i];
      if (!v || !Array.isArray(v.rect) || v.rect.length !== 4) continue;
      const [rl, rt, rw, rh] = v.rect;
      if (rw < 4 || rh < 4 || rl + rw <= 0 || rl >= vw || rt + rh <= 0 || rt >= vh) continue;
      if (isDuplicateAxRect(existingRects, rl, rt, rw, rh)) continue;
      existingRects.push(v.rect);
      const c = boxCandidates[i];
      const cx = Number.isFinite(v.x) ? Math.round(v.x) : Math.round(rl + rw * 0.5);
      const cy = Number.isFinite(v.y) ? Math.round(v.y) : Math.round(rt + rh * 0.5);
      const itemId = ++id;
      st.axRoutes.set(itemId, { backendNodeId: c.backendNodeId, x: cx, y: cy, rect: v.rect, role: c.role, name: c.name });
      const entry = { id: itemId, role: c.role, name: c.name, x: cx, y: cy, rect: v.rect, inView: true };
      if (c.role === 'textbox' || c.role === 'searchbox' || c.role === 'combobox') entry.editable = true;
      out.push(entry);
    }
  } catch {}
  return out;
}

async function ensureVisibleForShot(tab, opts = {}) {
  const fresh = await chrome.tabs.get(tab.id);
  let win = await chrome.windows.get(fresh.windowId);
  if (opts?.background === true) {
    // Strict Zero-Focus Background Mode: never unminimize/focus windows or steal active tab!
    return win;
  }
  if (win.state === 'minimized') {
    win = (await chrome.windows.update(fresh.windowId, { state: 'normal' })) || win;
  }
  if (!fresh.active) {
    await chrome.tabs.update(fresh.id, { active: true });
  }
  if (opts?.focusWindow === true) {
    win = (await chrome.windows.update(fresh.windowId, { focused: true })) || win;
  }
  return win;
}

function computeViewportScreenRect(mainVal, win) {
  const vp = Array.isArray(mainVal?.viewport) ? mainVal.viewport : null;
  const sm = Array.isArray(mainVal?.screenMetrics) && mainVal.screenMetrics.length >= 7 ? mainVal.screenMetrics : null;
  const innerW = Number(sm?.[4] ?? vp?.[0] ?? 0);
  const innerH = Number(sm?.[5] ?? vp?.[1] ?? 0);
  const dpr = Number(sm?.[6] ?? vp?.[2] ?? 1) || 1;
  if (innerW <= 0 || innerH <= 0) return null;

  if (sm && Number(sm[2]) > 0 && Number(sm[3]) > 0) {
    const sxCss = Number(sm[0]) || 0;
    const syCss = Number(sm[1]) || 0;
    const outerW = Number(sm[2]);
    const outerH = Number(sm[3]);
    const borderCss = Math.max(0, (outerW - innerW) * 0.5);
    const topChromeCss = Math.max(0, outerH - innerH - borderCss);
    return [
      Math.round((sxCss + borderCss) * dpr),
      Math.round((syCss + topChromeCss) * dpr),
      Math.round(innerW * dpr),
      Math.round(innerH * dpr),
      dpr,
    ];
  }

  if (win && Number.isFinite(win.left) && Number.isFinite(win.top) && Number.isFinite(win.width) && Number.isFinite(win.height)) {
    const physW = Math.round(innerW * dpr);
    const physH = Math.round(innerH * dpr);
    if (dpr > 1.05 && win.width >= physW * 0.95) {
      const borderPhys = Math.max(0, (win.width - physW) * 0.5);
      const topPhys = Math.max(0, win.height - physH - borderPhys);
      return [Math.round(win.left + borderPhys), Math.round(win.top + topPhys), physW, physH, dpr];
    }
    const borderCss = Math.max(0, (win.width - innerW) * 0.5);
    const topCss = Math.max(0, win.height - innerH - borderCss);
    return [Math.round((win.left + borderCss) * dpr), Math.round((win.top + topCss) * dpr), physW, physH, dpr];
  }
  return null;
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
  const attachStart = Date.now();
  const st = await attach(tab);
  const attachMs = Math.max(0, Date.now() - attachStart);
  if (opts._timings && typeof opts._timings === 'object') {
    opts._timings.attachMs = attachMs;
    opts._timings.shotMs = 0;
  }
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
  let winInfo = null;

  // Restore minimized window / activate tab BEFORE observe + captureScreenshot UNLESS background === true!
  if (wantEagerShot || opts.focusWindow === true) {
    winInfo = await ensureVisibleForShot(tab, opts).catch(() => null);
  } else {
    winInfo = await chrome.windows.get(tab.windowId).catch(() => null);
  }
  // If `attach()` ran while the tab was hidden or pre-navigation (`goto`/`reload`/`switch`),
  // run the infobar settle now that the tab is active and visible!
  if (st.justAttached && !st.infobarSettled && opts.background !== true && !st.dialog && !cancelToken?.isCancelled()) {
    await waitInfobarSettle(tab.id, st, 200, 80);
  }

  // Optical GPU zoom: if zoomCss is requested, query [scrollX, scrollY, innerWidth, innerHeight, dpr, vvScale] so clip is scroll-exact!
  let zoomClipped = null;
  let zoomShotClip = null;
  if (Array.isArray(zoomCss) && zoomCss.length === 4 && zoomCss[2] >= 8 && zoomCss[3] >= 8) {
    const zMeta = await cdp(tab.id, 'Runtime.evaluate', {
      expression: '[window.scrollX||0,window.scrollY||0,window.innerWidth||1280,window.innerHeight||800,window.devicePixelRatio||1,window.visualViewport?.scale||1]',
      returnByValue: true,
      silent: true,
    }, null, 1200, { abortOnDialog: true }).then(r => r?.result?.value).catch(() => null);
    if (Array.isArray(zMeta) && zMeta.length >= 6 && Number(zMeta[5]) <= 1.01) {
      const [docSx, docSy, zVw, zVh, zDpr] = zMeta.map(Number);
      const padX = Math.max(24, zoomCss[2] * 0.15);
      const padY = Math.max(24, zoomCss[3] * 0.15);
      const cx = Math.max(0, Math.round(zoomCss[0] - padX));
      const cy = Math.max(0, Math.round(zoomCss[1] - padY));
      const cw = Math.max(16, Math.round(Math.min(zVw - cx, zoomCss[2] + padX * 2)));
      const ch = Math.max(16, Math.round(Math.min(zVh - cy, zoomCss[3] + padY * 2)));
      if (cw >= 16 && ch >= 16) {
        const opticalScale = Math.min(3, Math.max(1, Math.min(1280 / cw, 900 / ch)));
        zoomShotClip = { x: docSx + cx, y: docSy + cy, width: cw, height: ch, scale: Math.max(1, opticalScale / Math.max(1, zDpr)) };
        zoomClipped = [cx, cy, cw, ch];
      }
    }
  }

  const isLoadingTabAction = opts._fromTabAction === true && tab?.status === 'loading';
  const shotTimeoutMs = opts.background === true ? 2800 : (isLoadingTabAction ? 3000 : 10000);
  let shotMs = 0;
  const captureShotNow = async () => {
    const shotStart = Date.now();
    try {
      const shotParams = { format: 'jpeg', quality: 85, fromSurface: true, optimizeForSpeed: true };
      if (zoomShotClip) shotParams.clip = zoomShotClip;
      const shot = await cdp(tab.id, 'Page.captureScreenshot', shotParams, null, shotTimeoutMs, { abortOnDialog: true });
      return { b64: shot?.data || null, err: null };
    } catch (err) {
      if (zoomShotClip) {
        zoomShotClip = null;
        zoomClipped = null;
        try {
          const fallback = await cdp(tab.id, 'Page.captureScreenshot', { format: 'jpeg', quality: 85, fromSurface: true, optimizeForSpeed: true }, null, shotTimeoutMs, { abortOnDialog: true });
          return { b64: fallback?.data || null, err: null };
        } catch {}
      }
      if (err?.code === DIALOG_ABORT_TAG || st.dialog) return { b64: null, err: '原生弹窗阻塞中，处理弹窗后自动恢复截图' };
      return { b64: null, err: String(err?.message || err) };
    } finally {
      shotMs += Math.max(0, Date.now() - shotStart);
      if (opts._timings && typeof opts._timings === 'object') {
        opts._timings.shotMs = shotMs;
      }
    }
  };

  const shotPromise = wantEagerShot ? captureShotNow() : Promise.resolve({ b64: null, err: null });

  const runObserveNow = async () => {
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
      const children = await refreshChildFrames(tab.id);
      for (const c of children) {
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
      const baseOffset = Math.max(
        Number(mainVal?.maxId) || 0,
        items.reduce((m, it) => Math.max(m, Number(it.id) || 0), 0),
      );
      const childResults = await Promise.all(topChildren.map(async (m, idx) => {
        try {
          const fArg = JSON.stringify({
            scope: opts.scope || 'viewport',
            query: opts.query || '',
            maxItems: 40,
            maxTextChars: 1000,
            idOffset: baseOffset + idx * 128,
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
          if (Array.isArray(fov.closePoint) && fov.closePoint.length === 2) {
            fov.closePoint = [Math.round(ox + fov.closePoint[0] * sx), Math.round(oy + fov.closePoint[1] * sy)];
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
    } else if ((text || '').trim().length > 0 || pruneNetInFlight(st) === 0) {
      st.framesDirty = false;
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
  };

  let obsRes, shotRes;
  try {
    [obsRes, shotRes] = await Promise.all([runObserveNow(), shotPromise]);
  } catch (err) {
    if ((err?.code === DIALOG_ABORT_TAG || err?.message === DIALOG_ABORT_TAG) && st.dialog) {
      return dialogViewPayload(tab, st);
    }
    throw err;
  }
  // Text-First Auto screenshot mode (B2): only capture pixels if visual trigger fired!
  if (isAutoShot && !cancelToken?.isCancelled() && !st.dialog) {
    const curUrl = obsRes?.mainVal?.url || tab.url || '';
    const needVisual = !opts.hasPrevShot
      || (Boolean(opts.prevUrl) && opts.prevUrl !== curUrl)
      || Boolean(obsRes?.overlay)
      || Boolean(opts.prevOverlay && !obsRes?.overlay)
      || (obsRes?.items || []).some(i => Boolean(i.canvas))
      || (obsRes?.items || []).length < 3
      || Boolean(obsRes?.mainVal?.authGate)
      || Boolean(obsRes?.mainVal?.pdfInfo)
      || Boolean(st.fileChooser)
      || Boolean(opts.forceShot);
    if (needVisual) {
      winInfo = (await ensureVisibleForShot(tab, opts).catch(() => null)) || winInfo;
      shotRes = await captureShotNow();
    }
  }

  // Post-attach & post-tab-action alignment guard:
  // 1) Check captured JPEG SOF aspect ratio against observed CSS viewport on EVERY full-viewport view
  //    (catches Viz compositor / Blink main-thread resize races even if `resize` fired mid-capture!).
  // 2) On first attach, also probe live `window.innerHeight` vs `obsH` (subsequent tab actions rely
  //    on the zero-cost JPEG SOF aspect ratio check above).
  const needHeightProbe = Boolean(st.justAttached);
  if (st.justAttached) st.justAttached = false;
  const obsW = Number(obsRes?.mainVal?.viewport?.[0]);
  const obsH = Number(obsRes?.mainVal?.viewport?.[1]);
  if (shotRes?.b64 && Number.isFinite(obsW) && obsW > 0 && Number.isFinite(obsH) && obsH > 0 && !cancelToken?.isCancelled() && !st.dialog) {
    let alignmentMismatch = false;
    if (!zoomShotClip && !zoomCss) {
      const dims = parseJpegDimensionsFromBase64(shotRes.b64);
      if (dims && dims.width > 0 && dims.height > 0) {
        const obsRatio = obsW / obsH;
        const imgRatio = dims.width / dims.height;
        if (Math.abs(imgRatio - obsRatio) / obsRatio > 0.025) {
          alignmentMismatch = true;
        }
      }
    }
    if (!alignmentMismatch && needHeightProbe) {
      const liveH = await cdp(tab.id, 'Runtime.evaluate', {
        expression: 'window.innerHeight',
        returnByValue: true,
        silent: true,
      }, null, 600, { abortOnDialog: true }).then(r => r?.result?.value).catch(() => null);
      if (typeof liveH === 'number' && Number.isFinite(liveH) && liveH > 0 && Math.abs(liveH - obsH) > 2) {
        alignmentMismatch = true;
      }
    }
    if (alignmentMismatch) {
      await sleep(90);
      try {
        [obsRes, shotRes] = await Promise.all([runObserveNow(), captureShotNow()]);
      } catch (err) {
        if ((err?.code === DIALOG_ABORT_TAG || err?.message === DIALOG_ABORT_TAG) && st.dialog) {
          return dialogViewPayload(tab, st);
        }
      }
    }
  }
  const { mainVal, items, text, overlay, scrollInfo, framesSummary } = obsRes;

  if (Array.isArray(mainVal?.viewport)) st.lastViewport = mainVal.viewport;
  const viewportScreenRect = computeViewportScreenRect(mainVal, winInfo);

  let loadingHint = mainVal?.loadingHint || null;
  const activeNetCount = pruneNetInFlight(st);
  if (activeNetCount > 0) {
    loadingHint = { ...(loadingHint || {}), activeRequests: activeNetCount };
  }

  return {
    url: mainVal?.url || tab.url || '',
    title: mainVal?.title || tab.title || '',
    readyState: mainVal?.readyState || 'complete',
    viewport: mainVal?.viewport || [1280, 800, 1],
    viewportScreenRect,
    // Keep top-frame scroll strictly bound to mainVal.scroll (never overwritten by child iframes, C-03)!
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
    zoomCss: zoomClipped ? null : zoomCss,
    zoomClipped,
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

function keyCharText(spec) {
  if (!spec) return null;
  if (spec.vk === 13 && (spec.modifiers & ~8) === 0) return '\r';
  if ([...String(spec.key || '')].length === 1 && (spec.modifiers & 7) === 0) return spec.key;
  return null;
}

function formatClipboardPayload(rawText) {
  if (typeof rawText !== 'string' || !rawText.length) return null;
  const LIMIT = 16384;
  const truncated = rawText.length > LIMIT;
  const text = truncated ? rawText.slice(0, LIMIT) : rawText;
  return {
    text,
    bytes: new TextEncoder().encode(text).length,
    rows: text.split(/\r?\n/).length,
    truncated,
    note: '本批动作复制出的剪贴板文本；表格选区为制表符分隔(TSV)，按行列解析，比看图识别更准',
  };
}

function stripUrlHash(u) {
  const s = String(u || '');
  const i = s.indexOf('#');
  if (i < 0) return s;
  const frag = s.slice(i + 1);
  // Preserve hash-routed SPAs (e.g. #/list, #!/home, #tab?a=1, #view=grid); only strip empty # or plain anchor fragments.
  return /[\/!?=]/.test(frag) ? s : s.slice(0, i);
}

async function moveCursor(tabId, x, y, durationMs, showFx = true) {
  const st = getState(tabId);
  st.cursorActive = true;
  st.cursor = [x, y];
  if (showFx && st.mainFrameId) {
    await evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.cursor.moveTo(${x.toFixed(1)},${y.toFixed(1)},${durationMs})`).catch(() => {});
  }
  await cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
}

async function clickPoint(tabId, x, y, button = 'left', clicks = 1, showFx = true) {
  const st = getState(tabId);
  const fxP = (showFx && st.mainFrameId)
    ? evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.cursor.click(${x.toFixed(1)},${y.toFixed(1)})`).catch(() => {})
    : Promise.resolve();
  const count = Math.max(1, Math.min(2, clicks));
  for (let n = 1; n <= count; n++) {
    // Pipeline mousePressed + mouseReleased concurrently with cursor click FX!
    await Promise.all([
      cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button, clickCount: n }),
      cdp(tabId, 'Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button, clickCount: n }),
    ]);
  }
  await fxP;
}

const COPY_ARM_EXPR = `(() => { try { const p = DataTransfer.prototype; if (!p.__novaOrigSet) { const orig = p.setData; Object.defineProperty(p, '__novaOrigSet', { value: orig, configurable: true }); p.setData = function(f, d) { try { if (!f || /^text\\/plain/i.test(f) || !p.__novaCaptured) Object.defineProperty(p, '__novaCaptured', { value: String(d ?? '').slice(0, 16384), configurable: true, writable: true }); } catch {} return orig.apply(this, arguments); }; } else { p.__novaCaptured = ''; } } catch {} })()`;
const COPY_DRAIN_EXPR = `(() => { try { const p = DataTransfer.prototype; const v = p.__novaCaptured || ''; if (p.__novaOrigSet) { p.setData = p.__novaOrigSet; delete p.__novaOrigSet; } delete p.__novaCaptured; return v; } catch { return ''; } })()`;

async function pressKey(tabId, keyName, showBadge = true) {
  const spec = parseKeySpec(keyName);
  if (!spec) throw Error(`不支持的按键：${keyName}`);
  const st = getState(tabId);
  const badgeP = (showBadge && st.mainFrameId)
    ? evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.cursor.badge(${JSON.stringify(keyName)})`).catch(() => {})
    : Promise.resolve();

  const isClipboardCopy = spec.command === 'copy' || spec.command === 'cut';
  const copyTs = isClipboardCopy ? Date.now() : 0;
  if (isClipboardCopy) {
    await cdp(tabId, 'Runtime.evaluate', { expression: COPY_ARM_EXPR, silent: true }, null, 800, { abortOnDialog: true }).catch(() => {});
  }

  const down = { type: 'keyDown', key: spec.key, code: spec.code, windowsVirtualKeyCode: spec.vk, modifiers: spec.modifiers };
  if (spec.command) down.commands = [spec.command];
  const ch = keyCharText(spec);
  if (ch !== null) {
    down.text = ch;
    down.unmodifiedText = ch;
  }
  const up = { type: 'keyUp', key: spec.key, code: spec.code, windowsVirtualKeyCode: spec.vk, modifiers: spec.modifiers };
  await Promise.all([
    cdp(tabId, 'Input.dispatchKeyEvent', down),
    cdp(tabId, 'Input.dispatchKeyEvent', up),
    badgeP,
  ]);

  if (!isClipboardCopy) return null;
  let copied = await cdp(tabId, 'Runtime.evaluate', { expression: COPY_DRAIN_EXPR, returnByValue: true, silent: true }, null, 800, { abortOnDialog: true })
    .then(r => (typeof r?.result?.value === 'string' ? r.result.value : ''))
    .catch(() => '');
  if (!copied && st.mainFrameId) {
    const iso = await evalFrame(tabId, null, st.mainFrameId, `__novaBrowser.drainCopiedText?.(${copyTs - 50}) ?? null`, 800).catch(() => null);
    if (typeof iso === 'string' && iso) copied = iso;
  }
  if (!copied) {
    for (const child of st.allFrames.values()) {
      const sub = await evalFrame(tabId, child.sessionId, child.frameId, `__novaBrowser.drainCopiedText?.(${copyTs - 50}) ?? null`, 600).catch(() => null);
      if (typeof sub === 'string' && sub) { copied = sub; break; }
    }
  }
  return copied || null;
}

function hasConflictingWaitUntilText(text, goneText) {
  if (typeof text !== 'string' || typeof goneText !== 'string') return false;
  const t = text.trim().toLowerCase();
  const g = goneText.trim().toLowerCase();
  if (!t || !g) return false;
  if (t === g || t.includes(g)) return true;
  const idx = g.indexOf(t);
  if (idx !== -1) {
    const prefix = g.slice(0, idx).trimEnd();
    const isNegation = /^(?:not|no|non-?|un|in|dis|未|不|无|非)$/.test(prefix)
      || /(?:^|\s)(?:not|no)$/.test(prefix);
    if (!isNegation) return true;
  }
  return false;
}

function recentErrorSummary(st, sinceMs = 0) {
  if (!st) return null;
  const log = st.devtools;
  const consoleErrs = log
    ? log.console
        .filter(e => {
          if (e.level !== 'error' && e.source !== 'exception') return false;
          if (!sinceMs) return true;
          if (typeof e.recordedAt === 'number') return e.recordedAt >= sinceMs - 2000;
          const tMs = typeof e.time === 'number' ? (e.time > 1e12 ? e.time : e.time * 1000) : 0;
          return !tMs || tMs >= sinceMs - 2000;
        })
        .slice(-5)
        .map(e => clip(e.text, 240))
    : [];
  const netSource = log ? [...log.network.values()] : [...st.xhrMeta.values()];
  const netErrs = netSource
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

  // Stale-snapshot coordinate guard: if any step targets raw x/y pixels and caller passed expectState, verify URL, scrollX/Y & viewport first
  const usesRawCoords = steps.some(s =>
    ((s.op === 'click' || s.op === 'hover' || s.op === 'type') && (s.id === undefined || s.id === null) && !s.target && typeof s.x === 'number' && typeof s.y === 'number')
    || (s.op === 'drag' && s.fromId === undefined && s.id === undefined && !s.target && s.toId === undefined && (typeof s.x1 === 'number' || typeof s.x === 'number'))
  );
  if (usesRawCoords && args.expectState && !st.dialog && st.mainFrameId) {
    const qs = await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.quickState()').catch(() => null);
    if (qs && typeof qs === 'object') {
      const exp = args.expectState;
      if (exp.url && qs.url && stripUrlHash(exp.url) !== stripUrlHash(qs.url)) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: '页面已跳转，旧截图坐标已失效，请按最新视图重新操作', actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
      if (Number.isFinite(exp.scrollY) && Math.abs((qs.scrollY ?? 0) - exp.scrollY) > 32) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: `页面已滚动（原 y=${Math.round(exp.scrollY)} -> 现 y=${Math.round(qs.scrollY)}），旧截图坐标已失效，请按最新视图重新操作`, actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
      if (Number.isFinite(exp.scrollX) && Math.abs((qs.scrollX ?? 0) - exp.scrollX) > 32) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: `页面已横向滚动（原 x=${Math.round(exp.scrollX)} -> 现 x=${Math.round(qs.scrollX)}），旧截图坐标已失效，请按最新视图重新操作`, actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
      if ((Number.isFinite(exp.vw) && qs.vw && Math.abs(qs.vw - exp.vw) > 32)
          || (Number.isFinite(exp.vh) && qs.vh && Math.abs(qs.vh - exp.vh) > 32)) {
        const view = args.viewOpts ? await doView(tab, args.viewOpts, cancelToken).catch(() => null) : null;
        return { ok: false, completed: 0, error: `视口尺寸已变化（原 ${exp.vw}x${exp.vh} -> 现 ${qs.vw}x${qs.vh}），旧截图坐标已失效，请按最新视图重新操作`, actions: [], openedTabs: [], view, actionMs: Date.now() - started, dialog: st.dialog, fileChooser: st.fileChooser };
      }
    }
  }

  // Pre-arm DOM MutationObserver epoch only when observing after a non-trivial action (skips pure wait/press/scroll & intermediate chunks).
  const isBg = args.background === true || args.viewOpts?.background === true;
  const showFx = !isBg;
  pruneNetInFlight(st);
  const preActInFlight = new Set(st.netInFlight.keys());
  const needActionEpoch = Boolean(args.viewOpts)
    && !st.dialog
    && Boolean(st.mainFrameId)
    && steps.some(s => s && s.op !== 'wait' && s.op !== 'press' && s.op !== 'scroll');
  if (needActionEpoch) {
    await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.beginActionEpoch?.()', 600).catch(() => {});
  }

  const actions = [];
  const actionReceipts = [];
  let pendingInput = null;
  const confirmed = v => v?.ok === true && v.focused === true && v.matched === true && !v.softWarn;
  const expectResults = [];
  let collected = null;
  let capturedClipboard = null;
  let completed = 0;
  let error = null;
  let mayNavigate = false;
  let didHover = false;
  let dismissedOutcome = null;
  let pendingDismiss = null;
  const DISMISS_RECONCILED_LOG = 'dismissed overlay (settled after transition)';
  const isTargetOverlayClosed = (initialOv, curOv) => {
    if (!curOv?.open) return true;
    if (!initialOv?.open) return false;
    if (Array.isArray(initialOv.rect) && initialOv.rect.length === 4
        && Array.isArray(curOv.rect) && curOv.rect.length === 4) {
      if (initialOv.kind && curOv.kind && initialOv.kind !== curOv.kind) return true;
      const [ax, ay, aw, ah] = initialOv.rect;
      const [bx, by, bw, bh] = curOv.rect;
      const dw = Math.abs(bw - aw), dh = Math.abs(bh - ah);
      const dc = Math.hypot((bx + bw * 0.5) - (ax + aw * 0.5), (by + bh * 0.5) - (ay + ah * 0.5));
      if (dw > Math.max(48, aw * 0.35) || dh > Math.max(48, ah * 0.35) || dc > Math.max(80, Math.min(aw, ah) * 0.6)) {
        return true;
      }
    }
    return false;
  };

  // Fold blind wait(ms) runs immediately preceding wait_until into a tiny <=250ms settle head-start
  // and add the remaining ms into wait_until's timeout budget so wait_until returns as soon as ready!
  const parseWaitMs = (v) => {
    if (v === undefined || v === null || v === '') return 250;
    const n = Number(v);
    return Math.min(10000, Math.max(0, Number.isFinite(n) ? n : 250));
  };
  const WAIT_BEFORE_UNTIL_HEAD_START_MS = 250;
  const waitFoldPlan = new Map(); // waitStepIdx -> { headStartMs, foldedRemMs }
  const waitUntilBonusMs = new Map(); // waitUntilStepIdx -> extraTimeoutMs
  for (let i = 0; i < steps.length;) {
    if (steps[i]?.op !== 'wait') { i++; continue; }
    const runStart = i;
    while (i < steps.length && steps[i]?.op === 'wait') i++;
    if (i < steps.length && steps[i]?.op === 'wait_until') {
      let headBudget = WAIT_BEFORE_UNTIL_HEAD_START_MS;
      let totalRem = 0;
      for (let j = runStart; j < i; j++) {
        const clamped = parseWaitMs(steps[j]?.ms);
        const headStartMs = Math.min(clamped, headBudget);
        headBudget = Math.max(0, headBudget - headStartMs);
        const foldedRemMs = Math.max(0, clamped - headStartMs);
        totalRem += foldedRemMs;
        waitFoldPlan.set(j, { headStartMs, foldedRemMs, originalMs: clamped });
      }
      if (totalRem > 0) waitUntilBonusMs.set(i, totalRem);
    }
  }

  // Detect trailing wait(ms) after interactive step(s) when view observation is active so we fold
  // dead sleep into causal Epoch + network-drain + rAF settle (standalone [wait(ms)] keeps exact sleep!).
  const INTERACTIVE_ACT_OPS = new Set(['click', 'type', 'press', 'select', 'drag', 'hover', 'scroll', 'dismiss', 'dialog', 'upload']);
  const willObserveView = Boolean(args.viewOpts) && args.screenshot !== 'none' && args.viewOpts?.screenshot !== 'none';
  let trailingWaitStart = steps.length;
  while (trailingWaitStart > 0 && steps[trailingWaitStart - 1]?.op === 'wait') {
    trailingWaitStart--;
  }
  const absorbTrailingWait = willObserveView
    && steps.length >= 2
    && trailingWaitStart > 0
    && trailingWaitStart < steps.length
    && steps.slice(0, trailingWaitStart).some(s => INTERACTIVE_ACT_OPS.has(s?.op));
  let absorbedWaitMs = 0;
  const absorbedWaitEntries = [];
  let lastInteractiveAt = 0;

  // Seamless [click, type] & [hover, click] continuity within the batch (invalidated on nav/scroll/other ops).
  let lastPointerTarget = null; // { kind: 'click' | 'hover', id: number | null, x: number, y: number, navSeq: number }
  const samePointerTarget = (last, curId, curX, curY) => {
    if (!last || st.loading || st.navSeq !== last.navSeq) return false;
    if (last.id !== null && curId !== null && last.id === curId) {
      if (Number.isFinite(curX) && Number.isFinite(curY) && Number.isFinite(last.x) && Number.isFinite(last.y)) {
        return Math.hypot(curX - last.x, curY - last.y) <= 24;
      }
      return true;
    }
    if (Number.isFinite(curX) && Number.isFinite(curY) && Number.isFinite(last.x) && Number.isFinite(last.y)) {
      return Math.hypot(curX - last.x, curY - last.y) <= 4;
    }
    return false;
  };

  for (let stepIdx = 0; stepIdx < steps.length; stepIdx++) {
    if (cancelToken?.isCancelled()) {
      error = '操作已取消';
      break;
    }
    const step = steps[stepIdx];
    if (step?.op !== 'wait' && step?.op !== 'wait_until') {
      pendingDismiss = null;
    }
    // Crisp short glide (28ms) on intermediate steps of a multi-step batch; keep first & last step smoothly visible
    const isMiddleStep = steps.length > 2 && stepIdx > 0 && stepIdx < steps.length - 1;
    const glideMs = isMiddleStep ? 28 : (steps.length > 1 ? 75 : 110);
    try {
      if (!['wait', 'wait_until', 'expect'].includes(step.op)) {
        const last = actionReceipts.at(-1);
        if (last?.inputVerification === 'unconfirmed') {
          throw Error('上一步输入未确认，已停止后续操作。请先核对当前内容，勿重复输入');
        }
        // A separate Enter after type (possibly with a wait) needs a fresh readback.
        if (pendingInput && step.op === 'press' && /(?:^|\+)\s*(enter|return)\s*$/i.test(step.key)) {
          const { targetSid, targetFid, verifyExpr } = pendingInput;
          const check = await evalFrame(tab.id, targetSid, targetFid, verifyExpr).catch(() => null);
          if (!confirmed(check)) {
            last.inputVerification = 'unconfirmed';
            throw Error('输入值或焦点已变化，未按回车。请先核对当前内容，勿重复输入');
          }
        }
        pendingInput = null;
      }
      if (st.dialog && step.op !== 'dialog') {
        throw Error(`当前页面存在未处理的原生弹窗（${st.dialog.type}: "${clip(st.dialog.message || '', 120)}"），请先使用 op="dialog"（accept=true/false）处理`);
      }
      if (step.op === 'dialog') {
        lastPointerTarget = null;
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
        lastInteractiveAt = Date.now();
        actions.push(`${accept ? 'accepted' : 'dismissed'} ${kind} dialog`);
      } else if (step.op === 'click') {
        mayNavigate = true;
        const btn = step.button || 'left';
        const cnt = step.clicks || 1;
        let x = step.x, y = step.y, desc = 'target';
        const resolved = await resolveStepTarget(tab.id, step, 'click');
        const clickedId = (resolved?.id !== undefined && resolved?.id !== null && Number.isFinite(Number(resolved.id)))
          ? Number(resolved.id)
          : null;
        if (resolved) {
          x = resolved.x; y = resolved.y;
          if ((step.id !== undefined && step.id !== null) || step.target) {
            desc = resolved.note ? `[${resolved.id}] "${resolved.name || ''}" (${resolved.note})` : `[${resolved.id}] "${resolved.name || ''}"`;
          }
        }
        const alreadyAtPoint = lastPointerTarget
          && !st.loading
          && st.navSeq === lastPointerTarget.navSeq
          && Number.isFinite(x)
          && Number.isFinite(y)
          && Math.hypot(x - lastPointerTarget.x, y - lastPointerTarget.y) <= 4;
        if (!alreadyAtPoint) {
          await moveCursor(tab.id, x, y, glideMs, showFx);
          if (showFx && resolved?.guardedRow) {
            const fresh = await resolveElement(tab.id, clickedId, 'click');
            x = fresh.x; y = fresh.y;
          }
        }
        await clickPoint(tab.id, x, y, btn, cnt, showFx);
        lastPointerTarget = (btn === 'left' && cnt === 1)
          ? { kind: 'click', id: clickedId, x, y, navSeq: st.navSeq }
          : null;
        lastInteractiveAt = Date.now();
        actions.push(`clicked ${desc}`);
      } else if (step.op === 'type') {
        let targetDesc = 'focused';
        let isSelect = false;
        let isDateLike = false;
        let isRich = false;
        let beforeVal = null;
        const resolved = await resolveStepTarget(tab.id, step, 'type');
        const effectiveId = resolved ? Number(resolved.id) : null;
        const hasId = effectiveId !== null && Number.isFinite(effectiveId);
        const route = hasId ? st.frameRoutes.get(effectiveId) : null;
        const isAx = hasId && st.axRoutes.has(effectiveId);
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        const candX = resolved ? resolved.x : step.x;
        const candY = resolved ? resolved.y : step.y;
        const coalescedClick = lastPointerTarget?.kind === 'click'
          && samePointerTarget(lastPointerTarget, hasId ? effectiveId : null, candX, candY);
        let needFocus = !isAx;
        if (resolved) {
          isSelect = resolved?.tag === 'select';
          isDateLike = resolved?.tag === 'input' && DATE_LIKE_TYPES.has(resolved?.inputType || '');
          isRich = Boolean(resolved?.isRichEditor);
          const alreadyFocused = resolved?.alreadyFocused === true;
          if (typeof resolved?.currentValue === 'string') beforeVal = resolved.currentValue;
          if (!coalescedClick && !alreadyFocused) {
            await moveCursor(tab.id, resolved.x, resolved.y, glideMs, showFx);
            if (showFx && resolved.guardedRow) {
              const fresh = await resolveElement(tab.id, effectiveId, 'type');
              resolved.x = fresh.x; resolved.y = fresh.y;
            }
          }
          if (!isSelect && !isDateLike) {
            if (!coalescedClick && !alreadyFocused) {
              await clickPoint(tab.id, resolved.x, resolved.y, 'left', 1, showFx);
            }
            needFocus = !isAx && !alreadyFocused;
            if (isAx && !coalescedClick) await sleep(15);
          }
          targetDesc = `[${effectiveId}]`;
        } else if (typeof step.x === 'number' && typeof step.y === 'number') {
          if (!coalescedClick) {
            await moveCursor(tab.id, step.x, step.y, glideMs, showFx);
            await clickPoint(tab.id, step.x, step.y, 'left', 1, showFx);
          }
          targetDesc = 'target';
        }
        if (isSelect) {
          const sel = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.selectOption(${effectiveId},${JSON.stringify(step.text || '')})`);
          actions.push(`selected "${sel?.selected || step.text || ''}" in ${targetDesc}`);
        } else if (isDateLike) {
          const dl = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.setDateLikeValue(${effectiveId},${JSON.stringify(step.text || '')})`);
          actions.push(`set date/time "${dl?.value || step.text || ''}" in ${targetDesc}`);
        } else {
          if (isAx && step.submit === true) throw Error('该控件无法核对输入值，未输入或提交，请先重新观察');
          if (needFocus) {
            const fi = await evalFrame(tab.id, targetSid, targetFid,
              '__novaBrowser.waitEditableFocus(' + (hasId ? effectiveId : 'null') + ', 180)');
            if (fi?.focused !== true) throw Error('未确认目标输入焦点，已停止输入');
            if (typeof fi.currentValue === 'string') beforeVal = fi.currentValue;
            if (fi.isRichEditor) isRich = true;
          }
          const receipt = { step: stepIdx + 1, op: 'type', inputVerification: 'unconfirmed' };
          if (step.text || step.clear !== false || step.submit === true) actionReceipts.push(receipt);
          // Skip redundant clear sequence when input is already known empty!
          const alreadyEmpty = typeof beforeVal === 'string' && beforeVal.length === 0;
          if (step.clear !== false && !alreadyEmpty) {
            await pressKey(tab.id, isMac ? 'Meta+A' : 'Ctrl+A', false);
            await pressKey(tab.id, 'Backspace', false);
            if (!isAx && await evalFrame(tab.id, targetSid, targetFid,
              '__novaBrowser.clearFocusedInput(' + (hasId ? effectiveId : 'null') + ')').catch(() => false) !== true) {
              throw Error('清空后焦点变化，已停止后续输入，请先核对内容');
            }
          }
          if (step.text) {
            if (isRich && step.text.includes('\n')) {
              const lines = String(step.text).split(/\r?\n/);
              for (let li = 0; li < lines.length; li++) {
                if (lines[li]) await cdp(tab.id, 'Input.insertText', { text: lines[li] });
                if (li < lines.length - 1) await pressKey(tab.id, 'Shift+Enter', false);
              }
            } else {
              await cdp(tab.id, 'Input.insertText', { text: step.text });
            }
          }
          // Always verify typed/cleared state BEFORE pressing Enter on submit=true!
          if (step.submit === true) await sleep(12);
          if (!isAx && (step.text || step.clear !== false || step.submit === true)) {
            const verifyExpr = `__novaBrowser.verifyTyped(${hasId ? effectiveId : 'null'},${JSON.stringify(step.text || '')},${step.clear !== false},${JSON.stringify(beforeVal)},${step.submit === true})`;
            let ver = await evalFrame(tab.id, targetSid, targetFid, verifyExpr).catch(() => null);
            if (ver?.ok === false && ver.canRepair === true && step.text && !isRich && !step.submit) {
              const fb = await evalFrame(
                tab.id,
                targetSid,
                targetFid,
                `__novaBrowser.fallbackSetInputValue?.(${hasId ? effectiveId : 'null'},${JSON.stringify(step.text)},${step.clear === false})`,
              ).catch(() => null);
              if (fb && typeof fb === 'object' && fb.ok === true) {
                ver = await evalFrame(tab.id, targetSid, targetFid, verifyExpr).catch(() => ver);
              }
            }
            if (step.submit === true && !confirmed(ver)) {
              throw Error(ver?.reason || '无法确认输入值和焦点，未按回车，请先核对当前内容');
            }
            if (confirmed(ver)) {
              receipt.inputVerification = 'matched';
              if (!step.submit) pendingInput = { targetSid, targetFid, verifyExpr };
            }
            if (ver?.ok === false) {
              throw Error(`向 ${targetDesc} 输入失败：${ver.reason || '值未写入或焦点丢失'}`);
            }
          }
          if (step.submit === true) {
            mayNavigate = true;
            await pressKey(tab.id, 'Enter', showFx);
          }
          actions.push(`typed into ${targetDesc}${step.submit ? ' + Enter' : ''}`);
        }
        if (step.submit === true || isSelect || isDateLike) {
          lastPointerTarget = null;
        } else if (Number.isFinite(candX) && Number.isFinite(candY)) {
          lastPointerTarget = { kind: 'click', id: hasId ? effectiveId : null, x: candX, y: candY, navSeq: st.navSeq };
        }
        lastInteractiveAt = Date.now();
      } else if (step.op === 'hover') {
        didHover = true;
        let x = step.x, y = step.y, desc = 'target';
        const resolved = await resolveStepTarget(tab.id, step, 'hover');
        const hoverId = (resolved?.id !== undefined && resolved?.id !== null && Number.isFinite(Number(resolved.id)))
          ? Number(resolved.id)
          : null;
        if (resolved) {
          x = resolved.x; y = resolved.y; desc = `[${resolved.id}]`;
        }
        await moveCursor(tab.id, x, y, glideMs, showFx);
        lastPointerTarget = { kind: 'hover', id: hoverId, x, y, navSeq: st.navSeq };
        lastInteractiveAt = Date.now();
        actions.push(`hovered ${desc}`);
      } else if (step.op === 'drag') {
        lastPointerTarget = null;
        let srcId = step.fromId ?? step.id ?? null;
        const dstId = step.toId ?? null;
        let x1 = step.x1 ?? step.x, y1 = step.y1 ?? step.y;
        let x2 = step.x2 ?? step.toX, y2 = step.y2 ?? step.toY;
        if (srcId !== undefined && srcId !== null) {
          const r1 = await resolveElement(tab.id, srcId, 'click');
          x1 = r1.x; y1 = r1.y;
        } else if (step.target) {
          const r1 = await resolveStepTarget(tab.id, step, 'click');
          if (r1) { x1 = r1.x; y1 = r1.y; srcId = r1.id ?? null; }
        }
        if (dstId !== undefined && dstId !== null) {
          const r2 = await resolveElement(tab.id, dstId, 'hover');
          x2 = r2.x; y2 = r2.y;
        }
        if (!Number.isFinite(x1) || !Number.isFinite(y1) || !Number.isFinite(x2) || !Number.isFinite(y2)) {
          throw Error('drag 需提供起点(id/fromId 或 x/y/x1/y1)与终点(toId 或 toX/toY/x2/y2)');
        }
        const dur = Math.max(80, Math.min(1500, step.durationMs || 240));
        const dragMode = step.mode || 'auto';
        const srcRoute = srcId !== null ? st.frameRoutes.get(Number(srcId)) || null : null;
        const dstRoute = dstId !== null ? st.frameRoutes.get(Number(dstId)) || null : null;
        const sameFrameRoute = (srcRoute && (!dstRoute || (dstRoute.frameId === srcRoute.frameId && dstRoute.sessionId === srcRoute.sessionId)))
          ? srcRoute
          : (!srcRoute && dstRoute ? dstRoute : null);
        const crossDifferentFrames = Boolean(srcRoute && dstRoute && (srcRoute.frameId !== dstRoute.frameId || srcRoute.sessionId !== dstRoute.sessionId));

        let html5Sid = null, html5Fid = st.mainFrameId;
        let fx1 = x1, fy1 = y1, fx2 = x2, fy2 = y2;
        if (sameFrameRoute && !crossDifferentFrames) {
          html5Sid = sameFrameRoute.sessionId;
          html5Fid = sameFrameRoute.frameId;
          const [ox, oy, sx, sy] = await iframeTransform(tab.id, sameFrameRoute.chain).catch(() => [0, 0, 1, 1]);
          fx1 = sx ? (x1 - ox) / sx : x1;
          fy1 = sy ? (y1 - oy) / sy : y1;
          fx2 = sx ? (x2 - ox) / sx : x2;
          fy2 = sy ? (y2 - oy) / sy : y2;
        }

        let useHtml5 = dragMode === 'html5' && !crossDifferentFrames;
        if (dragMode === 'auto' && html5Fid && !crossDifferentFrames) {
          const fromArg = srcId !== null ? Number(srcId) : 'null';
          useHtml5 = Boolean(await evalFrame(tab.id, html5Sid, html5Fid, `__novaBrowser.isHtml5Draggable(${fromArg},${fx1.toFixed(1)},${fy1.toFixed(1)})`).catch(() => false));
        }
        await moveCursor(tab.id, x1, y1, glideMs, showFx);
        if (useHtml5) {
          const fArg = srcId !== null ? Number(srcId) : 'null';
          const tArg = dstId !== null ? Number(dstId) : 'null';
          if (showFx && (html5Sid !== null || html5Fid !== st.mainFrameId)) {
            await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.glideDrag(${x1.toFixed(1)},${y1.toFixed(1)},${x2.toFixed(1)},${y2.toFixed(1)},${dur})`).catch(() => {});
          }
          const hres = await evalFrame(tab.id, html5Sid, html5Fid, `__novaBrowser.html5DragDrop(${fArg},${fx1.toFixed(1)},${fy1.toFixed(1)},${tArg},${fx2.toFixed(1)},${fy2.toFixed(1)},${dur})`).catch(() => null);
          if (hres && typeof hres === 'object' && hres.ok) {
            st.cursor = [x2, y2];
            await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x: x2, y: y2 }).catch(() => {});
            actions.push('dragged (html5 DataTransfer)');
          } else {
            // Reset cursor cleanly to drag origin so pointer fallback never sweeps backwards (x2,y2)->(x1,y1)->(x2,y2).
            useHtml5 = false;
            st.cursor = [x1, y1];
            if (showFx && st.mainFrameId) {
              await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.drag('start',${x1.toFixed(1)},${y1.toFixed(1)})`).catch(() => {});
            }
            await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x: x1, y: y1 }).catch(() => {});
          }
        }
        if (!useHtml5) {
          // Anthropomorphic Fitts pointer trajectory: press -> 6px drag-threshold nudge + 1 frame -> eased curve -> 45ms target dwell -> release!
          const segs = Math.max(8, Math.min(14, Math.round(dur / 22)));
          const dx = x2 - x1, dy = y2 - y1;
          const dist = Math.hypot(dx, dy);
          if (showFx) {
            await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.glideDrag(${x1.toFixed(1)},${y1.toFixed(1)},${x2.toFixed(1)},${y2.toFixed(1)},${dur})`).catch(() => {});
          }
          await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mousePressed', x: x1, y: y1, button: 'left', buttons: 1, clickCount: 1 });
          if (dist >= 6) {
            const nudge = Math.min(6, dist * 0.35);
            await cdp(tab.id, 'Input.dispatchMouseEvent', {
              type: 'mouseMoved',
              x: x1 + (dx / dist) * nudge,
              y: y1 + (dy / dist) * nudge,
              button: 'left',
              buttons: 1,
            });
            await sleep(16);
          }
          const nx = dist > 1 ? -dy / dist : 0;
          const ny = dist > 1 ? dx / dist : 0;
          const arcAmp = Math.min(8, dist * 0.025);
          const stepSleep = Math.max(10, Math.round(dur / segs));
          for (let i = 1; i <= segs; i++) {
            if (cancelToken?.isCancelled()) break;
            const t = i / segs;
            const ease = t * t * (3 - 2 * t);
            const arc = i === segs ? 0 : Math.sin(Math.PI * t) * arcAmp;
            const px = i === segs ? x2 : (x1 + dx * ease + nx * arc);
            const py = i === segs ? y2 : (y1 + dy * ease + ny * arc);
            await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseMoved', x: px, y: py, button: 'left', buttons: 1 });
            await sleep(stepSleep);
          }
          // Dwell ~45ms at target before mouseReleased so dnd-kit/SortableJS/rbd commit layout reorder!
          if (!cancelToken?.isCancelled()) await sleep(45);
          await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseReleased', x: x2, y: y2, button: 'left', buttons: 0, clickCount: 1 });
          if (showFx) {
            await evalFrame(tab.id, null, st.mainFrameId, `__novaBrowser.cursor.drag('end',${x2.toFixed(1)},${y2.toFixed(1)})`).catch(() => {});
          }
          st.cursor = [x2, y2];
          actions.push('dragged');
        }
        lastInteractiveAt = Date.now();
      } else if (step.op === 'scroll') {
        lastPointerTarget = null;
        const dx = Number(step.dx) || 0;
        const dy = Number(step.dy) || 0;
        const axis = step.axis === 'x' || (dx !== 0 && dy === 0) ? 'x' : 'y';
        let targetId = step.id !== undefined && step.id !== null ? Number(step.id) : null;
        if (targetId === null && step.target) {
          const r = await resolveStepTarget(tab.id, step, 'scroll');
          if (r?.id !== undefined && r?.id !== null) targetId = Number(r.id);
        }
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
        let rect = Array.isArray(info?.rect) && info.rect.length === 4 ? info.rect.map(Number) : null;
        if (route && info && !hasCoords) {
          const [ox, oy, sx, sy] = await iframeTransform(tab.id, route.chain).catch(() => [0, 0, 1, 1]);
          x = ox + x * sx;
          y = oy + y * sy;
          if (rect) {
            rect = [ox + rect[0] * sx, oy + rect[1] * sy, ox + rect[2] * sx, oy + rect[3] * sy];
          }
        } else if (targetId !== null && !info) {
          const r = await resolveElement(tab.id, targetId);
          x = r.x; y = r.y;
        }
        // Keep cursor in place on bare scroll when already inside the target scroll container (modest inner margin).
        let keepCursor = false;
        if (!hasCoords && rect && rect.every(Number.isFinite) && Array.isArray(st.cursor) && Number.isFinite(st.cursor[0]) && Number.isFinite(st.cursor[1])) {
          const [rl, rt, rr, rb] = rect;
          const mx = Math.min(24, Math.max(0, (rr - rl) * 0.15));
          const my = Math.min(24, Math.max(0, (rb - rt) * 0.15));
          if (st.cursor[0] >= rl + mx && st.cursor[0] <= rr - mx && st.cursor[1] >= rt + my && st.cursor[1] <= rb - my) {
            x = st.cursor[0];
            y = st.cursor[1];
            keepCursor = true;
          }
        }
        const beforeTop = Number(info?.top ?? 0);
        const beforeLeft = Number(info?.left ?? 0);
        if (!keepCursor) {
          await moveCursor(tab.id, x, y, 45, showFx);
        }
        await cdp(tab.id, 'Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: dx, deltaY: dy });
        await sleep(20);
        const after = await evalFrame(tab.id, targetSid, targetFid,
          `__novaBrowser.verifyOrFallbackScroll(${targetId === null ? 'null' : targetId},${dx},${dy},${beforeTop},${beforeLeft},${hasCoords || axis === 'x'})`).catch(() => null);
        if (after && axis === 'x' && Number.isFinite(after.afterLeft)) {
          actions.push(`scrolled x: ${after.beforeLeft} -> ${after.afterLeft}/${after.maxX ?? 0}`);
        } else if (after && Number.isFinite(after.afterTop)) {
          actions.push(`scrolled y: ${after.beforeTop} -> ${after.afterTop}/${after.maxY}`);
        } else {
          actions.push(`scrolled dx=${dx} dy=${dy}`);
        }
        lastInteractiveAt = Date.now();
      } else if (step.op === 'press') {
        lastPointerTarget = null;
        if (String(step.key || '').toLowerCase() === 'enter') mayNavigate = true;
        const copied = await pressKey(tab.id, step.key, showFx);
        if (copied) capturedClipboard = formatClipboardPayload(copied);
        lastInteractiveAt = Date.now();
        actions.push(`pressed ${step.key}`);
      } else if (step.op === 'dismiss') {
        lastPointerTarget = null;
        mayNavigate = true;
        const DISMISS_POLL_MS = 240;
        const DISMISS_POLL_INITIAL_MS = 15;
        const transformOvPts = async (state, route) => {
          const out = { ...(state || { open: false }) };
          const hasOut = Array.isArray(out.outsidePoint) && out.outsidePoint.length === 2;
          const hasClose = Array.isArray(out.closePoint) && out.closePoint.length === 2;
          if (route && (hasOut || hasClose)) {
            const [ox, oy, sx, sy] = await iframeTransform(tab.id, route.chain).catch(() => [0, 0, 1, 1]);
            out.outsidePoint = hasOut ? [ox + out.outsidePoint[0] * sx, oy + out.outsidePoint[1] * sy] : null;
            out.closePoint = hasClose ? [ox + out.closePoint[0] * sx, oy + out.closePoint[1] * sy] : null;
          } else {
            out.outsidePoint = hasOut ? out.outsidePoint : null;
            out.closePoint = hasClose ? out.closePoint : null;
          }
          return out;
        };
        let ovRoute = null;
        let ov = await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser.overlayState()').catch(() => ({ open: false }));
        if (!ov?.open && st.overlayFrame) {
          const fov = await evalFrame(tab.id, st.overlayFrame.sessionId, st.overlayFrame.frameId, '__novaBrowser.overlayState()').catch(() => null);
          if (fov?.open) {
            ovRoute = st.overlayFrame;
            ov = await transformOvPts(fov, ovRoute);
          }
        } else {
          ov = await transformOvPts(ov, null);
        }
        const initialOv = ov;
        const checkSid = ovRoute ? ovRoute.sessionId : null;
        const checkFid = ovRoute ? ovRoute.frameId : st.mainFrameId;
        const wasOpen = Boolean(ov?.open);
        const pollOverlayClosed = async (maxWaitMs = DISMISS_POLL_MS) => {
          const pollDeadline = Date.now() + maxWaitMs;
          let lastState = { open: true };
          let first = true;
          while (true) {
            const left = pollDeadline - Date.now();
            const interval = first ? (first = false, DISMISS_POLL_INITIAL_MS) : 45;
            const stepWait = Math.min(interval, Math.max(0, left));
            if (stepWait > 0) {
              if (cancelToken) {
                if (await cancelToken.sleep(stepWait)) throw Error('操作已取消');
              } else {
                await sleep(stepWait);
              }
            }
            lastState = await evalFrame(tab.id, checkSid, checkFid, '__novaBrowser.overlayState()').catch(() => ({ open: false }));
            if (isTargetOverlayClosed(initialOv, lastState)) return { closed: true, state: lastState };
            if (Date.now() >= pollDeadline) return { closed: false, state: lastState };
          }
        };
        let dismissedNow = false;
        let clickedOutside = false;
        let pressedEscape = false;
        if (!wasOpen) {
          // No open overlay detected: send Escape only (never blind-click blank background).
          await pressKey(tab.id, 'Escape', showFx);
          dismissedOutcome = false;
          actions.push('dismiss: no overlay detected; pressed Escape (dismissed: false)');
          dismissedNow = true;
        } else {
          // Unified order (matches cdp_direct.rs): `!hasConfirm` popovers try inert outside click first (keeps drafts),
          // then Escape fallback; `hasConfirm` dialogs try Escape first, then inert outside click; then `closePoint`.
          const keepDraft = initialOv?.hasConfirm === false;
          const order = keepDraft ? ['outside', 'escape'] : ['escape', 'outside'];
          for (const method of order) {
            if (dismissedNow) break;
            if (method === 'outside') {
              const pt = Array.isArray(ov?.outsidePoint) && ov.outsidePoint.length === 2 ? ov.outsidePoint : null;
              if (pt) {
                clickedOutside = true;
                const [ox, oy] = pt;
                await moveCursor(tab.id, ox, oy, glideMs, showFx);
                await clickPoint(tab.id, ox, oy, 'left', 1, showFx);
                const clickPoll = await pollOverlayClosed(DISMISS_POLL_MS);
                if (clickPoll.closed) {
                  dismissedNow = true;
                  dismissedOutcome = true;
                  actions.push('dismissed overlay by clicking inert whitespace');
                } else {
                  ov = await transformOvPts(clickPoll.state, ovRoute);
                }
              }
            } else {
              pressedEscape = true;
              await pressKey(tab.id, 'Escape', showFx);
              const escPoll = await pollOverlayClosed(DISMISS_POLL_MS);
              if (escPoll.closed) {
                dismissedNow = true;
                dismissedOutcome = true;
                actions.push('dismissed overlay via Escape');
              } else {
                ov = await transformOvPts(escPoll.state, ovRoute);
              }
            }
          }
        }
        // Step 3: If STILL open, click ONLY an unambiguous dedicated top-right close button (`ov.closePoint`).
        if (!dismissedNow) {
          if (Array.isArray(ov?.closePoint) && ov.closePoint.length === 2) {
            const [cx, cy] = ov.closePoint;
            await moveCursor(tab.id, cx, cy, glideMs, showFx);
            await clickPoint(tab.id, cx, cy, 'left', 1, showFx);
            const closePoll = await pollOverlayClosed(DISMISS_POLL_MS);
            dismissedOutcome = closePoll.closed;
            actions.push(closePoll.closed
              ? 'dismissed overlay via close button'
              : 'dismiss: overlay remained open after Escape, inert click, and close button (dismissed: false)');
          } else {
            dismissedOutcome = false;
            actions.push(clickedOutside && pressedEscape
              ? 'dismiss: overlay remained open after Escape and inert click (dismissed: false)'
              : (clickedOutside
                ? 'dismiss: overlay remained open after inert click (dismissed: false)'
                : 'dismiss: no safe inert blank point found after Escape; skipped click (dismissed: false)'));
          }
        }
        if (wasOpen && dismissedOutcome === false) {
          let viewRect = Array.isArray(initialOv?.rect) && initialOv.rect.length === 4 ? initialOv.rect : null;
          if (ovRoute && viewRect) {
            const [ox, oy, sx, sy] = await iframeTransform(tab.id, ovRoute.chain).catch(() => [0, 0, 1, 1]);
            viewRect = [
              Math.round(ox + viewRect[0] * sx),
              Math.round(oy + viewRect[1] * sy),
              Math.round(viewRect[2] * sx),
              Math.round(viewRect[3] * sy),
            ];
          }
          pendingDismiss = {
            actionIdx: actions.length - 1,
            initialOv: { open: true, kind: initialOv?.kind, rect: viewRect },
          };
        }
        lastInteractiveAt = Date.now();
      } else if (step.op === 'wait') {
        lastPointerTarget = null;
        if (showFx) {
          await evalFrame(tab.id, null, st.mainFrameId, '__novaBrowser?.cursor?.keepAlive?.()').catch(() => {});
        }
        const total = parseWaitMs(step.ms);
        const fold = waitFoldPlan.get(stepIdx);
        if (fold) {
          if (fold.headStartMs > 0) {
            if (cancelToken) {
              const aborted = await cancelToken.sleep(fold.headStartMs);
              if (aborted) throw Error('操作已取消');
            } else {
              await sleep(fold.headStartMs);
            }
          }
          actions.push(fold.foldedRemMs > 0
            ? `folded wait ${fold.originalMs}ms into wait_until (${fold.headStartMs}ms head-start)`
            : `waited ${fold.originalMs}ms`);
        } else if (absorbTrailingWait && stepIdx >= trailingWaitStart) {
          absorbedWaitMs += total;
          if (total > 0) {
            absorbedWaitEntries.push({ idx: actions.length, origMs: total });
            actions.push(`waited 0ms (absorbed ${total}ms)`);
          } else {
            actions.push('waited 0ms');
          }
        } else if (total > 0 && cancelToken) {
          const aborted = await cancelToken.sleep(total);
          if (aborted) throw Error('操作已取消');
          actions.push(`waited ${total}ms`);
        } else if (total > 0) {
          await sleep(total);
          actions.push(`waited ${total}ms`);
        } else {
          actions.push('waited 0ms');
        }
      } else if (step.op === 'wait_until') {
        lastPointerTarget = null;
        const bonusMs = waitUntilBonusMs.get(stepIdx) || 0;
        const baseTimeout = Math.max(100, Number(step.timeoutMs) || 10000);
        const timeoutMs = Math.min(60000, baseTimeout + bonusMs);
        const deadline = Date.now() + timeoutMs;

        const runWaitPhase = async (phaseSpec, phaseDeadline, checkNetIdle) => {
          const needDomCheck = Object.keys(phaseSpec).length > 0;
          const hasGoneText = typeof phaseSpec.goneText === 'string' && phaseSpec.goneText.length > 0;
          const hasPosPred = Boolean(phaseSpec.text || phaseSpec.selector || phaseSpec.urlContains);
          let lastDetail = '超时未满足条件';
          let idleSince = 0;
          let lastFrameRefreshAt = 0;

          const maybeRefreshFrames = async (force = false) => {
            const now = Date.now();
            if (!force && !st.framesDirty && (now - lastFrameRefreshAt) < 400) return false;
            const prevKeys = new Set(st.allFrames.keys());
            lastFrameRefreshAt = now;
            await refreshChildFrames(tab.id).catch(() => null);
            if (st.allFrames.size !== prevKeys.size) return true;
            for (const fid of st.allFrames.keys()) {
              if (!prevKeys.has(fid)) return true;
            }
            return false;
          };

          const checkChildFrames = async (specToCheck, { stopOnMatch = false, stopOnFail = false } = {}) => {
            let anyMatched = false;
            let anyFailed = false;
            let evalError = false;
            for (const child of [...st.allFrames.values()]) {
              if (cancelToken?.isCancelled()) throw Error('操作已取消');
              const fchk = await evalFrame(tab.id, child.sessionId, child.frameId, `__novaBrowser.checkExpect(${JSON.stringify(specToCheck)})`, 1500).catch(() => null);
              if (!fchk) {
                evalError = true;
                continue;
              }
              if (fchk.ok === true) {
                anyMatched = true;
                if (stopOnMatch) break;
              } else {
                anyFailed = true;
                if (stopOnFail) break;
              }
            }
            return { anyMatched, anyFailed, evalError };
          };

          while (Date.now() <= phaseDeadline) {
            if (cancelToken?.isCancelled()) throw Error('操作已取消');
            if (st.dialog) throw Error(`等待期间弹出原生弹窗（${st.dialog.type}），请先处理`);
            let okNow = true;
            if (checkNetIdle) {
              const activeNet = pruneNetInFlight(st);
              if (activeNet === 0) {
                if (!idleSince) idleSince = Date.now();
                if (Date.now() - idleSince < 300) okNow = false;
              } else {
                idleSince = 0;
                okNow = false;
                lastDetail = `仍有 ${activeNet} 个网络请求进行中`;
              }
            }
            if (okNow && needDomCheck && st.mainFrameId) {
              if (st.framesDirty) {
                await maybeRefreshFrames(true);
              }
              const rem = Math.max(40, phaseDeadline - Date.now());
              const inPageWait = (!checkNetIdle && st.allFrames.size === 0) ? Math.min(800, rem) : 0;
              const waitExpr = inPageWait > 0
                ? `(__novaBrowser.waitUntilInPage ? __novaBrowser.waitUntilInPage(${JSON.stringify(phaseSpec)},${inPageWait}) : __novaBrowser.checkExpect(${JSON.stringify(phaseSpec)}))`
                : `__novaBrowser.checkExpect(${JSON.stringify(phaseSpec)})`;
              const evalP = evalFrame(tab.id, null, st.mainFrameId, waitExpr, Math.max(3000, inPageWait + 1000)).catch(() => null);
              const raced = cancelToken
                ? await Promise.race([
                    evalP.then(v => ({ kind: 'eval', v })),
                    cancelToken.sleep(Math.max(50, inPageWait || 160)).then(aborted => ({ kind: 'sleep', aborted })),
                  ])
                : { kind: 'eval', v: await evalP };
              if (raced.kind === 'sleep' && raced.aborted) throw Error('操作已取消');
              const chk = raced.kind === 'eval' ? raced.v : await evalP;
              const mainOk = chk === true || chk?.ok === true;
              const mainHasGoneText = hasGoneText && (
                Array.isArray(chk?.checks)
                  ? chk.checks.some(c => c.kind === 'goneText' && !c.ok)
                  : (!mainOk && !hasPosPred)
              );
              const mainUrlOk = Boolean(
                phaseSpec.urlContains
                && Array.isArray(chk?.checks)
                && chk.checks.some(c => c.kind === 'urlContains' && c.ok),
              );

              if (mainOk) {
                if (hasGoneText && (st.allFrames.size > 0 || chk?.hasIframes === true || st.framesDirty)) {
                  if (st.allFrames.size === 0 || st.framesDirty) {
                    await maybeRefreshFrames(true);
                  }
                  if (st.allFrames.size > 0) {
                    const goneRes = await checkChildFrames({ goneText: phaseSpec.goneText }, { stopOnFail: true });
                    if (goneRes.anyFailed) {
                      okNow = false;
                      lastDetail = `未满足：goneText=${JSON.stringify(phaseSpec.goneText)}`;
                    }
                  }
                }
              } else if (mainHasGoneText) {
                okNow = false;
                if (chk?.detail) lastDetail = chk.detail;
              } else {
                if (st.framesDirty || (chk?.hasIframes === true && st.allFrames.size === 0)) {
                  await maybeRefreshFrames(true);
                } else if (chk?.hasIframes !== false || st.allFrames.size > 0) {
                  await maybeRefreshFrames(false);
                }
                let subOk = false;
                const childPosSpec = hasPosPred ? {
                  ...(phaseSpec.selector ? { selector: phaseSpec.selector } : {}),
                  ...(phaseSpec.text ? { text: phaseSpec.text } : {}),
                  ...(phaseSpec.urlContains && !mainUrlOk ? { urlContains: phaseSpec.urlContains } : {}),
                } : null;
                if (st.allFrames.size > 0 && childPosSpec && Object.keys(childPosSpec).length > 0) {
                  let res = await checkChildFrames(childPosSpec, { stopOnMatch: true });
                  if (!res.anyMatched && res.evalError) {
                    const changed = await maybeRefreshFrames(true);
                    if (changed && st.allFrames.size > 0) {
                      res = await checkChildFrames(childPosSpec, { stopOnMatch: true });
                    }
                  }
                  if (res.anyMatched) {
                    if (hasGoneText) {
                      const goneRes = await checkChildFrames({ goneText: phaseSpec.goneText }, { stopOnFail: true });
                      subOk = !goneRes.anyFailed;
                    } else {
                      subOk = true;
                    }
                  }
                }
                if (!subOk) {
                  okNow = false;
                  if (chk?.detail) lastDetail = chk.detail;
                }
              }
            }
            if (okNow) return { matched: true, lastDetail };
            const remMs = phaseDeadline - Date.now();
            if (remMs <= 0) break;
            const left = Math.min(140, Math.max(20, remMs));
            if (cancelToken) {
              if (await cancelToken.sleep(left)) throw Error('操作已取消');
            } else {
              await sleep(left);
            }
          }
          return { matched: false, lastDetail };
        };

        if (hasConflictingWaitUntilText(step.text, step.goneText)) {
          // Contradictory text + goneText (e.g. text="Loading", goneText="Loading"):
          // Phase 1 briefly watches for `text` to appear (<= min(600ms, timeoutMs/4), non-fatal if already gone),
          // Phase 2 waits for `goneText` to disappear alongside any other predicates.
          const phase1Budget = Math.min(600, Math.floor(timeoutMs / 4));
          if (phase1Budget > 0) {
            await runWaitPhase({ text: step.text }, Math.min(deadline, Date.now() + phase1Budget), false);
          }
          const phase2Spec = {
            ...(step.selector ? { selector: step.selector } : {}),
            ...(step.goneText ? { goneText: step.goneText } : {}),
            ...(step.urlContains ? { urlContains: step.urlContains } : {}),
          };
          const res = await runWaitPhase(phase2Spec, deadline, step.networkIdle === true);
          if (!res.matched) throw Error(`wait_until 超时（${timeoutMs}ms）：${res.lastDetail}`);
          actions.push('wait_until satisfied (two-phase)');
        } else {
          const spec = {
            ...(step.selector ? { selector: step.selector } : {}),
            ...(step.text ? { text: step.text } : {}),
            ...(step.goneText ? { goneText: step.goneText } : {}),
            ...(step.urlContains ? { urlContains: step.urlContains } : {}),
          };
          const res = await runWaitPhase(spec, deadline, step.networkIdle === true);
          if (!res.matched) throw Error(`wait_until 超时（${timeoutMs}ms）：${res.lastDetail}`);
          actions.push('wait_until satisfied');
        }
      } else if (step.op === 'expect') {
        let effectiveId = step.id !== undefined && step.id !== null ? Number(step.id) : null;
        if (effectiveId === null && step.target) {
          const r = await resolveStepTarget(tab.id, step, 'expect');
          if (r?.id !== undefined && r?.id !== null) effectiveId = Number(r.id);
        }
        const hasId = effectiveId !== null && Number.isFinite(effectiveId);
        const route = hasId ? st.frameRoutes.get(effectiveId) : null;
        const targetSid = route ? route.sessionId : null;
        const targetFid = route ? route.frameId : st.mainFrameId;
        const spec = {
          ...(step.selector ? { selector: step.selector } : {}),
          ...(step.text ? { text: step.text } : {}),
          ...(step.goneText ? { goneText: step.goneText } : {}),
          ...(step.urlContains ? { urlContains: step.urlContains } : {}),
          ...(hasId ? { id: effectiveId } : {}),
          ...(typeof step.value === 'string' ? { value: step.value } : {}),
        };
        let chk = await evalFrame(tab.id, targetSid, targetFid, `__novaBrowser.checkExpect(${JSON.stringify(spec)})`, 5000);
        if (!hasId) {
          const hasGone = typeof spec.goneText === 'string' && spec.goneText.length > 0;
          const mainHasGone = hasGone && Array.isArray(chk?.checks) && chk.checks.some(c => c.kind === 'goneText' && !c.ok);
          if (chk?.ok && hasGone && (st.allFrames.size > 0 || chk?.hasIframes === true || st.framesDirty)) {
            if (st.allFrames.size === 0 || st.framesDirty) await refreshChildFrames(tab.id).catch(() => null);
            for (const child of [...st.allFrames.values()]) {
              const subGone = await evalFrame(tab.id, child.sessionId, child.frameId, `__novaBrowser.checkExpect(${JSON.stringify({ goneText: spec.goneText })})`, 2500).catch(() => null);
              if (subGone && subGone.ok === false) {
                chk = subGone;
                break;
              }
            }
          } else if (!chk?.ok && !mainHasGone) {
            if (st.framesDirty || (chk?.hasIframes === true && st.allFrames.size === 0)) {
              await refreshChildFrames(tab.id).catch(() => null);
            }
            const mainUrlOk = Boolean(spec.urlContains && Array.isArray(chk?.checks) && chk.checks.some(c => c.kind === 'urlContains' && c.ok));
            const childSpec = {
              ...(spec.selector ? { selector: spec.selector } : {}),
              ...(spec.text ? { text: spec.text } : {}),
              ...(spec.urlContains && !mainUrlOk ? { urlContains: spec.urlContains } : {}),
            };
            if (st.allFrames.size > 0 && Object.keys(childSpec).length > 0) {
              for (const child of [...st.allFrames.values()]) {
                const subChk = await evalFrame(tab.id, child.sessionId, child.frameId, `__novaBrowser.checkExpect(${JSON.stringify(childSpec)})`, 2500).catch(() => null);
                if (subChk?.ok) {
                  let goneOk = true;
                  if (hasGone) {
                    for (const c2 of [...st.allFrames.values()]) {
                      const sg = await evalFrame(tab.id, c2.sessionId, c2.frameId, `__novaBrowser.checkExpect(${JSON.stringify({ goneText: spec.goneText })})`, 2500).catch(() => null);
                      if (sg && sg.ok === false) { goneOk = false; break; }
                    }
                  }
                  if (goneOk) { chk = subChk; break; }
                }
              }
            }
          }
        }
        expectResults.push(chk || { ok: false, detail: '断言执行失败' });
        actions.push(`expect ${chk?.ok ? 'passed' : `failed (${chk?.detail || ''})`}`);
      } else if (step.op === 'collect_list') {
        lastPointerTarget = null;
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
        lastPointerTarget = null;
        let effectiveId = step.id !== undefined && step.id !== null ? Number(step.id) : null;
        let resolvedUploadBtn = null;
        if (effectiveId === null && step.target) {
          resolvedUploadBtn = await resolveStepTarget(tab.id, step, 'click');
          if (resolvedUploadBtn?.id !== undefined && resolvedUploadBtn?.id !== null) effectiveId = Number(resolvedUploadBtn.id);
        }
        const hasId = effectiveId !== null && Number.isFinite(effectiveId);
        const hasSel = typeof step.selector === 'string' && step.selector.trim().length > 0;
        let uploaded = false;

        // 1. Fast path: if CDP intercepted a pending fileChooserOpened and caller did not override with selector/id, fulfill it (clearing stale state in finally!).
        if (!hasId && !hasSel && st.fileChooser?.backendNodeId) {
          const fc = st.fileChooser;
          try {
            await cdp(tab.id, 'DOM.setFileInputFiles', { backendNodeId: fc.backendNodeId, files: step.files }, fc.sessionId || null);
            uploaded = true;
            actions.push(`uploaded ${step.files.length} file(s) via intercepted fileChooser`);
          } catch {
            // Stale backendNodeId — fall through to DOM search below!
          } finally {
            st.fileChooser = null;
          }
        }

        if (!uploaded) {
          const selArg = hasSel ? JSON.stringify(step.selector) : 'null';
          const idArg = hasId ? String(effectiveId) : 'null';
          const expr = `__novaBrowser.findFileInput(${selArg},${idArg})`;
          const targets = [];
          if (hasId && st.frameRoutes.has(effectiveId)) {
            const r = st.frameRoutes.get(effectiveId);
            targets.push({ sid: r.sessionId, fid: r.frameId });
          } else {
            if (st.framesDirty || st.allFrames.size === 0) {
              await refreshChildFrames(tab.id).catch(() => null);
            }
            targets.push({ sid: null, fid: st.mainFrameId });
            const seenFrames = new Set([`:${st.mainFrameId}`]);
            for (const r of [...st.allFrames.values(), ...st.frameRoutes.values()]) {
              const k = `${r.sessionId || ''}:${r.frameId}`;
              if (!seenFrames.has(k)) { seenFrames.add(k); targets.push({ sid: r.sessionId, fid: r.frameId }); }
            }
          }
          let lastErr = null;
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
                actions.push(`uploaded ${step.files.length} file(s)`);
                break;
              } finally {
                await cdp(tab.id, 'Runtime.releaseObject', { objectId }, t.sid).catch(() => {});
              }
            } catch (e) {
              lastErr = String(e?.message || e);
            }
          }

          // 3. 1-Step Dynamic File Upload: if target id is a JS button that creates <input type="file"> on click,
          // click it under Page.setInterceptFileChooserDialog and fulfill fileChooserOpened immediately!
          if (!uploaded && hasId && !lastErr) {
            st.fileChooser = null;
            const r = resolvedUploadBtn || await resolveElement(tab.id, effectiveId, 'click');
            const waitFc = new Promise(resolve => {
              const timer = setTimeout(() => { st.fileChooserWaiters.delete(onFc); resolve(false); }, 400);
              function onFc() { clearTimeout(timer); resolve(true); }
              st.fileChooserWaiters.add(onFc);
            });
            await moveCursor(tab.id, r.x, r.y, glideMs, showFx);
            await clickPoint(tab.id, r.x, r.y, 'left', 1, showFx);
            await waitFc;
            if (st.fileChooser?.backendNodeId) {
              const fc = st.fileChooser;
              try {
                await cdp(tab.id, 'DOM.setFileInputFiles', { backendNodeId: fc.backendNodeId, files: step.files }, fc.sessionId || null);
                uploaded = true;
                actions.push(`uploaded ${step.files.length} file(s) via clicked fileChooser [${effectiveId}]`);
              } finally {
                st.fileChooser = null;
              }
            }
          }

          if (!uploaded) throw Error(lastErr || '未找到可用的 file input（支持 selector、元素 id 或点击触发文件选择器）');
        }
        lastInteractiveAt = Date.now();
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

  // Causal XHR drain + 1.2s Frozen-Renderer Bailout (C-01, C-04) + Trailing wait(ms) Causal Settle Absorption!
  let rendererFrozen = false;
  if (args.viewOpts && !error && !st.dialog && !cancelToken?.isCancelled()) {
    const hasCausalNet = () => {
      pruneNetInFlight(st);
      return [...st.netInFlight.keys()].some(id => !preActInFlight.has(id));
    };
    if (mayNavigate || absorbedWaitMs > 0) {
      const settleStartedAt = Date.now();
      if (absorbedWaitMs > 0) {
        const floorTarget = Math.min(60, absorbedWaitMs);
        const elapsedSinceAct = lastInteractiveAt > 0 ? Math.max(0, settleStartedAt - lastInteractiveAt) : 0;
        const floorRem = Math.max(15, floorTarget - elapsedSinceAct);
        if (cancelToken) {
          if (await cancelToken.sleep(floorRem)) error = '操作已取消';
        } else {
          await sleep(floorRem);
        }
      } else {
        await sleep(20);
      }
      if (args.viewOpts && !error && !st.dialog && !cancelToken?.isCancelled()) {
        const freshTab = await chrome.tabs.get(tab.id).catch(() => null);
        if (st.loading || freshTab?.status !== 'complete' || freshTab?.pendingUrl) {
          const loadBudget = absorbedWaitMs > 0 ? Math.max(3000, Math.min(absorbedWaitMs, 3000)) : 3000;
          await waitForLoad(tab.id, loadBudget, cancelToken);
        } else if (st.mainFrameId) {
          // Drain XHR/Fetch requests initiated BY THIS ACTION BATCH before settling DOM!
          const netCap = absorbedWaitMs > 0 ? Math.max(650, Math.min(absorbedWaitMs, 3000)) : 650;
          if (hasCausalNet()) {
            const netDeadline = Date.now() + netCap;
            while (hasCausalNet() && !st.dialog && !cancelToken?.isCancelled() && Date.now() < netDeadline) {
              const left = Math.max(15, netDeadline - Date.now());
              const waitNet = new Promise(resolve => {
                const t = setTimeout(() => { st.netWaiters.delete(onNet); resolve(false); }, left);
                function onNet() { if (!hasCausalNet()) { clearTimeout(t); st.netWaiters.delete(onNet); resolve(false); } }
                st.netWaiters.add(onNet);
              });
              if (cancelToken) {
                const aborted = await Promise.race([waitNet, cancelToken.sleep(left)]);
                if (aborted === true) { error = '操作已取消'; break; }
              } else {
                await waitNet;
              }
            }
          }
          if (args.viewOpts && !error && !st.dialog && !cancelToken?.isCancelled()) {
            const maxWait = absorbedWaitMs > 0 ? Math.max(480, Math.min(absorbedWaitMs, 3000)) : 480;
            const elapsedSettle = absorbedWaitMs > 0 ? Math.max(0, Date.now() - settleStartedAt) : 0;
            const settleMax = absorbedWaitMs > 0 ? Math.max(180, maxWait - elapsedSettle) : maxWait;
            const fastNoChange = absorbedWaitMs > 0 ? Math.min(65, Math.max(28, Math.min(60, absorbedWaitMs))) : 28;
            const evalTimeout = Math.max(1200, settleMax + 700);
            try {
              await evalFrame(
                tab.id,
                null,
                st.mainFrameId,
                `__novaBrowser.awaitActionSettle ? __novaBrowser.awaitActionSettle(65, ${settleMax}, ${fastNoChange}, 1000) : __novaBrowser.waitQuiet(80, ${Math.max(500, settleMax)}, 35)`,
                evalTimeout,
              );
            } catch (settleErr) {
              if (!st.dialog && String(settleErr?.message || settleErr).includes('超时')) {
                rendererFrozen = true;
              }
            }
          }
        }
      }
      if (absorbedWaitEntries.length > 0 && absorbedWaitMs > 0) {
        const actualWaitMs = Math.max(0, Date.now() - settleStartedAt);
        let assigned = 0;
        for (let i = 0; i < absorbedWaitEntries.length; i++) {
          const e = absorbedWaitEntries[i];
          const share = i === absorbedWaitEntries.length - 1
            ? Math.max(0, actualWaitMs - assigned)
            : Math.round(actualWaitMs * (e.origMs / absorbedWaitMs));
          assigned += share;
          actions[e.idx] = `waited ${share}ms (absorbed ${e.origMs}ms)`;
        }
      }
    } else if (didHover && st.mainFrameId) {
      // Human-like ~100ms menu-intent settle for delayed CSS/JS cascading hover menus!
      try {
        await evalFrame(
          tab.id,
          null,
          st.mainFrameId,
          '__novaBrowser.awaitActionSettle ? __novaBrowser.awaitActionSettle(100, 420, 95) : __novaBrowser.waitQuiet(100, 420, 95)',
          1200,
        );
      } catch (settleErr) {
        if (!st.dialog && String(settleErr?.message || settleErr).includes('超时')) {
          rendererFrozen = true;
        }
      }
    } else {
      await sleep(12);
    }
  }

  const afterTabs = await inventory();
  const openedTabs = afterTabs.filter(t => !beforeTags.has(t.tag) && t.openerTag === sourceTag);
  let targetTab = tab;
  if (!rendererFrozen && openedTabs.length === 1 && openedTabs[0].controllable && !cancelToken?.isCancelled()) {
    try {
      targetTab = await resolveTag(openedTabs[0].tag);
      await waitForLoad(targetTab.id, 3000, cancelToken);
    } catch {}
  }

  let view = null;
  // When rendererFrozen === true (e.g. window.print() / sync OS modal), skip doView so Nova releases desktop lock in ~1.2s!
  if (!rendererFrozen && args.viewOpts && !cancelToken?.isCancelled()) {
    const uncertain = error || actionReceipts.at(-1)?.inputVerification === 'unconfirmed' || expectResults.some(r => !r?.ok);
    const vOpts = uncertain ? { ...args.viewOpts, forceShot: true } : args.viewOpts;
    view = await doView(targetTab, vOpts, cancelToken).catch(() => null);
  }
  if (pendingDismiss && !error && !rendererFrozen && !st.dialog && openedTabs.length === 0 && targetTab.id === tab.id && view && !view.dialog) {
    const entry = actions[pendingDismiss.actionIdx];
    if (typeof entry === 'string' && entry.includes('(dismissed: false)')) {
      const curViewOv = view.overlay
        ? { open: true, kind: view.overlay.kind, rect: view.overlay.rect }
        : { open: false };
      if (isTargetOverlayClosed(pendingDismiss.initialOv, curViewOv)) {
        actions[pendingDismiss.actionIdx] = DISMISS_RECONCILED_LOG;
        dismissedOutcome = true;
      }
    }
  }
  const recentErrors = recentErrorSummary(st, started);
  const verified = expectResults.length ? expectResults.every(r => r?.ok === true) : null;
  return {
    ok: !error,
    completed,
    error,
    actions,
    ...(actionReceipts.length ? { actionReceipts } : {}),
    openedTabs,
    view,
    actionMs: Date.now() - started,
    dialog: st.dialog,
    fileChooser: st.fileChooser,
    ...(rendererFrozen ? { rendererFrozen: true } : {}),
    ...(dismissedOutcome !== null ? { dismissed: dismissedOutcome } : {}),
    ...(capturedClipboard ? { clipboard: capturedClipboard } : {}),
    ...(verified !== null ? { verified, expectResults } : {}),
    ...(collected !== null ? { collected } : {}),
    ...(recentErrors ? { recentErrors } : {}),
  };
}

// -------------------- DevTools & Always-On Lightweight XHR/Fetch Ring Buffer --------------------
function recordXhrLight(st, method, params, sessionId = null) {
  if (!st) return;
  if (method === 'Network.requestWillBeSent') {
    if (params.type !== 'Fetch' && params.type !== 'XHR') return;
    st.netInFlight.set(params.requestId, {
      startedAt: Date.now(),
      frameId: params.frameId || null,
      sessionId: sessionId || null,
    });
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
    const mime = String(params.response?.mimeType || '').toLowerCase();
    // Persistent SSE streams (text/event-stream) never emit loadingFinished while open — do not count as active loading requests!
    if (mime.includes('text/event-stream') && st.netInFlight.delete(params.requestId)) {
      notifyNet(st);
    }
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { status: params.response?.status, statusText: params.response?.statusText, mimeType: params.response?.mimeType });
  } else if (method === 'Network.loadingFinished') {
    st.netInFlight.delete(params.requestId);
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { finished: true, encodedBytes: params.encodedDataLength });
    notifyNet(st);
  } else if (method === 'Network.loadingFailed') {
    st.netInFlight.delete(params.requestId);
    const req = st.xhrMeta.get(params.requestId);
    if (req) Object.assign(req, { failed: true, errorText: params.errorText });
    notifyNet(st);
  }
}

function recordDevtools(tabId, method, params, sessionId = null) {
  const st = tabState.get(tabId);
  if (st) recordXhrLight(st, method, params, sessionId);
  const log = st?.devtools;
  if (!log) return;
  const nowMs = Date.now();
  const push = entry => { log.console.push({ ...entry, recordedAt: nowMs }); if (log.console.length > DEVTOOLS_LIMIT) log.console.shift(); };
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

function splitUrlBase(rawUrl) {
  const s = String(rawUrl || '');
  const cut = s.search(/[?#]/);
  return cut === -1 ? s : s.slice(0, cut);
}

function isLowSignalNetworkBeacon(entry) {
  if (Number(entry?.status) === 204) return true;
  const type = String(entry?.type || '');
  return type === 'Ping' || type === 'Beacon';
}

function isOptionsPreflight(entry) {
  return String(entry?.method || '').toUpperCase() === 'OPTIONS';
}

function pickNetworkSampleUrls(allNet) {
  const nonBeacon = allNet.filter(e =>
    (e.type === 'Fetch' || e.type === 'XHR') && !isLowSignalNetworkBeacon(e) && !isOptionsPreflight(e),
  );
  const src = nonBeacon.length > 0 ? nonBeacon : allNet.filter(e => e.type === 'Fetch' || e.type === 'XHR');
  return src.slice(-6).map(e => e.url);
}

function filterNetworkDebugEntries(allNet, rawQuery, lvl, limit) {
  const q = rawQuery ? String(rawQuery).trim().toLowerCase() : '';
  const levelOk = e => !lvl || e.level === lvl || (lvl === 'error' && (e.failed || e.status >= 400));
  const matched = allNet.filter(e =>
    levelOk(e) && (!q || [e.text, e.url].some(v => v?.toLowerCase().includes(q))),
  );
  if (!q) {
    return { total: matched.length, items: matched.slice(-limit) };
  }
  if (matched.length === 0) {
    const empty = { total: 0, items: [] };
    if (allNet.length > 0) {
      empty.unfilteredTotal = allNet.length;
      empty.sampleUrls = pickNetworkSampleUrls(allNet);
    }
    return empty;
  }

  // Tier 0: origin+pathname match, non-204/beacon, non-OPTIONS (highest signal)
  // Tier 1: origin+pathname match, 204/beacon, non-OPTIONS (e.g. REST DELETE -> 204)
  // Tier 2: query/hash-only match, non-204/beacon, non-OPTIONS (e.g. /graphql?op=chart -> 200)
  // Tier 3: OPTIONS preflights and query/hash-only 204/beacon telemetry pings (lowest signal)
  const tier0 = [], tier1 = [], tier2 = [], tier3Base = [], tier3Query = [];
  const isBaseHit = e => Boolean(
    (e.text && e.text.toLowerCase().includes(q))
    || (e.url && splitUrlBase(e.url).toLowerCase().includes(q)),
  );
  for (const e of matched) {
    const baseHit = isBaseHit(e);
    const beacon = isLowSignalNetworkBeacon(e);
    const preflight = isOptionsPreflight(e);
    if (baseHit && !beacon && !preflight) tier0.push(e);
    else if (baseHit && !preflight) tier1.push(e);
    else if (!baseHit && !beacon && !preflight) tier2.push(e);
    else if (baseHit) tier3Base.push(e);
    else tier3Query.push(e);
  }

  let primary;
  let items;
  let queryOnlyFallback = false;
  if (tier0.length > 0) {
    primary = tier0;
    items = tier0.slice(-limit);
  } else if (tier1.length > 0 || tier2.length > 0) {
    primary = [...tier1, ...tier2];
    const kept1 = tier1.slice(-limit);
    const rem = Math.max(0, limit - kept1.length);
    items = rem > 0 ? [...kept1, ...tier2.slice(-rem)] : kept1;
    if (tier1.length === 0) queryOnlyFallback = true;
  } else {
    primary = [...tier3Base, ...tier3Query];
    const keptB = tier3Base.slice(-limit);
    const rem = Math.max(0, limit - keptB.length);
    items = rem > 0 ? [...keptB, ...tier3Query.slice(-rem)] : keptB;
    if (tier3Base.length === 0) queryOnlyFallback = true;
  }

  const out = { total: primary.length, items };
  if (primary.length < matched.length) {
    out.rawTotal = matched.length;
    const primarySet = new Set(primary);
    let omittedQueryOnly = 0;
    let omittedBeacons = 0;
    for (const e of matched) {
      if (primarySet.has(e)) continue;
      if (!isBaseHit(e)) omittedQueryOnly++;
      if (isLowSignalNetworkBeacon(e) || isOptionsPreflight(e)) omittedBeacons++;
    }
    if (omittedQueryOnly > 0) out.omittedQueryOnly = omittedQueryOnly;
    if (omittedBeacons > 0) out.omittedBeacons = omittedBeacons;
  }
  if (queryOnlyFallback) {
    out.queryOnlyFallback = true;
    if (tier2.length === 0) {
      const samples = pickNetworkSampleUrls(allNet);
      if (samples.length > 0) out.sampleUrls = samples;
    }
  }
  return out;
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
  const q = args.query ? String(args.query).trim().toLowerCase() : '';
  const lvl = args.level || '';
  const limit = Math.max(1, Math.min(DEVTOOLS_LIMIT, Number(args.limit) || 100));
  const keep = e => (!q || [e.text, e.url].some(v => v?.toLowerCase().includes(q)))
    && (!lvl || e.level === lvl || (lvl === 'error' && (e.failed || e.status >= 400)));
  const pick = list => { const matched = list.filter(keep); return { total: matched.length, items: matched.slice(-limit) }; };
  const res = { tab: args.tabTag, recordingSince: st.devtools.since };
  if (args.kind !== 'network') res.console = pick(st.devtools.console);
  if (args.kind !== 'console') {
    const allNet = [...st.devtools.network.values()];
    res.network = filterNetworkDebugEntries(allNet, args.query, lvl, limit);
  }
  if (args.clear === true) { st.devtools.console = []; st.devtools.network.clear(); st.xhrMeta.clear(); }
  return res;
}

// -------------------- Command Router --------------------
async function executeCommand(op, args = {}, cancelToken = null) {
  if (op === 'status') {
    const [incognitoAllowed, activeTabs] = await Promise.all([
      chrome.extension.isAllowedIncognitoAccess(),
      collectActiveTabs(),
    ]);
    return {
      version: chrome.runtime.getManifest?.().version || '0.2.24',
      incognitoAllowed,
      userAgent: detectUserAgent(),
      activeTabs,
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
    const rawOpenUrl = typeof args.url === 'string' ? args.url.trim() : '';
    const url = (!rawOpenUrl || /^about:blank$/i.test(rawOpenUrl)) ? 'about:blank' : checkUrl(rawOpenUrl);
    const isBg = args.background === true || args.viewOpts?.background === true;
    let tab;
    if (args.incognito === true) {
      if (!await chrome.extension.isAllowedIncognitoAccess()) {
        throw Error('请在 chrome://extensions 中开启 Nova Chrome 的“允许在无痕模式下运行”');
      }
      const win = await chrome.windows.create({ url, incognito: true, ...(args.focus === true && !isBg ? {} : { focused: false }) });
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
      if (normal) tab = await chrome.tabs.create({ url, windowId: normal.id, ...(isBg ? { active: false } : {}) });
      else { const win = await chrome.windows.create({ url, incognito: false, ...(args.focus === true && !isBg ? {} : { focused: false }) }); [tab] = win.tabs || await chrome.tabs.query({ windowId: win.id }); }
    }
    if (!tab) throw Error('未能创建标签页');
    if (!isBg && args.focus === true) {
      await chrome.tabs.update(tab.id, { active: true });
      await chrome.windows.update(tab.windowId, { focused: true });
    }
    let waitLoadMs = 0;
    if (url !== 'about:blank') {
      const wlStart = Date.now();
      await waitForLoad(tab.id, 3500, cancelToken);
      waitLoadMs = Math.max(0, Date.now() - wlStart);
      tab = (await chrome.tabs.get(tab.id).catch(() => null)) || tab;
    }
    let tabs = await inventory();
    if (tab?.id != null && !model.tabs[tab.id]) {
      const tabUrl = tab.url || tab.pendingUrl || url || '';
      const isIncognito = Boolean(tab.incognito || args.incognito === true);
      model.tabs[tab.id] = {
        tag: `C${model.next++}-${model.clientId.replaceAll('-', '').slice(0, 8)}`,
        url: tabUrl,
        ...(isIncognito ? { incognito: true } : {}),
      };
      await save();
      tabs = [
        ...tabs,
        {
          tag: model.tabs[tab.id].tag,
          title: tab.title || '',
          url: tabUrl,
          active: Boolean(tab.active),
          incognito: isIncognito,
          loading: tab.status !== 'complete' || Boolean(tab.pendingUrl),
          controllable: permittedUrl(tabUrl),
          openerTag: null,
        },
      ];
    }
    const tabTag = model.tabs[tab.id]?.tag;
    const openTimings = { waitLoadMs, attachMs: 0, shotMs: 0 };
    const view = args.viewOpts && !cancelToken?.isCancelled()
      ? await doView(tab, { ...args.viewOpts, _fromTabAction: true, _timings: openTimings }, cancelToken).catch(() => null)
      : null;
    return { tabTag, tabs, view, timings: openTimings };
  }
  function withCookieSession(fn) {
    const run = async () => {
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
    };
    const task = cookieSessionQueue.then(run, run);
    cookieSessionQueue = task.catch(() => {});
    return task;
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
      for (let i = 0; i < cookies.length; i += 500) {
        imported += await setCookiesResilient(tabId, cookies.slice(i, i + 500));
      }
      return imported;
    });
    return { count };
  }
  if (op === 'origin_storage_export') {
    const targetOrigin = typeof args.origin === 'string' ? args.origin.trim() : '';
    if (!targetOrigin) return { pairs: [], sessionPairs: [] };
    const tabs = (await chrome.tabs.query({})).filter(t => {
      try { return Boolean(t.url) && new URL(t.url).origin === targetOrigin; } catch { return false; }
    });
    // Prefer active tab of that origin, then most recently accessed.
    tabs.sort((a, b) => (Number(b.active) - Number(a.active)) || ((b.lastAccessed || 0) - (a.lastAccessed || 0)));
    // 1. Prefer content script messaging (zero debugger attach, works even when DevTools is open!).
    for (const tab of tabs) {
      try {
        const reply = await chrome.tabs.sendMessage(tab.id, { type: 'nova-storage-export' });
        if (reply?.ok && (Array.isArray(reply.pairs) || Array.isArray(reply.sessionPairs))) {
          return {
            pairs: Array.isArray(reply.pairs) ? reply.pairs : [],
            sessionPairs: Array.isArray(reply.sessionPairs) ? reply.sessionPairs : [],
          };
        }
      } catch {}
    }
    // 2. Fallback: lightweight debugger eval on an unoccupied tab of that origin.
    const expr = `(() => { const rd = st => { const p = []; let n = 0; try { for (let i = 0; i < st.length && p.length < 200; i++) { const k = st.key(i); const v = k != null ? st.getItem(k) : null; if (typeof k === 'string' && typeof v === 'string' && n + k.length + v.length <= 524288) { n += k.length + v.length; p.push([k, v]); } } } catch {} return p; }; return JSON.stringify({ pairs: rd(localStorage), sessionPairs: rd(sessionStorage) }); })()`;
    for (const tab of tabs) {
      const already = attached.has(tab.id);
      try {
        if (!already) await chrome.debugger.attach({ tabId: tab.id }, '1.3');
        try {
          const res = await cdp(tab.id, 'Runtime.evaluate', { expression: expr, returnByValue: true });
          const parsed = JSON.parse(res?.result?.value || '{}');
          const pairs = Array.isArray(parsed?.pairs) ? parsed.pairs : (Array.isArray(parsed) ? parsed : []);
          const sessionPairs = Array.isArray(parsed?.sessionPairs) ? parsed.sessionPairs : [];
          return { pairs, sessionPairs };
        } finally {
          if (!already) await chrome.debugger.detach({ tabId: tab.id }).catch(() => {});
        }
      } catch {}
    }
    return { pairs: [], sessionPairs: [] };
  }

  const tab = await resolveTag(args.tabTag);
  if (op === 'select_tab') {
    if (args.background !== true && args.viewOpts?.background !== true) {
      await chrome.tabs.update(tab.id, { active: true });
      if (args.focus === true || args.focusWindow === true || args.viewOpts?.focusWindow === true) {
        await chrome.windows.update(tab.windowId, { focused: true });
      }
    }
    const view = args.viewOpts && !cancelToken?.isCancelled()
      ? await doView(tab, { ...args.viewOpts, _fromTabAction: true }, cancelToken).catch(() => null)
      : null;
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
    const st = await attach(tab).catch(() => getState(tab.id));
    st.loading = true; st.contexts.clear(); st.worldReady.clear(); st.allFrames.clear(); st.framesDirty = true;
    await chrome.tabs.update(tab.id, { url: checkUrl(args.url) });
    await waitForLoad(tab.id, 3500, cancelToken);
    const freshTab = (await chrome.tabs.get(tab.id).catch(() => null)) || tab;
    const view = args.viewOpts && !cancelToken?.isCancelled()
      ? await doView(freshTab, { ...args.viewOpts, _fromTabAction: true }, cancelToken).catch(() => null)
      : null;
    return { tabTag: args.tabTag, tabs: await inventory(), view };
  }
  if (op === 'back' || op === 'forward' || op === 'reload') {
    const st = await attach(tab).catch(() => getState(tab.id));
    st.loading = true; st.contexts.clear(); st.worldReady.clear(); st.allFrames.clear(); st.framesDirty = true;
    if (op === 'back') await chrome.tabs.goBack(tab.id);
    else if (op === 'forward') await chrome.tabs.goForward(tab.id);
    else await chrome.tabs.reload(tab.id);
    await waitForLoad(tab.id, 3500, cancelToken);
    const freshTab = (await chrome.tabs.get(tab.id).catch(() => null)) || tab;
    const view = args.viewOpts && !cancelToken?.isCancelled()
      ? await doView(freshTab, { ...args.viewOpts, _fromTabAction: true }, cancelToken).catch(() => null)
      : null;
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
      let found = st.allFrames.get(fid);
      if (!found && fid !== st.mainFrameId) {
        await refreshChildFrames(tab.id).catch(() => null);
        found = st.allFrames.get(fid);
      }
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

const tabQueues = new Map(); // tabTag -> Promise (per-tab command sharding, C-12.1)
let cmdQueue = Promise.resolve(); // global fallback queue for tabless mutations (open/cookies)
const hasOpenSocket = () => [...sockets.values()].some(c => c.open);

function portFromOrigin(origin) {
  const m = /:(\d+)$/.exec(origin);
  return m ? Number(m[1]) : 0;
}

function isKnownHostPortActive(port, now = Date.now()) {
  const lastOpenAt = knownHostPorts.get(port);
  if (typeof lastOpenAt !== 'number') return false;
  if (now - lastOpenAt <= KNOWN_PORT_FAST_RETRY_TTL_MS) return true;
  knownHostPorts.delete(port);
  return false;
}

function shouldFastReconnect(port, now = Date.now()) {
  return !hasOpenSocket() || isKnownHostPortActive(port, now);
}

function stopSecondaryProbeTimer() {
  if (secondaryProbeTimer === null) return;
  clearInterval(secondaryProbeTimer);
  secondaryProbeTimer = null;
  secondaryProbeTick = 0;
}

function probeSecondaryPorts() {
  if (!hasOpenSocket()) {
    stopSecondaryProbeTimer();
    return;
  }
  secondaryProbeTick = (secondaryProbeTick + 1) % 3;
  const fullSweep = secondaryProbeTick === 0;
  let probed = 0;
  for (let port = PORT_MIN; port <= PORT_MAX; port++) {
    const origin = `http://127.0.0.1:${port}`;
    if (sockets.has(origin) || connecting.has(origin) || reconnects.has(origin)) continue;
    void connectPort(port);
    probed++;
    if (!fullSweep && probed >= 2) break;
  }
}

function ensureSecondaryProbeTimer() {
  if (secondaryProbeTimer !== null) return;
  secondaryProbeTimer = setInterval(() => {
    probeSecondaryPorts();
  }, SECONDARY_PROBE_INTERVAL_MS);
}

function maybeDiscoverOnFocus() {
  const now = Date.now();
  if (now - lastFocusDiscoverAt < FOCUS_DISCOVER_THROTTLE_MS) return;
  lastFocusDiscoverAt = now;
  discover();
}

function maybeDiscoverOffline() {
  if (hasOpenSocket()) return;
  const now = Date.now();
  if (now - lastOfflineDiscoverAt < OFFLINE_DISCOVER_THROTTLE_MS) return;
  lastOfflineDiscoverAt = now;
  discover();
}

function clearIdleReconnectTimers() {
  const now = Date.now();
  for (const [origin, timer] of reconnects) {
    const port = portFromOrigin(origin);
    if (!sockets.get(origin)?.open && !isKnownHostPortActive(port, now)) {
      clearTimeout(timer);
      reconnects.delete(origin);
    }
  }
}

function discover() {
  for (let port = PORT_MIN; port <= PORT_MAX; port++) void connectPort(port);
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
  if (typeof Uint8Array.fromBase64 === 'function') {
    return Uint8Array.fromBase64(b64);
  }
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

  if (!hasOpenSocket()) {
    const now = Date.now();
    if (now - lastOfflineKeepaliveAt >= OFFLINE_SW_KEEPALIVE_MS) {
      lastOfflineKeepaliveAt = now;
      void chrome.runtime.getPlatformInfo?.().catch(() => {});
    }
  }

  let alive = false;
  try {
    await ready();
    alive = await probePort(origin);
  } finally {
    connecting.delete(origin);
  }
  if (sockets.has(origin)) return;
  if (!alive) {
    // Keep fast reconnect running when offline OR for previously-opened Nova instance ports (within 10m TTL)
    if (shouldFastReconnect(port)) scheduleReconnect(port, attempt);
    return;
  }

  const hashParam = pageRuntime && pageRuntimeHash ? `&runtimeHash=${encodeURIComponent(pageRuntimeHash)}` : '';
  const ua = detectUserAgent();
  const uaParam = ua ? `&ua=${encodeURIComponent(ua)}` : '';
  const wsUrl = `ws://127.0.0.1:${port}/ws?clientId=${encodeURIComponent(model.clientId)}${hashParam}${uaParam}`;
  let ws;
  try {
    ws = new WebSocket(wsUrl);
  } catch {
    if (shouldFastReconnect(port)) scheduleReconnect(port, attempt);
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
    knownHostPorts.set(port, lastPongAt);
    clearIdleReconnectTimers();
    ensureSecondaryProbeTimer();
    schedulePushActiveTabs(10, true);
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
    if (msg.type === 'discover') {
      const p = Number(msg.port);
      if (Number.isInteger(p) && p >= PORT_MIN && p <= PORT_MAX) void connectPort(p);
      else discover();
      return;
    }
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
      if (msg.version && myVer) {
        if (newer(msg.version, myVer)) {
          const stored = await chrome.storage.local.get('reloadedFor').catch(() => ({}));
          const prev = stored?.reloadedFor;
          const now = Date.now();
          const recentlyReloaded = Boolean(
            prev &&
            typeof prev === 'object' &&
            prev.from === myVer &&
            prev.to === msg.version &&
            typeof prev.at === 'number' &&
            now >= prev.at &&
            now - prev.at < RELOAD_ATTEMPT_TTL_MS,
          );
          if (!recentlyReloaded) {
            await chrome.storage.local.set({
              reloadedFor: { from: myVer, to: msg.version, at: now },
            }).catch(() => {});
            chrome.runtime.reload();
          }
        } else {
          const stored = await chrome.storage.local.get('reloadedFor').catch(() => ({}));
          if (stored?.reloadedFor != null) {
            if (typeof chrome.storage.local.remove === 'function') {
              await chrome.storage.local.remove('reloadedFor').catch(() => {});
            } else {
              await chrome.storage.local.set({ reloadedFor: null }).catch(() => {});
            }
          }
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
      const tabKey = typeof msg.args?.tabTag === 'string' && msg.args.tabTag ? msg.args.tabTag : null;
      if (READONLY_OPS.has(msg.op)) {
        // Read-only queries run immediately without waiting behind slow act/goto
        task = executeCommand(msg.op, msg.args || {}, cancelToken);
      } else if (tabKey) {
        // Per-tabTag sharded queue: slow wait_until/collect_list on C1 never blocks C2!
        const prev = tabQueues.get(tabKey) || Promise.resolve();
        task = prev.then(() => {
          if (cancelToken.isCancelled()) throw Error('操作已取消');
          return executeCommand(msg.op, msg.args || {}, cancelToken);
        });
        const tail = task.catch(() => {});
        tabQueues.set(tabKey, tail);
        tail.then(() => { if (tabQueues.get(tabKey) === tail) tabQueues.delete(tabKey); });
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

  let cleaned = false;
  const cleanup = () => {
    if (cleaned) return;
    cleaned = true;
    clearInterval(pingTimer);
    const wasOpen = conn.open;
    conn.open = false;
    if (wasOpen) knownHostPorts.set(port, Date.now());
    for (const p of pendingOut.values()) p.reject(Error('连接已断开'));
    pendingOut.clear();
    if (sockets.get(origin) === conn) sockets.delete(origin);
    const anyOpen = hasOpenSocket();
    if (!anyOpen) {
      stopSecondaryProbeTimer();
      for (const tabId of [...attached]) void dismissTabCursor(tabId, false);
    }
    if (!anyOpen || isKnownHostPortActive(port)) {
      scheduleReconnect(port, wasOpen ? 0 : attempt);
    }
  };
  ws.onclose = cleanup;
  ws.onerror = () => { try { ws.close(); } catch {} };
}

function scheduleReconnect(port, attempt) {
  const origin = `http://127.0.0.1:${port}`;
  clearTimeout(reconnects.get(origin));
  const fastCap = port === PORT_MIN || isKnownHostPortActive(port);
  const maxDelay = fastCap ? 1500 : (hasOpenSocket() ? 4000 : 6000);
  const delay = Math.min(500 * Math.pow(2, Math.min(attempt, 4)), maxDelay);
  reconnects.set(origin, setTimeout(() => {
    reconnects.delete(origin);
    void connectPort(port, attempt + 1);
  }, delay));
}

// -------------------- Chrome Event Listeners --------------------
chrome.debugger.onEvent.addListener((source, method, params) => {
  const st = tabState.get(source.tabId);
  recordDevtools(source.tabId, method, params, source.sessionId || null);
  if (!st) return;
  if (method === 'Target.attachedToTarget' && params.targetInfo?.type === 'iframe') {
    const sid = params.sessionId;
    st.childFrames.set(params.targetInfo.targetId, { targetInfo: params.targetInfo, sessionId: sid });
    st.framesDirty = true;
    notifyFrame(st);
    // Enable full Page/FileChooser/Runtime/Network/OnNewDocument & recursive autoAttach on child OOPIFs (C-06)!
    void Promise.all([
      cdp(source.tabId, 'Target.setAutoAttach', { autoAttach: true, waitForDebuggerOnStart: false, flatten: true }, sid).catch(() => {}),
      cdp(source.tabId, 'Page.enable', {}, sid).catch(() => {}),
      cdp(source.tabId, 'Page.setInterceptFileChooserDialog', { enabled: true }, sid).catch(() => {}),
      cdp(source.tabId, 'Runtime.enable', {}, sid).catch(() => {}),
      cdp(source.tabId, 'Network.enable', { maxTotalBufferSize: 1024 * 1024, maxResourceBufferSize: 256 * 1024 }, sid).catch(() => {}),
      pageRuntime
        ? cdp(source.tabId, 'Page.addScriptToEvaluateOnNewDocument', { source: pageRuntime, worldName: 'nova' }, sid).catch(() => {})
        : Promise.resolve(),
    ]);
  } else if (method === 'Target.detachedFromTarget') {
    for (const [id, f] of st.childFrames) if (f.sessionId === params.sessionId) st.childFrames.delete(id);
    for (const [fid, f] of st.allFrames) if (f.sessionId === params.sessionId) st.allFrames.delete(fid);
    clearNetInFlightForFrame(st, { sessionId: params.sessionId });
    st.framesDirty = true;
  } else if (method === 'Page.frameAttached') {
    st.framesDirty = true;
    notifyFrame(st);
  } else if (method === 'Page.frameDetached') {
    if (params.frameId) {
      st.allFrames.delete(params.frameId);
      clearNetInFlightForFrame(st, { frameId: params.frameId });
    }
    st.framesDirty = true;
  } else if (method === 'Runtime.executionContextCreated') {
    const ctx = params.context;
    const fid = ctx?.auxData?.frameId;
    if (ctx?.name === 'nova' && fid && typeof ctx.id === 'number') {
      const key = `${source.sessionId || ''}:${fid}`;
      st.contexts.set(key, ctx.id);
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
    notifyFileChooser(st);
  } else if (method === 'Page.frameStartedLoading' && params.frameId === st.mainFrameId) {
    st.loading = true;
    st.navSeq = (st.navSeq || 0) + 1;
    st.fileChooser = null;
  } else if (method === 'Page.frameNavigated') {
    if (!params.frame?.parentId || params.frame?.id === st.mainFrameId) {
      if (params.frame?.id && !params.frame?.parentId) st.mainFrameId = params.frame.id;
      st.navSeq = (st.navSeq || 0) + 1;
      st.contexts.clear();
      st.worldReady.clear();
      st.childFrames.clear();
      st.allFrames.clear();
      st.framesDirty = true;
      st.fileChooser = null;
      st.netInFlight.clear();
      notifyNet(st);
    } else {
      st.framesDirty = true;
      if (params.frame?.id) clearNetInFlightForFrame(st, { frameId: params.frame.id });
      notifyFrame(st);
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
    notifyNet(st);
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
  navigationOpeners.delete(tabId);
  navigationOpeners.set(tabId, sourceTabId);
  if (navigationOpeners.size > 256) navigationOpeners.delete(navigationOpeners.keys().next().value);
  tabMutationSeq++;
});
chrome.tabs.onCreated?.addListener(() => {
  tabMutationSeq++;
  maybeDiscoverOffline();
});
chrome.tabs.onRemoved.addListener(id => {
  tabMutationSeq++;
  navigationOpeners.delete(id);
  forget(id);
  schedulePushActiveTabs(35);
  void ready().then(async () => { delete model.tabs[id]; await save(); });
});
chrome.tabs.onReplaced.addListener((added, removed) => {
  tabMutationSeq++;
  schedulePushActiveTabs(35);
  void ready().then(async () => {
    const opener = navigationOpeners.get(removed);
    if (opener !== undefined) { navigationOpeners.set(added, opener); navigationOpeners.delete(removed); }
    if (model.tabs[removed]) { model.tabs[added] = model.tabs[removed]; delete model.tabs[removed]; await save(); }
    forget(removed);
  });
});
chrome.tabs.onUpdated.addListener((id, change, tab) => {
  const tracked = model?.tabs?.[id];
  if (tracked) {
    let changed = false;
    if (tab && typeof tab.incognito === 'boolean' && Boolean(tracked.incognito) !== tab.incognito) {
      if (tab.incognito) tracked.incognito = true;
      else delete tracked.incognito;
      changed = true;
    }
    if (change.url !== undefined && tracked.url !== change.url) {
      tracked.url = change.url;
      changed = true;
    }
    if (changed) void save().catch(() => {});
  }
  if (change.status === 'complete') {
    notifyLoad(id);
    maybeDiscoverOffline();
  }
  if (change.url !== undefined || change.title !== undefined || change.status === 'complete') {
    if (!tab || tab.active !== false) schedulePushActiveTabs(35);
  }
});
chrome.tabs.onActivated?.addListener(() => {
  schedulePushActiveTabs(25);
  maybeDiscoverOffline();
});
chrome.windows?.onFocusChanged?.addListener(() => {
  schedulePushActiveTabs(35);
  maybeDiscoverOnFocus();
});

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id) return;
  const task = async () => {
    await ready();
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
chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === 'nova-reconnect') discover(); });
chrome.runtime.onInstalled.addListener(() => { ensureReconnectAlarm(); discover(); });
chrome.runtime.onStartup.addListener(() => {
  browserStartedUp = true;
  loading = Promise.resolve(loading).then(async () => {
    if (restoredFromLocalWithoutSession && model) {
      restoredFromLocalWithoutSession = false;
      const snapshotTabs = { ...model.tabs };
      const liveTabs = await chrome.tabs.query({}).catch(() => []);
      model.tabs = matchTabsAfterBrowserStartup(snapshotTabs, liveTabs);
      model.next = Math.max(model.next, nextTagFloor(model.tabs));
      await save().catch(() => {});
    }
    return model;
  });
  ensureReconnectAlarm();
  discover();
});
ensureReconnectAlarm();
discover();
