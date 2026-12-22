import { createEffect, createMemo, createRoot, createSignal, untrack } from "solid-js";
import { api } from "./ipc";
import { starlinkStatus } from "./starlink/bridge";
import { isTauriRuntime, isWebStarlinkMode } from "./starlink/env";
import { confirm, message } from "@tauri-apps/plugin-dialog";
import { editHostTab, hostTabSession, hostWindowTarget, hostWindowTabs, savedCli, listenForTabEdits, publishWindowTabs,
  requestHostTabClose, requestHostTabOpen, type WindowTab } from "./starlink/windowTabs";
import { holdPromptQueue, queuedPrompts } from "./promptQueue";
import {
  closeThread,
  isPendingThreadId,
  lastUsed,
  openNewSession,
  openThread,
  prestartTerminalThread,
  refreshThreads,
  registerCreatedThreadPaneBridge,
  restoreSettled,
  setState,
  setView,
  showToast,
  state,
  syncVisiblePaneThreads,
  threadsLoaded,
} from "./store";
import {
  canAddPaneColumn,
  createInitialPaneState,
  closeColumnMergePure,
  equalizeColumnsPure,
  moveTabsBatchPure,
  moveTabToColumnPure,
  normalizeColumnSizes,
  PANE_COLUMNS_STORAGE_KEY,
  paneHostWidth,
  readPersistedPaneColumns,
  resizeColumnPairPure,
  splitColumnPure,
  type PaneColumn,
  type PaneColumnsState,
} from "./paneLayoutStore";
import { holdTerminalPromptQueue, terminalQueuedPrompts } from "./terminalPromptQueue";
import {
  dispatchRemoteTerminalCancel,
  getTerminalGroup, retryMirroredTerminal, terminalApi,
  sendTerminalCancel,
} from "./terminalSessions";
import { chainGroupAnchor, latestFireStage } from "./threadDisplay";
import { drawChapter } from "./fateSession";
import { inheritSessionDelegateDraft } from "./orchestrator";
import { isFateTheme } from "./themes";
import type { ThreadMeta } from "./types";
import { isScratch, scratchParent } from "./utils";

const OPEN_TABS_KEY = "fd:sessionTabs";
const PINNED_TABS_KEY = "fd:pinnedSessionTabs";
const CLOSED_TABS_KEY = "fd:closedSessionTabs";
const COLLAPSED_GROUPS_KEY = "fd:sessionTabGroups";
const GROUP_ORDER_KEY = "fd:sessionTabGroupOrder";
const FAVORITE_PROJECTS_KEY = "fd:favoriteProjects";
const ACTIVE_TAB_KEY = "fd:activeSessionTab";
const MAX_CLOSED_HISTORY = 20;
const EMPTY_STRINGS: string[] = [];

function arraysEqual(a: readonly string[] | undefined, b: readonly string[]): boolean {
  if (!a || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

export interface OpenTabGroup {
  key: string;
  name: string;
  color: string;
  collapsed: boolean;
  tabs: ThreadMeta[];
}

export type RailPanelId = "projects" | "sessions" | "activity";
export type AllSessionsTab = "all" | "starred" | "open" | "running" | "unread" | "closed";

export interface ThreadCliLiveInfo {
  phase: string | null;
  subagents: number;
  hasSwarm: boolean;
  coordinatorBusy: boolean;
  waitingAsk: boolean;
  error: boolean;
  worldlineCount?: number;
  modelLabel?: string | null;
}

export interface CurrentSessionActions {
  threadId: string;
  kind: "chat" | "terminal";
  modelLabel?: string;
  cliLabel?: string;
  tokensLabel?: string;
  worldlineCount?: number;
  worldlineOpen?: boolean;
  canWorldline?: boolean;
  toggleWorldline?: () => void;
  canResumeCli?: boolean;
  resumeCliSession?: () => void;
  stopTask?: () => void;
  canFork?: boolean;
  forkSession?: () => void;
  exportSession?: () => void;
  exportBusy?: boolean;
  canShare?: boolean;
  openShare?: () => void;
  workspaceOpen?: boolean;
  toggleWorkspace?: () => void;
  canToggleWorkspace?: boolean;
  canRecall?: boolean;
  recallSession?: () => void;
  recalling?: boolean;
  startRename?: () => void;
  toggleStar?: () => void;
}

function readStringList(key: string): string[] {
  if (key !== FAVORITE_PROJECTS_KEY && untrack(hostWindowTabs)) return [];
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? "[]");
    if (!Array.isArray(value)) return [];
    const seen = new Set<string>();
    const out: string[] = [];
    for (const item of value) {
      if (typeof item === "string" && item && !seen.has(item)) {
        seen.add(item);
        out.push(item);
      }
    }
    return out;
  } catch {
    return [];
  }
}

const pendingStorageWrites = new Map<string, string>();
let storageFlushScheduled = false;

function flushPendingStorageWrites(): void {
  storageFlushScheduled = false;
  if (pendingStorageWrites.size === 0) return;
  const entries = [...pendingStorageWrites.entries()];
  pendingStorageWrites.clear();
  for (const [key, serialized] of entries) {
    try {
      if (serialized === "") localStorage.removeItem(key);
      else localStorage.setItem(key, serialized);
    } catch {
      // storage is optional
    }
  }
}

function scheduleStorageWrite(key: string, serialized: string): void {
  if (key !== FAVORITE_PROJECTS_KEY && untrack(hostWindowTabs)) return;
  pendingStorageWrites.set(key, serialized);
  if (!storageFlushScheduled) {
    storageFlushScheduled = true;
    queueMicrotask(flushPendingStorageWrites);
  }
}

if (typeof window !== "undefined") {
  window.addEventListener("beforeunload", flushPendingStorageWrites);
  window.addEventListener("pagehide", flushPendingStorageWrites);
}

function writeStringList(key: string, items: readonly string[]) {
  scheduleStorageWrite(key, JSON.stringify(items));
}

export function normalizeProjectPath(path: string): string {
  const cleaned = path
    .trim()
    .replace(/^\\\\\?\\UNC\\/i, "\\\\")
    .replace(/^\\\\\?\\/, "");
  if (!cleaned) return "";
  if (isScratch(cleaned)) return scratchParent(cleaned);
  // 保留根目录（如 C:\ 或 /），去掉其它路径末尾多余分隔符。
  if (/^[A-Za-z]:[\\/]+$/.test(cleaned)) return `${cleaned.slice(0, 2)}\\`;
  if (/^[\\/]+$/.test(cleaned)) return cleaned[0];
  return cleaned.replace(/[\\/]+$/, "");
}

export function projectShortName(path: string): string {
  if (!path || path === "__scratch__") return "临时";
  if (isScratch(path)) return "临时";
  const normalized = normalizeProjectPath(path);
  const parts = normalized.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) || normalized || "未命名";
}

// Chrome 风格分组色板（深/浅色模式自动适配对比度，定义在 app.css 的 --tab-group-c0..c7 与 --tab-group-slate）
const TAB_GROUP_COLOR_COUNT = 8;

export function projectColor(key: string): string {
  if (!key || isScratch(key) || key === "__scratch__") return "var(--tab-group-slate)";
  let hash = 0;
  for (let i = 0; i < key.length; i += 1) {
    hash = (hash * 31 + key.charCodeAt(i)) | 0;
  }
  const idx = Math.abs(hash) % TAB_GROUP_COLOR_COUNT;
  return `var(--tab-group-c${idx})`;
}

export function isVisibleSessionThread(thread: ThreadMeta): boolean {
  return !thread.experienceThread && !thread.employeeThread;
}

/** 单次 O(N) 预计算整棵会话树索引，避免热路径重复 O(N²) 扫描与 Map 分配。 */
const threadGraph = createRoot(() =>
  createMemo(() => {
    const visible: ThreadMeta[] = [];
    const byId = new Map<string, ThreadMeta>();
    const children = new Map<string, ThreadMeta[]>();
    for (const t of state.threads) {
      if (!isVisibleSessionThread(t)) continue;
      visible.push(t);
      byId.set(t.id, t);
    }
    for (const t of visible) {
      if (!t.parentThreadId || !byId.has(t.parentThreadId)) continue;
      const list = children.get(t.parentThreadId);
      if (list) list.push(t);
      else children.set(t.parentThreadId, [t]);
    }
    const rootIdById = new Map<string, string>();
    for (const t of visible) {
      let cur = t;
      const seen = new Set<string>([cur.id]);
      while (cur.parentThreadId) {
        const parent = byId.get(cur.parentThreadId);
        if (!parent || seen.has(parent.id)) break;
        cur = parent;
        seen.add(cur.id);
      }
      rootIdById.set(t.id, cur.id);
    }
    const projectKeyByRootId = new Map<string, string>();
    for (const t of visible) {
      const rootId = rootIdById.get(t.id)!;
      if (projectKeyByRootId.has(rootId)) continue;
      const anchor = byId.get(rootId) ?? t;
      const raw = anchor.worktree?.path
        ? anchor.worktree.repo
        : isScratch(anchor.cwd)
          ? scratchParent(anchor.cwd)
          : anchor.cwd;
      projectKeyByRootId.set(rootId, normalizeProjectPath(raw) || "__scratch__");
    }
    const chainCache = new Map<string, ThreadMeta[]>();
    return { visible, byId, children, rootIdById, projectKeyByRootId, chainCache };
  }),
);

export function visibleThreadsList(threads: readonly ThreadMeta[] = state.threads): ThreadMeta[] {
  if (threads === state.threads) return threadGraph().visible;
  return threads.filter(isVisibleSessionThread);
}

/** 任意会话（含 stage / 子 Agent）所属的顶层任务链根会话。 */
export function rootThreadOf(
  threads: readonly ThreadMeta[],
  threadId: string | null | undefined,
): ThreadMeta | undefined {
  if (!threadId) return undefined;
  const g = threadGraph();
  if (threads === state.threads || threads === g.visible) {
    const rootId = g.rootIdById.get(threadId);
    return rootId ? g.byId.get(rootId) : undefined;
  }
  const target = threads.find((t) => t.id === threadId);
  if (!target) return undefined;
  return chainGroupAnchor(threads, target);
}

/** 获取某个根会话所在整条任务链的全部节点（按创建时间升序）。复用索引与缓存实现 O(1) 热路径查询。 */
export function chainMembersOf(
  threads: readonly ThreadMeta[],
  rootId: string,
): ThreadMeta[] {
  const g = threadGraph();
  if (threads === state.threads || threads === g.visible) {
    const cached = g.chainCache.get(rootId);
    if (cached) return cached;
    const root = g.byId.get(rootId);
    if (!root) return [];
    const chain: ThreadMeta[] = [root];
    const seen = new Set<string>([root.id]);
    for (let i = 0; i < chain.length; i += 1) {
      for (const child of g.children.get(chain[i].id) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        chain.push(child);
      }
    }
    if (chain.length > 1) chain.sort((a, b) => a.createdAt - b.createdAt);
    g.chainCache.set(rootId, chain);
    return chain;
  }
  const byId = new Map(threads.map((t) => [t.id, t]));
  const children = new Map<string, ThreadMeta[]>();
  for (const t of threads) {
    if (!t.parentThreadId) continue;
    const list = children.get(t.parentThreadId) ?? [];
    list.push(t);
    children.set(t.parentThreadId, list);
  }
  const root = byId.get(rootId);
  if (!root) return [];
  const chain: ThreadMeta[] = [root];
  const seen = new Set<string>([root.id]);
  for (let i = 0; i < chain.length; i += 1) {
    for (const child of children.get(chain[i].id) ?? []) {
      if (seen.has(child.id)) continue;
      seen.add(child.id);
      chain.push(child);
    }
  }
  return chain.sort((a, b) => a.createdAt - b.createdAt);
}

export function projectKeyForThread(
  threads: readonly ThreadMeta[],
  thread: ThreadMeta,
): string {
  const g = threadGraph();
  if (threads === state.threads || threads === g.visible) {
    const rootId = g.rootIdById.get(thread.id);
    if (rootId) {
      const hit = g.projectKeyByRootId.get(rootId);
      if (hit) return hit;
    }
  }
  const anchor = chainGroupAnchor(threads, thread);
  const raw = anchor.worktree?.path
    ? anchor.worktree.repo
    : isScratch(anchor.cwd)
      ? scratchParent(anchor.cwd)
      : anchor.cwd;
  return normalizeProjectPath(raw) || "__scratch__";
}

// ===== Signals =====
const initialLegacyTabs = readStringList(OPEN_TABS_KEY);
const initialLegacyActive = (() => {
  if (untrack(hostWindowTabs)) return null;
  try {
    return localStorage.getItem(ACTIVE_TAB_KEY) || null;
  } catch {
    return null;
  }
})();
const [localPanes, setLocalPanes] = createSignal<PaneColumnsState>(
  untrack(hostWindowTabs) ? createInitialPaneState() : readPersistedPaneColumns(initialLegacyTabs, initialLegacyActive),
);

// Project the Host's actual root tabs onto one stable reading pane. A phone
// may inspect history or another stage without adding it to the Host's list.
const remoteTabs = createRoot(() => createMemo(() => {
  const source = hostWindowTabs();
  if (!source) return null;
  const { rootIdById } = threadGraph();
  return new Map(source.tabs.filter(t => rootIdById.get(t.rootId) === t.rootId &&
    rootIdById.get(t.threadId) === t.rootId).map(t => [t.rootId, t]));
}));

export const hostTabThread = (rootId: string) => remoteTabs()?.get(rootId)?.threadId;

const paneState = createRoot(() => createMemo<PaneColumnsState>(() => {
  const tabs = remoteTabs();
  if (!tabs) return localPanes();
  const current = state.currentId;
  return { focusedColumnId: "col-1", columns: [{
    id: "col-1", size: 1, tabIds: [...tabs.keys()],
    activeThreadId: current, activeTabId: resolveRootId(current),
  }] };
}));
const setPaneState = (next: PaneColumnsState | ((prev: PaneColumnsState) => PaneColumnsState)) => {
  if (!untrack(hostWindowTabs)) setLocalPanes(next);
};

export const paneColumns = createRoot(() => createMemo(() => paneState().columns));
export const focusedColumnId = createRoot(() => createMemo(() => paneState().focusedColumnId));
export const focusedColumn = createRoot(() =>
  createMemo(() => {
    const ps = paneState();
    return ps.columns.find((c) => c.id === ps.focusedColumnId) ?? ps.columns[0];
  }),
);

export function columnById(columnId?: string | null): PaneColumn | undefined {
  const cols = paneColumns();
  if (!columnId) return focusedColumn();
  return cols.find((c) => c.id === columnId);
}

export function columnIndexById(columnId?: string | null): number {
  const cols = paneColumns();
  if (!columnId) return cols.findIndex((c) => c.id === focusedColumnId());
  return cols.findIndex((c) => c.id === columnId);
}

export function columnOfTab(rootId: string | null | undefined): PaneColumn | undefined {
  if (!rootId) return undefined;
  return paneColumns().find((c) => c.tabIds.includes(rootId));
}

export function columnActiveTabRootId(columnId?: string | null): string | null {
  const col = columnById(columnId);
  if (!col) return null;
  return col.activeTabId ?? resolveRootId(col.activeThreadId);
}

export function columnActiveThreadId(columnId?: string | null): string | null {
  const col = columnById(columnId);
  return col?.activeThreadId ?? null;
}

export function canAddNewColumn(): boolean {
  return !hostWindowTabs() && canAddPaneColumn(paneColumns().length, paneHostWidth());
}

export function canSplitTabToNewColumn(rootId: string): { allowed: boolean; reason?: string } {
  if (hostWindowTabs()) return { allowed: false, reason: "请在目标电脑上调整分屏" };
  const cols = paneColumns();
  if (!canAddPaneColumn(cols.length, paneHostWidth())) {
    return { allowed: false, reason: "窗口宽度不足，无法继续新增分屏" };
  }
  const srcCol = cols.find((c) => c.tabIds.includes(rootId));
  if (!srcCol || srcCol.tabIds.length <= 1) {
    return {
      allowed: false,
      reason: cols.length <= 1 ? "当前仅有一个会话，无法分屏" : "当前分屏仅剩此标签，无需再新开分屏",
    };
  }
  return { allowed: true };
}

/** 扁平化全部分屏列中已打开的根标签 ID 列表（兼容旧调用方）。 */
const openTabIds = createRoot(() =>
  createMemo<string[]>((prev) => {
    const out: string[] = [];
    const seen = new Set<string>();
    for (const col of paneColumns()) {
      for (const id of col.tabIds) {
        if (!seen.has(id)) {
          seen.add(id);
          out.push(id);
        }
      }
    }
    return prev && arraysEqual(prev, out) ? prev : out;
  }),
);

function setColumnTabs(columnId: string, updater: (prev: string[]) => string[]): void {
  setPaneState((ps) => {
    let changed = false;
    const cols = ps.columns.map((col) => {
      if (col.id !== columnId) return col;
      const nextIds = updater(col.tabIds);
      if (arraysEqual(col.tabIds, nextIds)) return col;
      changed = true;
      return { ...col, tabIds: nextIds };
    });
    return changed ? { ...ps, columns: cols } : ps;
  });
}

const [pinnedTabIds, setPinnedTabIds] = createSignal<string[]>(readStringList(PINNED_TABS_KEY));
const [closedTabIds, setClosedTabIds] = createSignal<string[]>(readStringList(CLOSED_TABS_KEY));
const [collapsedTabGroups, setCollapsedTabGroups] = createSignal<string[]>(
  readStringList(COLLAPSED_GROUPS_KEY).map((k) => (k === "__scratch__" ? k : normalizeProjectPath(k))).filter(Boolean),
);
const [tabGroupOrder, setTabGroupOrder] = createSignal<string[]>(
  readStringList(GROUP_ORDER_KEY).map((k) => (k === "__scratch__" ? k : normalizeProjectPath(k))).filter(Boolean),
);
const [favoriteProjects, setFavoriteProjects] = createSignal<string[]>(
  readStringList(FAVORITE_PROJECTS_KEY).map(normalizeProjectPath).filter(Boolean),
);
const [activeRailPanel, setActiveRailPanel] = createSignal<RailPanelId | null>(null);
const [sessionPanelProjectFilter, setSessionPanelProjectFilter] = createSignal<string | null>(null);
const [allSessionsOpen, setAllSessionsOpen] = createSignal(false);
const [allSessionsInitialTab, setAllSessionsInitialTab] = createSignal<AllSessionsTab>("all");
const [allSessionsProjectFilter, setAllSessionsProjectFilter] = createSignal<string | null>(null);
const [allSessionsFocusAt, setAllSessionsFocusAt] = createSignal(0);
// 记录每个运行中会话的启动时间戳（纯派生 memo，避免 effect 写入触发二次 flush 撕裂）。
const threadRunningSince = createRoot(() =>
  createMemo<Record<string, number>>((prev) => {
    const runningIds = state.threads
      .filter((t) => !!state.running[t.id] || t.running)
      .map((t) => t.id);
    const base = prev ?? {};
    const stillRunning = new Set<string>(runningIds);
    let changed = false;
    for (const id of runningIds) {
      if (!(id in base)) {
        changed = true;
        break;
      }
    }
    if (!changed) {
      for (const id of Object.keys(base)) {
        if (!stillRunning.has(id)) {
          changed = true;
          break;
        }
      }
    }
    if (!changed) return base;
    const now = Date.now();
    const next: Record<string, number> = {};
    for (const id of runningIds) {
      next[id] = base[id] ?? now;
    }
    return next;
  }),
);
const [threadCliLiveMap, setThreadCliLiveMap] = createSignal<Record<string, ThreadCliLiveInfo>>({});
const [threadErrorsMap, setThreadErrorsMap] = createSignal<Record<string, string>>({});
const [currentSessionBridge, setCurrentSessionBridge] = createSignal<CurrentSessionActions | null>(null);

export {
  openTabIds,
  pinnedTabIds,
  closedTabIds,
  collapsedTabGroups,
  tabGroupOrder,
  favoriteProjects,
  activeRailPanel,
  sessionPanelProjectFilter,
  setSessionPanelProjectFilter,
  allSessionsOpen,
  allSessionsInitialTab,
  allSessionsProjectFilter,
  setAllSessionsProjectFilter,
  allSessionsFocusAt,
  threadRunningSince,
  threadCliLiveMap,
  threadErrorsMap,
  currentSessionBridge,
};

export function registerCurrentSessionActions(actions: CurrentSessionActions | null): void {
  setCurrentSessionBridge(() => actions);
}

export function unregisterCurrentSessionActions(threadId: string): void {
  setCurrentSessionBridge((prev) => (prev?.threadId === threadId ? null : prev));
}

export function reportThreadCliLive(threadId: string, info: ThreadCliLiveInfo | null): void {
  if (!threadId) return;
  setThreadCliLiveMap((prev) => {
    if (!info) {
      if (!(threadId in prev)) return prev;
      const next = { ...prev };
      delete next[threadId];
      return next;
    }
    const existing = prev[threadId];
    if (
      existing &&
      existing.phase === info.phase &&
      existing.subagents === info.subagents &&
      existing.hasSwarm === info.hasSwarm &&
      existing.coordinatorBusy === info.coordinatorBusy &&
      existing.waitingAsk === info.waitingAsk &&
      existing.error === info.error &&
      existing.worldlineCount === info.worldlineCount &&
      existing.modelLabel === info.modelLabel
    ) {
      return prev;
    }
    return { ...prev, [threadId]: info };
  });
}

export function reportThreadError(threadId: string, error: string | null): void {
  if (!threadId) return;
  setThreadErrorsMap((prev) => {
    if (!error) {
      if (!(threadId in prev)) return prev;
      const next = { ...prev };
      delete next[threadId];
      return next;
    }
    if (prev[threadId] === error) return prev;
    return { ...prev, [threadId]: error };
  });
}

const pinnedTabSet = createRoot(() => createMemo(() => {
  const source = hostWindowTabs();
  return new Set(source ? source.tabs.filter(t => t.pinned).map(t => t.rootId) : pinnedTabIds());
}));
const collapsedGroupSet = createRoot(() => createMemo(() => new Set(collapsedTabGroups())));

/** 计算单个分屏列的 Chrome 标签分组布局（固定区 + 项目分组 + 视觉顺序）。 */
function computeTabLayoutForIds(rawIds: readonly string[]) {
  const { byId, rootIdById, projectKeyByRootId } = threadGraph();
  const pSet = pinnedTabSet();
  const seen = new Set<string>();
  const pinnedIds: string[] = [];
  const pinnedTabs: ThreadMeta[] = [];
  const groupedIdsMap = new Map<string, string[]>();
  const groupedTabsMap = new Map<string, ThreadMeta[]>();

  for (const rawId of rawIds) {
    const id = rootIdById.get(rawId);
    if (!id || seen.has(id)) continue;
    const thread = byId.get(id);
    if (!thread) continue;
    seen.add(id);
    if (pSet.has(id)) {
      pinnedIds.push(id);
      pinnedTabs.push(thread);
      continue;
    }
    const pKey = projectKeyByRootId.get(id) ?? "__scratch__";
    const idBucket = groupedIdsMap.get(pKey);
    if (idBucket) {
      idBucket.push(id);
      groupedTabsMap.get(pKey)!.push(thread);
    } else {
      groupedIdsMap.set(pKey, [id]);
      groupedTabsMap.set(pKey, [thread]);
    }
  }

  const groupKeys: string[] = [];
  const keySeen = new Set<string>();
  for (const key of tabGroupOrder()) {
    if (groupedIdsMap.has(key) && !keySeen.has(key)) {
      keySeen.add(key);
      groupKeys.push(key);
    }
  }
  for (const key of groupedIdsMap.keys()) {
    if (!keySeen.has(key)) {
      keySeen.add(key);
      groupKeys.push(key);
    }
  }

  const orderedIds = [...pinnedIds];
  for (const key of groupKeys) {
    for (const id of groupedIdsMap.get(key)!) orderedIds.push(id);
  }

  return {
    pinnedIds,
    pinnedTabs,
    groupKeys,
    groupedIdsMap,
    groupedTabsMap,
    orderedIds,
    openSet: new Set(orderedIds),
  };
}

const allColumnsOpenSet = createRoot(() =>
  createMemo(() => {
    const { rootIdById } = threadGraph();
    const set = new Set<string>();
    for (const id of openTabIds()) {
      const root = rootIdById.get(id);
      if (root) set.add(root);
    }
    if (state.currentId && !hostWindowTabs()) {
      const root = rootIdById.get(state.currentId);
      if (root) set.add(root);
    }
    return set;
  }),
);

export const ALL_COLUMNS_SCOPE = "__all__";

/** 派生当前所有列的分组布局映射表（仅在列结构/分组变化时重算），另附跨列汇总视图供全屏首页/工具视图顶栏使用。 */
const columnLayoutsMap = createRoot(() =>
  createMemo(() => {
    const map = new Map<string, ReturnType<typeof computeTabLayoutForIds>>();
    const allIds: string[] = [];
    const allSeen = new Set<string>();
    for (const col of paneColumns()) {
      const ids = [...col.tabIds];
      if (col.activeThreadId && !hostWindowTabs() && !isPendingThreadId(col.activeThreadId)) {
        const root = resolveRootId(col.activeThreadId);
        if (root && !ids.includes(root)) ids.push(root);
      }
      map.set(col.id, computeTabLayoutForIds(ids));
      for (const id of ids) {
        if (!allSeen.has(id)) {
          allSeen.add(id);
          allIds.push(id);
        }
      }
    }
    map.set(ALL_COLUMNS_SCOPE, computeTabLayoutForIds(allIds));
    return map;
  }),
);

const emptyLayout = {
  pinnedIds: EMPTY_STRINGS,
  pinnedTabs: [] as ThreadMeta[],
  groupKeys: EMPTY_STRINGS,
  groupedIdsMap: new Map<string, string[]>(),
  groupedTabsMap: new Map<string, ThreadMeta[]>(),
  orderedIds: EMPTY_STRINGS,
  openSet: new Set<string>(),
};

export function columnTabLayout(columnId?: string | null) {
  const targetId = columnId ?? focusedColumnId();
  return columnLayoutsMap().get(targetId) ?? emptyLayout;
}

export function openTabGroupKeys(columnId?: string | null): string[] {
  return columnTabLayout(columnId).groupKeys;
}

export function pinnedOpenTabIds(columnId?: string | null): string[] {
  return columnTabLayout(columnId).pinnedIds;
}

export function tabIdsInGroup(groupKey: string, columnId?: string | null): string[] {
  return columnTabLayout(columnId).groupedIdsMap.get(groupKey) ?? EMPTY_STRINGS;
}

export function orderedOpenTabIds(columnId?: string | null): string[] {
  return columnTabLayout(columnId).orderedIds;
}

export function pinnedOpenTabs(columnId?: string | null): ThreadMeta[] {
  return columnTabLayout(columnId).pinnedTabs;
}

export function openTabGroups(columnId?: string | null): OpenTabGroup[] {
  const layout = columnTabLayout(columnId);
  const cSet = collapsedGroupSet();
  return layout.groupKeys.map((key) => ({
    key,
    name: projectShortName(key),
    color: projectColor(key),
    collapsed: cSet.has(key),
    tabs: layout.groupedTabsMap.get(key)!,
  }));
}

export function isTabGroupCollapsed(projectKey: string): boolean {
  return collapsedGroupSet().has(projectKey);
}

export function toggleTabGroupCollapsed(projectKey: string): void {
  setCollapsedTabGroups((prev) =>
    prev.includes(projectKey) ? prev.filter((k) => k !== projectKey) : [...prev, projectKey],
  );
}

export function expandTabGroup(projectKey: string): void {
  setCollapsedTabGroups((prev) =>
    prev.includes(projectKey) ? prev.filter((k) => k !== projectKey) : prev,
  );
}

/** 拖拽分组标题胶囊调整整个项目分组在标签栏中的顺序（Chrome Tab Group 拖拽体验）。 */
export function reorderTabGroups(
  dragKey: string,
  targetKey: string,
  placeAfter = false,
  columnId?: string | null,
): void {
  if (dragKey === targetKey) return;
  const currentKeys = openTabGroups(columnId).map((g) => g.key);
  if (!currentKeys.includes(dragKey) || !currentKeys.includes(targetKey)) return;
  const without = currentKeys.filter((k) => k !== dragKey);
  const targetIdx = without.indexOf(targetKey);
  if (targetIdx === -1) return;
  without.splice(placeAfter ? targetIdx + 1 : targetIdx, 0, dragKey);
  setTabGroupOrder((prev) => {
    const rest = prev.filter((k) => !without.includes(k));
    return [...without, ...rest];
  });
}

/** 同步全局 store.currentId 与当前焦点列一致（焦点切换/分屏变动后统一落定）。 */
async function syncFocusedColumnToStore(targetCol: PaneColumn): Promise<void> {
  if (targetCol.activeThreadId) {
    if (isPendingThreadId(targetCol.activeThreadId)) return;
    if (state.currentId !== targetCol.activeThreadId) {
      await openThread(targetCol.activeThreadId);
    }
  } else if (state.currentId !== null) {
    closeThread();
    setView("home");
  }
}

let pendingNewSessionColumnId: string | null = null;
const pendingThreadColumns = new Map<string, string>();
let syncedCurrentId: string | null | undefined = undefined;

function projectKeyForCreatedMeta(meta: ThreadMeta, rootId: string): string {
  const g = untrack(threadGraph);
  const anchor = (rootId !== meta.id ? g.byId.get(rootId) : undefined) ?? meta;
  const raw = anchor.worktree?.path
    ? anchor.worktree.repo
    : isScratch(anchor.cwd)
      ? scratchParent(anchor.cwd)
      : anchor.cwd;
  return normalizeProjectPath(raw) || "__scratch__";
}

function resolveValidColumnId(
  ps: PaneColumnsState,
  ...candidates: Array<string | null | undefined>
): string | null {
  for (const candidate of candidates) {
    if (candidate && ps.columns.some((c) => c.id === candidate)) {
      return candidate;
    }
  }
  return ps.columns[0]?.id ?? null;
}

/** 聚焦指定分屏列，并同步全窗唯一右侧侧边栏与全局焦点会话。 */
export async function focusColumn(columnId: string): Promise<void> {
  pendingNewSessionColumnId = null;
  const ps = paneState();
  const target = ps.columns.find((c) => c.id === columnId);
  if (!target) return;
  if (ps.focusedColumnId !== columnId) {
    setPaneState({ ...ps, focusedColumnId: columnId });
  }
  await syncFocusedColumnToStore(target);
}

/** 打开全屏新会话页（记录发起列作为新建完成后的归属列，不清空各分屏已打开会话）。 */
export function openNewSessionInColumn(columnId?: string | null, quote = ""): void {
  const ps = untrack(paneState);
  const targetId = resolveValidColumnId(ps, columnId, ps.focusedColumnId);
  const targetCol = targetId ? ps.columns.find((c) => c.id === targetId) : undefined;
  const sourceThreadId =
    targetCol?.activeThreadId && !isPendingThreadId(targetCol.activeThreadId)
      ? targetCol.activeThreadId
      : (targetCol?.activeTabId ?? state.currentId);
  pendingNewSessionColumnId = targetId;
  if (targetId && ps.focusedColumnId !== targetId) {
    setPaneState({ ...ps, focusedColumnId: targetId });
  }
  openNewSession(quote, sourceThreadId);
}

/** 新建左右分屏列（可选把指定标签移入新列，或直接在新列打开指定会话/首页）。 */
export async function splitColumn(options?: {
  anchorColumnId?: string;
  side?: "left" | "right";
  moveTabId?: string | null;
  openThreadId?: string | null;
}): Promise<boolean> {
  if (hostWindowTabs()) return false;
  pendingNewSessionColumnId = null;
  const openRootId = options?.openThreadId ? (resolveRootId(options.openThreadId) ?? options.openThreadId) : null;
  const next = splitColumnPure(paneState(), {
    anchorColumnId: options?.anchorColumnId,
    side: options?.side ?? "right",
    moveTabId: options?.moveTabId ?? null,
    openThreadId: options?.openThreadId ?? null,
    openTabRootId: openRootId,
    hostWidthPx: paneHostWidth(),
  });
  if (!next) {
    if (!canAddPaneColumn(paneColumns().length, paneHostWidth())) {
      showToast("窗口宽度不足，无法继续新增分屏");
    }
    return false;
  }
  setPaneState(next);
  setView("home");
  const focused = next.columns.find((c) => c.id === next.focusedColumnId) ?? next.columns[0];
  if (focused) {
    if (focused.activeTabId && !isTabPinned(focused.activeTabId)) {
      const meta = visibleThreadsList().find((t) => t.id === focused.activeTabId);
      if (meta) expandTabGroup(projectKeyForThread(visibleThreadsList(), meta));
    }
    await syncFocusedColumnToStore(focused);
  }
  return true;
}

/** 把单个标签移至已有目标列（或调整跨列插入位置）并聚焦目标列。 */
export async function moveTabToColumn(
  rootId: string,
  targetColumnId: string,
  insertTarget?: { tabId: string; after: boolean },
): Promise<boolean> {
  pendingNewSessionColumnId = null;
  const next = moveTabToColumnPure(paneState(), rootId, targetColumnId, insertTarget);
  if (!next) return false;
  setPaneState(next);
  setView("home");
  const focused = next.columns.find((c) => c.id === next.focusedColumnId) ?? next.columns[0];
  if (focused) {
    if (!isTabPinned(rootId)) {
      const meta = visibleThreadsList().find((t) => t.id === rootId);
      if (meta) expandTabGroup(projectKeyForThread(visibleThreadsList(), meta));
    }
    await syncFocusedColumnToStore(focused);
  }
  return true;
}

/** 把某个项目分组在源列内的全部非固定标签批量移至目标列或新建右侧分屏。 */
export async function moveGroupToColumn(
  projectKey: string,
  sourceColumnId: string,
  targetColumnId: string | "new-right",
): Promise<boolean> {
  pendingNewSessionColumnId = null;
  const group = openTabGroups(sourceColumnId).find((g) => g.key === projectKey);
  if (!group || group.tabs.length === 0) return false;
  const tabIds = group.tabs.map((t) => t.id);
  const next = moveTabsBatchPure(paneState(), tabIds, targetColumnId, paneHostWidth());
  if (!next) {
    if (targetColumnId === "new-right" && !canAddPaneColumn(paneColumns().length, paneHostWidth())) {
      showToast("窗口宽度不足，无法继续新增分屏");
    }
    return false;
  }
  setPaneState(next);
  setView("home");
  expandTabGroup(projectKey);
  const focused = next.columns.find((c) => c.id === next.focusedColumnId) ?? next.columns[0];
  if (focused) await syncFocusedColumnToStore(focused);
  return true;
}

/** 关闭指定分屏列并将其全部标签合并回相邻列（优先左列）。 */
export async function closeColumnMerge(columnId: string): Promise<boolean> {
  const next = closeColumnMergePure(paneState(), columnId);
  if (!next) return false;
  setPaneState(next);
  const focused = next.columns.find((c) => c.id === next.focusedColumnId) ?? next.columns[0];
  if (focused) await syncFocusedColumnToStore(focused);
  return true;
}

/** 拖动相邻两列之间的竖向分隔条。 */
export function resizeColumnPair(leftIndex: number, deltaPx: number): void {
  const next = resizeColumnPairPure(paneState(), leftIndex, deltaPx, paneHostWidth());
  if (next) setPaneState(next);
}

/** 双击分隔条将所有列均分宽度。 */
export function equalizeColumns(): void {
  setPaneState((ps) => equalizeColumnsPure(ps));
}

/** 若某列关闭标签后变空且存在多列，自动塌缩该空列并把焦点切给相邻列。 */
function collapseIfEmptyAfterClose(ps: PaneColumnsState, colId: string): PaneColumnsState {
  if (ps.columns.length <= 1) return ps;
  const idx = ps.columns.findIndex((c) => c.id === colId);
  if (idx === -1 || ps.columns[idx].tabIds.length > 0) return ps;
  const targetIdx = idx > 0 ? idx - 1 : 1;
  const cols = ps.columns.map((c) => ({ ...c }));
  cols[targetIdx].size += cols[idx].size;
  const remaining = cols.filter((_, i) => i !== idx);
  const nextFocused = ps.focusedColumnId === colId ? cols[targetIdx].id : ps.focusedColumnId;
  return {
    columns: normalizeColumnSizes(remaining),
    focusedColumnId: remaining.some((c) => c.id === nextFocused) ? nextFocused : remaining[0].id,
  };
}

/** 关闭整个项目分组下的全部非固定标签（后台任务继续运行，可按 Ctrl+Shift+T 恢复）。 */
export async function closeTabGroup(projectKey: string, columnId?: string | null): Promise<void> {
  const targetColId = columnId ?? focusedColumnId();
  const group = openTabGroups(targetColId).find((g) => g.key === projectKey);
  if (!group || group.tabs.length === 0) return;
  const ordered = orderedOpenTabIds(targetColId);
  const toClose = group.tabs.map((t) => t.id);
  const toCloseSet = new Set(toClose);
  const active = columnActiveTabRootId(targetColId);
  const wasActiveInGroup = !!active && toCloseSet.has(active);

  const firstIdx = ordered.findIndex((id) => toCloseSet.has(id));
  const lastIdx = ordered.reduce((acc, id, idx) => (toCloseSet.has(id) ? idx : acc), -1);
  const nextId =
    ordered.slice(lastIdx + 1).find((id) => !toCloseSet.has(id)) ??
    [...ordered.slice(0, Math.max(0, firstIdx))].reverse().find((id) => !toCloseSet.has(id)) ??
    null;

  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  setCollapsedTabGroups((prev) => prev.filter((k) => k !== projectKey));

  let nextState = paneState();
  nextState = {
    ...nextState,
    columns: nextState.columns.map((c) => {
      if (c.id !== targetColId) return c;
      const tabIds = c.tabIds.filter((id) => !toCloseSet.has(id));
      return {
        ...c,
        tabIds,
        activeTabId: wasActiveInGroup ? nextId : c.activeTabId,
        activeThreadId: wasActiveInGroup ? nextId : c.activeThreadId,
      };
    }),
  };
  nextState = collapseIfEmptyAfterClose(nextState, targetColId);
  setPaneState(nextState);

  const stayingOnFullView = state.view !== "home" || !state.currentId;
  const focused = nextState.columns.find((c) => c.id === nextState.focusedColumnId) ?? nextState.columns[0];
  if (!stayingOnFullView && focused && (wasActiveInGroup || nextState.focusedColumnId !== targetColId)) {
    await syncFocusedColumnToStore(focused);
  }
}

/** 仅保留指定项目分组，关闭本列其它所有分组的非固定标签。 */
export async function closeOtherTabGroups(keepProjectKey: string, columnId?: string | null): Promise<void> {
  const targetColId = columnId ?? focusedColumnId();
  const otherGroups = openTabGroups(targetColId).filter((g) => g.key !== keepProjectKey);
  const toClose = otherGroups.flatMap((g) => g.tabs.map((t) => t.id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  const active = columnActiveTabRootId(targetColId);
  const keepGroup = openTabGroups(targetColId).find((g) => g.key === keepProjectKey);
  const fallbackId = keepGroup?.tabs[0]?.id ?? null;

  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  setPaneState((ps) => ({
    ...ps,
    columns: ps.columns.map((c) => {
      if (c.id !== targetColId) return c;
      const tabIds = c.tabIds.filter((id) => !toCloseSet.has(id));
      const needsSwitch = !!active && toCloseSet.has(active);
      return {
        ...c,
        tabIds,
        activeTabId: needsSwitch ? fallbackId : c.activeTabId,
        activeThreadId: needsSwitch ? fallbackId : c.activeThreadId,
      };
    }),
  }));
  const stayingOnFullView = state.view !== "home" || !state.currentId;
  if (!stayingOnFullView && active && toCloseSet.has(active) && fallbackId && targetColId === focusedColumnId()) {
    await activateTab(fallbackId, { columnId: targetColId });
  }
}

export function isTabPinned(rootId: string): boolean {
  return pinnedTabSet().has(rootId);
}

export function isTabOpen(rootId: string): boolean {
  return allColumnsOpenSet().has(rootId);
}

export function resolveRootId(threadId: string | null | undefined): string | null {
  if (!threadId) return null;
  return threadGraph().rootIdById.get(threadId) ?? null;
}

const activeTabRootIdMemo = createRoot(() =>
  createMemo(() => resolveRootId(state.currentId)),
);

export function activeTabRootId(columnId?: string | null): string | null {
  if (columnId) return columnActiveTabRootId(columnId);
  return activeTabRootIdMemo();
}

export function ensureTabOpen(threadId: string, columnId?: string | null): string | null {
  const rootId = resolveRootId(threadId) ?? threadId;
  const existingCol = columnOfTab(rootId);
  if (!existingCol) {
    const targetColId = columnId ?? focusedColumnId();
    setColumnTabs(targetColId, (prev) => (prev.includes(rootId) ? prev : [...prev, rootId]));
  }
  setClosedTabIds((prev) => (prev.includes(rootId) ? prev.filter((id) => id !== rootId) : prev));
  return rootId;
}

// Only a user's selection arms one resume. Background mount, history navigation,
// window snapshots and reconnects never mint one. A slow intent cannot follow
// a changed selection, account or paired connection.
let selection = 0;
const resuming = new Set<string>();
function selectedCliResume(rootId: string, meta: ThreadMeta, turn: number) {
  if (!isWebStarlinkMode()) return;
  const snapshot = hostWindowTabs(), session = hostTabSession(), target = hostWindowTarget();
  const cli = savedCli(meta);
  if (!snapshot?.canResumeTerminal || !session || !target || !cli ||
      meta.terminalConfig?.initCommand?.trim() || meta.terminalConfig?.args?.length) return;
  const id = meta.id, key = JSON.stringify([session, target, id]);
  const current = () => {
    const actual = savedCli(state.threads.find(t => t.id === id));
    return selection === turn && state.view === "home" && state.currentId === id &&
      hostTabSession() === session && hostWindowTarget() === target && hostWindowTabs()?.source === snapshot.source &&
      actual?.mode === cli.mode && actual.binding === cli.binding && actual.account === cli.account;
  };
  return async () => {
    if (!current()) return;
    try {
      // A history item need not be in the target's tab strip yet. Share the
      // normal open request; never start until the Host confirms that exact tab.
      await requestHostTabOpen(rootId, id, session);
      if (!current()) return;
      const rows = await terminalApi.snapshot();
      if (!current()) return;
      const tab = getTerminalGroup("thread:" + id).tabs().find(t => t.mirror && t.target === target && !t.disposed);
      if (rows.some(r => r.threadId === id)) {
        // The regular mirror validates mode and ambiguity; never replace a live PTY.
        if (tab?.mirrorState() === "missing") retryMirroredTerminal(tab);
        return;
      }
      const now = hostWindowTabs();
      if (!now?.canResumeTerminal || !now.tabs.some(t => t.rootId === rootId && t.threadId === id) || resuming.has(key)) return;
      resuming.add(key);
      try {
        holdTerminalPromptQueue(id);
        await editHostTab(now, rootId, id, {kind: "resumeTerminal", mode: cli.mode, binding: cli.binding}, current);
        if (current() && tab?.mirrorState() === "missing") retryMirroredTerminal(tab);
      } finally { resuming.delete(key); }
    } catch (e) {
      // A lost acknowledgment is not authority to launch again. The user can
      // still view history / retry attach; the Host's one-shot action is final.
      if (current()) showToast(`无法自动续接原 CLI：${String(e)}`);
    }
  };
}

export async function activateTab(
  threadId: string,
  options?: { exactThread?: boolean; closeOverlay?: boolean; columnId?: string; viewOnly?: boolean; userSelection?: boolean },
): Promise<void> {
  const turn = ++selection;
  pendingNewSessionColumnId = null;
  const visible = visibleThreadsList();
  const targetMeta = visible.find((t) => t.id === threadId);
  if (!targetMeta) return;
  const root = chainGroupAnchor(visible, targetMeta);

  const hostThread = !options?.exactThread && threadId === root.id ? hostTabThread(root.id) : undefined;
  const resolved = options?.exactThread || hostThread
    ? (hostThread && threadGraph().byId.get(hostThread)) || targetMeta
    : latestFireStage(
        state.threads,
        root,
        (id) => !!state.running[id],
        (id) => state.unreadTurns[id] ?? 0,
        "running",
      ) ?? targetMeta;

  // 若指定了目标列则放入该列；否则若标签已在某列打开则直接聚焦该列（避免重复标签）；否则在焦点列打开。
  const existingCol = columnOfTab(root.id);
  const ps = paneState();
  const targetColId = options?.columnId
    ? (ps.columns.some((c) => c.id === options.columnId) ? options.columnId : ps.focusedColumnId)
    : (existingCol?.id ?? ps.focusedColumnId);

  if (existingCol && existingCol.id !== targetColId) {
    const moved = moveTabToColumnPure(ps, root.id, targetColId);
    if (moved) {
      setPaneState({
        ...moved,
        columns: moved.columns.map((c) =>
          c.id === targetColId ? { ...c, activeTabId: root.id, activeThreadId: resolved.id } : c,
        ),
        focusedColumnId: targetColId,
      });
    }
  } else {
    setPaneState((cur) => ({
      ...cur,
      focusedColumnId: targetColId,
      columns: cur.columns.map((c) => {
        if (c.id !== targetColId) return c;
        const tabIds = c.tabIds.includes(root.id) ? c.tabIds : [...c.tabIds, root.id];
        return {
          ...c,
          tabIds,
          activeTabId: root.id,
          activeThreadId: resolved.id,
        };
      }),
    }));
  }

  setClosedTabIds((prev) => (prev.includes(root.id) ? prev.filter((id) => id !== root.id) : prev));
  // 激活处于折叠分组内的标签时，自动展开该分组（Chrome 行为）。
  if (!isTabPinned(root.id)) {
    expandTabGroup(projectKeyForThread(visible, root));
  }
  if (options?.closeOverlay) {
    setActiveRailPanel(null);
  }
  setView("home");
  reportThreadError(root.id, null);
  reportThreadError(threadId, null);
  if (!options?.viewOnly && resolved.terminalThread) {
    prestartTerminalThread(resolved);
  }
  const resume = options?.userSelection && !options.viewOnly ? selectedCliResume(root.id, resolved, turn) : undefined;
  await openThread(resolved.id, { viewOnly: options?.viewOnly });
  if (resume) void resume();
}

export async function closeTab(
  rootId: string,
  options?: { force?: boolean; columnId?: string; cancelled?: () => boolean },
): Promise<boolean> {
  const snapshot = hostWindowTabs();
  if (snapshot) {
    if (!snapshot.canClose || isTabPinned(rootId) || !hostTabThread(rootId)) {
      showToast("目标机不支持关闭此标签，请检查版本或取消固定");
      return false;
    }
    if (activeTabRootId() === rootId && document.querySelector("[data-editing], .workspace-dirty:not(:empty)")) {
      void message("请先处理当前未保存的编辑。", { title: "保留当前标签" });
      return false;
    }
    const title = threadGraph().byId.get(rootId)?.title || "未命名会话";
    try {
      if (!await confirm(`在目标电脑上关闭「${title}」？会话记录会保留，终端进程不会因此停止。`,
        { title: "关闭目标机标签", okLabel: "关闭标签", cancelLabel: "取消" })) return false;
      if (options?.cancelled?.()) return false;
      await requestHostTabClose(snapshot, rootId);
      return true;
    } catch (error) {
      void message(String(error), { title: "未确认关闭", kind: "warning" });
      return false;
    }
  }
  if (!options?.force && isTabPinned(rootId)) {
    showToast("该标签已固定，右键或点击图钉取消固定后再关闭");
    return false;
  }
  const ownerCol = options?.columnId ? columnById(options.columnId) : columnOfTab(rootId);
  if (!ownerCol) return false;
  const colId = ownerCol.id;
  const ordered = orderedOpenTabIds(colId);
  const index = ordered.indexOf(rootId);
  if (index === -1) return false;
  const nextId = ordered[index + 1] ?? ordered[index - 1] ?? null;
  const wasActiveInCol = columnActiveTabRootId(colId) === rootId;
  const wasFocusedCol = focusedColumnId() === colId;

  if (options?.force) {
    setPinnedTabIds((prev) => prev.filter((id) => id !== rootId));
  }
  setClosedTabIds((prev) => [rootId, ...prev.filter((id) => id !== rootId)].slice(0, MAX_CLOSED_HISTORY));

  let nextState = paneState();
  nextState = {
    ...nextState,
    columns: nextState.columns.map((c) => {
      if (c.id !== colId) return c;
      const tabIds = c.tabIds.filter((id) => id !== rootId);
      return {
        ...c,
        tabIds,
        activeTabId: wasActiveInCol ? nextId : c.activeTabId,
        activeThreadId: wasActiveInCol ? nextId : c.activeThreadId,
      };
    }),
  };
  nextState = collapseIfEmptyAfterClose(nextState, colId);
  setPaneState(nextState);

  const stayingOnFullView = state.view !== "home" || !state.currentId;
  const focused = nextState.columns.find((c) => c.id === nextState.focusedColumnId) ?? nextState.columns[0];
  if (!stayingOnFullView && wasFocusedCol && wasActiveInCol && focused) {
    await syncFocusedColumnToStore(focused);
  }
  return true;
}

export async function closeOtherTabs(keepRootId: string, columnId?: string | null): Promise<void> {
  const ownerCol = columnId ? columnById(columnId) : columnOfTab(keepRootId);
  const targetColId = ownerCol?.id ?? focusedColumnId();
  const ordered = orderedOpenTabIds(targetColId);
  const pinnedSet = new Set(pinnedTabIds());
  const toClose = ordered.filter((id) => id !== keepRootId && !pinnedSet.has(id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  const active = columnActiveTabRootId(targetColId);
  const needsSwitch = !!active && toCloseSet.has(active);

  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  setPaneState((ps) => ({
    ...ps,
    columns: ps.columns.map((c) => {
      if (c.id !== targetColId) return c;
      return {
        ...c,
        tabIds: c.tabIds.filter((id) => !toCloseSet.has(id)),
        activeTabId: needsSwitch ? keepRootId : c.activeTabId,
        activeThreadId: needsSwitch ? keepRootId : c.activeThreadId,
      };
    }),
  }));
  const stayingOnFullView = state.view !== "home" || !state.currentId;
  if (!stayingOnFullView && needsSwitch && targetColId === focusedColumnId()) {
    await activateTab(keepRootId, { columnId: targetColId });
  }
}

export async function closeTabsToRight(anchorRootId: string, columnId?: string | null): Promise<void> {
  const ownerCol = columnId ? columnById(columnId) : columnOfTab(anchorRootId);
  const targetColId = ownerCol?.id ?? focusedColumnId();
  const ordered = orderedOpenTabIds(targetColId);
  const anchorIndex = ordered.indexOf(anchorRootId);
  if (anchorIndex === -1) return;
  const pinnedSet = new Set(pinnedTabIds());
  const toClose = ordered.slice(anchorIndex + 1).filter((id) => !pinnedSet.has(id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  const active = columnActiveTabRootId(targetColId);
  const needsSwitch = !!active && toCloseSet.has(active);

  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  setPaneState((ps) => ({
    ...ps,
    columns: ps.columns.map((c) => {
      if (c.id !== targetColId) return c;
      return {
        ...c,
        tabIds: c.tabIds.filter((id) => !toCloseSet.has(id)),
        activeTabId: needsSwitch ? anchorRootId : c.activeTabId,
        activeThreadId: needsSwitch ? anchorRootId : c.activeThreadId,
      };
    }),
  }));
  if (needsSwitch && targetColId === focusedColumnId()) {
    await activateTab(anchorRootId, { columnId: targetColId });
  }
}

export function togglePinTab(rootId: string): void {
  const snapshot = hostWindowTabs();
  if (snapshot) {
    const tab = remoteTabs()?.get(rootId);
    if (tab) void editHostTab(snapshot, rootId, tab.threadId, { kind: "pin", pinned: !tab.pinned })
      .catch(error => showToast(String(error)));
    return;
  }
  ensureTabOpen(rootId);
  setPinnedTabIds((prev) =>
    prev.includes(rootId) ? prev.filter((id) => id !== rootId) : [...prev, rootId],
  );
}

/** Chrome 风格拖拽重排：同列内按固定区/项目分组重排；跨列拖拽则直接移动到目标列并落位。 */
export function reorderTabs(
  dragId: string,
  targetId: string,
  placeAfter = false,
  targetColumnId?: string | null,
): void {
  if (dragId === targetId) return;
  const snapshot = hostWindowTabs();
  if (snapshot) {
    const tab = remoteTabs()?.get(dragId);
    if (tab) void editHostTab(snapshot, dragId, tab.threadId, { kind: "move", anchor: targetId, after: placeAfter })
      .catch(error => showToast(String(error)));
    return;
  }
  const srcCol = columnOfTab(dragId);
  const dstCol = targetColumnId ? columnById(targetColumnId) : columnOfTab(targetId);
  if (srcCol && dstCol && srcCol.id !== dstCol.id) {
    void moveTabToColumn(dragId, dstCol.id, { tabId: targetId, after: placeAfter });
    return;
  }

  const colId = dstCol?.id ?? srcCol?.id ?? focusedColumnId();
  const dragPinned = isTabPinned(dragId);
  const targetPinned = isTabPinned(targetId);
  if (dragPinned !== targetPinned) return;

  if (!dragPinned) {
    const visible = visibleThreadsList();
    const dragThread = visible.find((t) => t.id === dragId);
    const targetThread = visible.find((t) => t.id === targetId);
    if (dragThread && targetThread) {
      const dragKey = projectKeyForThread(visible, dragThread);
      const targetKey = projectKeyForThread(visible, targetThread);
      if (dragKey !== targetKey) {
        reorderTabGroups(dragKey, targetKey, placeAfter, colId);
        return;
      }
    }
  }

  const moveIn = (list: string[]): string[] => {
    const without = list.filter((id) => id !== dragId);
    const targetIdx = without.indexOf(targetId);
    if (targetIdx === -1) return list;
    const insertAt = placeAfter ? targetIdx + 1 : targetIdx;
    without.splice(insertAt, 0, dragId);
    return without;
  };

  setColumnTabs(colId, moveIn);
  if (dragPinned) {
    setPinnedTabIds(moveIn);
  }
}

export async function reopenLastClosedTab(columnId?: string | null): Promise<boolean> {
  const visibleIds = new Set(visibleThreadsList().map((t) => t.id));
  const openSet = new Set(openTabIds());
  const stack = closedTabIds();
  const hitIndex = stack.findIndex((id) => visibleIds.has(id) && !openSet.has(id));
  if (hitIndex === -1) {
    showToast("没有可恢复的最近关闭标签");
    return false;
  }
  const targetId = stack[hitIndex];
  setClosedTabIds(stack.filter((_, idx) => idx !== hitIndex));
  await activateTab(targetId, { columnId: columnId ?? focusedColumnId() });
  return true;
}

export async function switchTabRelative(delta: 1 | -1, columnId?: string | null): Promise<void> {
  const targetColId = columnId ?? focusedColumnId();
  const ordered = orderedOpenTabIds(targetColId);
  if (ordered.length === 0) return;
  const active = columnActiveTabRootId(targetColId);
  const idx = active ? ordered.indexOf(active) : -1;
  let nextIdx: number;
  if (idx === -1) {
    nextIdx = delta > 0 ? 0 : ordered.length - 1;
  } else {
    nextIdx = (idx + delta + ordered.length) % ordered.length;
  }
  await activateTab(ordered[nextIdx], { columnId: targetColId });
}

export async function switchTabByIndex(oneBasedIndex: number, columnId?: string | null): Promise<void> {
  const targetColId = columnId ?? focusedColumnId();
  const ordered = orderedOpenTabIds(targetColId);
  if (ordered.length === 0 || oneBasedIndex < 1) return;
  // Chrome 习惯：9 在标签多于 9 个时跳到最后一个标签，否则跳第 9 个（如果存在）。
  const targetIdx =
    oneBasedIndex === 9 && ordered.length > 9
      ? ordered.length - 1
      : oneBasedIndex - 1;
  if (targetIdx < 0 || targetIdx >= ordered.length) return;
  await activateTab(ordered[targetIdx], { columnId: targetColId });
}

let lastFolderPanel: "projects" | "sessions" = "sessions";

export function toggleRailPanel(panel: RailPanelId): void {
  if (panel === "projects" || panel === "sessions") lastFolderPanel = panel;
  setActiveRailPanel((prev) => (prev === panel ? null : panel));
}

export function toggleFolderPanel(): void {
  const cur = untrack(activeRailPanel);
  if (cur !== null) {
    setActiveRailPanel(null);
    return;
  }
  setSessionPanelProjectFilter(null);
  setActiveRailPanel(lastFolderPanel);
}

export function openRailPanel(panel: RailPanelId, projectFilter?: string | null): void {
  if (panel === "projects" || panel === "sessions") lastFolderPanel = panel;
  if (projectFilter !== undefined) {
    setSessionPanelProjectFilter(projectFilter);
  }
  setActiveRailPanel(panel);
}

export function closeRailPanel(): void {
  setActiveRailPanel(null);
}

export function openAllSessionsModal(tab: AllSessionsTab = "all", projectFilter: string | null = null): void {
  setAllSessionsInitialTab(tab);
  setAllSessionsProjectFilter(projectFilter ? normalizeProjectPath(projectFilter) : null);
  setAllSessionsOpen(true);
  setAllSessionsFocusAt((n) => n + 1);
}

export function toggleAllSessionsModal(tab: AllSessionsTab = "all", projectFilter: string | null = null): void {
  if (untrack(allSessionsOpen)) {
    setAllSessionsOpen(false);
    setAllSessionsProjectFilter(null);
    return;
  }
  openAllSessionsModal(tab, projectFilter);
}

export function closeAllSessionsModal(): void {
  setAllSessionsOpen(false);
  setAllSessionsProjectFilter(null);
}

export function isFavoriteProject(path: string): boolean {
  const normalized = normalizeProjectPath(path);
  return !!normalized && favoriteProjects().includes(normalized);
}

export function toggleFavoriteProject(path: string): void {
  const normalized = normalizeProjectPath(path);
  if (!normalized) return;
  setFavoriteProjects((prev) =>
    prev.includes(normalized) ? prev.filter((item) => item !== normalized) : [normalized, ...prev],
  );
}

/** 切到全屏新会话首页并预选指定项目（保留上次使用的模型与模式，不破坏已有分屏会话）。 */
export function openNewSessionForProject(cwd: string, columnId?: string | null): void {
  const normalized = normalizeProjectPath(cwd);
  const agentKind = lastUsed.agentKind();
  const ps = untrack(paneState);
  const targetColId = resolveValidColumnId(ps, columnId, ps.focusedColumnId);
  const targetCol = targetColId ? ps.columns.find((c) => c.id === targetColId) : undefined;
  const sourceThreadId =
    targetCol?.activeThreadId && !isPendingThreadId(targetCol.activeThreadId)
      ? targetCol.activeThreadId
      : (targetCol?.activeTabId ?? state.currentId);
  pendingNewSessionColumnId = targetColId;
  if (targetColId && ps.focusedColumnId !== targetColId) {
    setPaneState({ ...ps, focusedColumnId: targetColId });
  }
  // 从已有会话在此项目新建时同样继承发起分屏的指挥/规划器配置；仅在确有源会话时复制，避免清空草稿页刚编辑的草稿。
  if (sourceThreadId && !isPendingThreadId(sourceThreadId)) inheritSessionDelegateDraft(sourceThreadId);
  setState((s) => {
    if (isFateTheme(s.theme)) s.fateChapter = drawChapter(s.fateChapter);
    s.pendingNewSessionSeed = {
      cwd: normalized,
      agentKind,
      model: lastUsed.model(agentKind),
      mode: lastUsed.mode(agentKind),
      reasoningEffort: lastUsed.reasoningEffort(agentKind),
      roam: null,
      freshScratch: false,
      quote: "",
    };
  });
  setActiveRailPanel(null);
  closeThread();
  setView("home");
  setState((s) => {
    s.homeComposerFocusAt = Date.now();
  });
}

export interface ThreadChainStatus {
  rootId: string;
  running: boolean;
  waiting: boolean;
  error: boolean;
  unread: number;
  queued: number;
  phaseLabel: string;
  runningSince: number | null;
  stageCount: number;
  subagentCount: number;
  activeStageThread: ThreadMeta | null;
  members: ThreadMeta[];
}

export function threadChainStatus(rootId: string): ThreadChainStatus {
  const members = chainMembersOf(state.threads, rootId);
  const memberIds = new Set(members.map((m) => m.id));
  const cliMap = threadCliLiveMap();
  const errMap = threadErrorsMap();
  const runSinceMap = threadRunningSince();
  const currentId = state.currentId;
  const isCurrentChain = !!currentId && memberIds.has(currentId);

  let running = false;
  let waiting = false;
  let error = false;
  let unread = 0;
  let earliestRunSince: number | null = null;
  let activeStageThread: ThreadMeta | null = null;
  let cliPhaseLabel = "";

  // 检查待确认权限请求
  const pendingPerm = state.permissions.find((p) => memberIds.has(p.threadId));
  if (pendingPerm) {
    waiting = true;
  }

  // 排队消息数（聊天队列 + 终端队列）
  const chatQueued = queuedPrompts().filter((q) => memberIds.has(q.threadId)).length;
  const termQueued = terminalQueuedPrompts().filter((q) => memberIds.has(q.threadId)).length;
  const queued = chatQueued + termQueued;

  for (const m of members) {
    const mRunning = !!state.running[m.id] || m.running;
    if (mRunning) {
      running = true;
      if (!activeStageThread || m.createdAt > activeStageThread.createdAt) {
        activeStageThread = m;
      }
      const since = runSinceMap[m.id];
      if (since && (earliestRunSince === null || since < earliestRunSince)) {
        earliestRunSince = since;
      }
    }
    if (!isCurrentChain || m.id !== currentId) {
      unread += state.unreadTurns[m.id] ?? 0;
    }
    const cli = cliMap[m.id];
    if (cli) {
      if (cli.waitingAsk || cli.phase === "reviewing") {
        waiting = true;
        cliPhaseLabel = "等待确认";
      } else if (cli.error || cli.phase === "error") {
        error = true;
        cliPhaseLabel = "执行出错";
      } else if (cli.phase === "tool_use") {
        cliPhaseLabel = "调用工具中";
      } else if (cli.hasSwarm && cli.subagents > 0 && mRunning) {
        cliPhaseLabel = cli.coordinatorBusy ? `蜂群协调 (${cli.subagents})` : `蜂群协作 (${cli.subagents})`;
      } else if (cli.subagents > 0 && mRunning) {
        cliPhaseLabel = `子代理 (${cli.subagents})`;
      } else if (cli.phase === "working") {
        cliPhaseLabel = "执行中";
      }
    }
    if (errMap[m.id]) {
      error = true;
    }
  }
  if (isCurrentChain && state.threadLoadError) {
    error = true;
  }

  const stageCount = members.filter((m) => m.id !== rootId && !m.subagent).length;
  const subagentCount = members.filter((m) => !!m.subagent).length;

  let phaseLabel = "空闲";
  if (waiting) phaseLabel = pendingPerm ? "等待权限确认" : (cliPhaseLabel || "等待确认");
  else if (error) phaseLabel = cliPhaseLabel || "发生错误";
  else if (running) {
    if (cliPhaseLabel) phaseLabel = cliPhaseLabel;
    else if (activeStageThread && activeStageThread.id !== rootId) {
      phaseLabel = activeStageThread.title.replace(/^\[(?:Fire|Stage)\]\s*/, "").trim() || "阶段执行中";
    } else {
      phaseLabel = "运行中";
    }
  } else if (queued > 0) phaseLabel = `已排队 (${queued})`;
  else if (unread > 0) phaseLabel = "有未读结果";

  return {
    rootId,
    running,
    waiting,
    error,
    unread,
    queued,
    phaseLabel,
    runningSince: earliestRunSince,
    stageCount,
    subagentCount,
    activeStageThread,
    members,
  };
}

/** 停止任意会话或任务链当前正在执行的任务（聊天会话走 cancelTurn，终端会话走中断信号）。 */
export async function stopThreadTask(threadId: string): Promise<void> {
  const visible = visibleThreadsList();
  const root = rootThreadOf(visible, threadId);
  const members = root ? chainMembersOf(visible, root.id) : visible.filter((t) => t.id === threadId);
  const targets = members.filter((m) => !!state.running[m.id] || m.running);
  const list = targets.length > 0 ? targets : visible.filter((t) => t.id === threadId);

  for (const target of list) {
    if (target.terminalThread) {
      holdTerminalPromptQueue(target.id);
      const group = getTerminalGroup(`thread:${target.id}`);
      const activeTab = group.tabs().find((t) => t.id === group.activeId()) ?? group.tabs()[0];
      if (activeTab) {
        sendTerminalCancel(activeTab);
      } else {
        void dispatchRemoteTerminalCancel(target.id);
      }
      setState((s) => {
        s.running[target.id] = false;
      });
    } else {
      holdPromptQueue(target.id);
      try {
        await api.cancelTurn(target.id, "user_cancelled", false);
      } catch (err) {
        showToast(`停止任务失败：${String(err)}`);
      }
      setState((s) => {
        s.running[target.id] = false;
      });
    }
  }
}

export function formatElapsedDuration(sinceMs: number | null, nowMs: number): string {
  if (!sinceMs || sinceMs <= 0) return "";
  const totalSec = Math.max(0, Math.floor((nowMs - sinceMs) / 1000));
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  if (hours > 0) return `${hours}h ${mins}m`;
  if (mins > 0) return `${mins}m ${secs}s`;
  return `${secs}s`;
}

// ===== Bridge newly created threads to their initiating split column =====
registerCreatedThreadPaneBridge({
  openOnHost(threadId) {
    untrack(() => {
      if (!hostWindowTabs()) return;
      const rootId = resolveRootId(threadId) ?? threadId;
      void requestHostTabOpen(rootId, threadId, hostTabSession()).catch(error => showToast(String(error)));
    });
  },
  captureTargetColumn(explicitColumnId, sourceThreadId) {
    return untrack(() => {
      // A creation takes time. Bind the resulting real ID to this connection,
      // never to the window that happens to be paired when the call returns.
      if (hostWindowTabs()) return hostTabSession() ?? null;
      const ps = paneState();
      if (explicitColumnId && ps.columns.some((c) => c.id === explicitColumnId)) {
        pendingNewSessionColumnId = null;
        return explicitColumnId;
      }
      if (sourceThreadId) {
        const g = threadGraph();
        const rootId = g.rootIdById.get(sourceThreadId) ?? sourceThreadId;
        const owner = ps.columns.find((c) => c.tabIds.includes(rootId));
        if (owner) {
          pendingNewSessionColumnId = null;
          return owner.id;
        }
      }
      const pendingTarget = pendingNewSessionColumnId;
      pendingNewSessionColumnId = null;
      return resolveValidColumnId(ps, pendingTarget, ps.focusedColumnId);
    });
  },
  onPendingThreadStarted(pendingId, targetColumnId) {
    if (untrack(hostWindowTabs)) return;
    untrack(() => {
      const ps = paneState();
      const colId = resolveValidColumnId(ps, targetColumnId, ps.focusedColumnId);
      if (!colId) return;
      pendingThreadColumns.set(pendingId, colId);
      setPaneState({
        columns: ps.columns.map((c) =>
          c.id === colId ? { ...c, activeTabId: null, activeThreadId: pendingId } : c,
        ),
        focusedColumnId: colId,
      });
    });
  },
  onThreadCreated(meta, targetColumnId, options) {
    untrack(() => {
      const pendingId = options?.pendingId ?? null;
      const activateColumnFocus = options?.activateColumnFocus !== false;
      const pendingColId = pendingId ? (pendingThreadColumns.get(pendingId) ?? null) : null;
      if (pendingId) pendingThreadColumns.delete(pendingId);

      const g = threadGraph();
      const rootId = meta.parentThreadId
        ? (g.rootIdById.get(meta.parentThreadId) ?? g.rootIdById.get(meta.id) ?? meta.id)
        : meta.id;
      if (hostWindowTabs()) {
        if (isVisibleSessionThread(meta)) {
          void requestHostTabOpen(rootId, meta.id, targetColumnId ?? undefined).catch(error => showToast(String(error)));
        }
        return;
      }
      const ps = paneState();
      const existingOwner = ps.columns.find((c) => c.tabIds.includes(rootId));
      const resolvedColId =
        existingOwner?.id ?? resolveValidColumnId(ps, pendingColId, targetColumnId, ps.focusedColumnId);
      if (!resolvedColId) return;

      const nextCols = ps.columns.map((c) => {
        if (c.id === resolvedColId) {
          const tabIds = c.tabIds.includes(rootId) ? c.tabIds : [...c.tabIds, rootId];
          return {
            ...c,
            tabIds,
            activeTabId: rootId,
            activeThreadId: meta.id,
          };
        }
        if (pendingId && c.activeThreadId === pendingId) {
          const fallback = c.tabIds[0] ?? null;
          return { ...c, activeTabId: fallback, activeThreadId: fallback };
        }
        return c;
      });
      const nextFocused = activateColumnFocus ? resolvedColId : ps.focusedColumnId;
      setPaneState({ columns: nextCols, focusedColumnId: nextFocused });
      if (activateColumnFocus) {
        syncedCurrentId = meta.id;
      }
      setClosedTabIds((prev) => (prev.includes(rootId) ? prev.filter((id) => id !== rootId) : prev));
      if (!pinnedTabSet().has(rootId)) {
        expandTabGroup(projectKeyForCreatedMeta(meta, rootId));
      }
    });
  },
  onPendingThreadFailed(pendingId) {
    untrack(() => {
      pendingThreadColumns.delete(pendingId);
      const ps = paneState();
      let changed = false;
      const nextCols = ps.columns.map((c) => {
        if (c.activeThreadId !== pendingId) return c;
        changed = true;
        const fallback = c.tabIds[0] ?? null;
        return { ...c, activeTabId: fallback, activeThreadId: fallback };
      });
      if (changed) {
        setPaneState({ ...ps, columns: nextCols });
      }
    });
  },
});

function displayedThread(column: ReturnType<typeof paneColumns>[number], rootId: string) {
  const selected = column.activeTabId === rootId ? column.activeThreadId : null;
  return selected && resolveRootId(selected) === rootId ? selected : rootId;
}

// ===== Global reactive synchronizers =====
createRoot(() => {
  if (isTauriRuntime() && !untrack(hostWindowTabs)) {
    void listenForTabEdits(async ({ threadId, action }) => {
      if (action.kind === "open" && !threadGraph().byId.has(threadId)) await refreshThreads();
    }, async ({ rootId, threadId, action }) => {
      const { active, host } = starlinkStatus();
      const owner = columnOfTab(rootId);
      if (active || !host.enabled || !host.connected || !restoreSettled() || !threadsLoaded() ||
          resolveRootId(threadId) !== rootId || !threadGraph().byId.has(rootId)) return "目标标签已变化，请重新选择";
      if (action.kind === "open") {
        if (!owner) {
          // Append to the focused pane in the background. Activating a
          // restored terminal here would implicitly launch a new process.
          ensureTabOpen(rootId);
          expandTabGroup(projectKeyForThread(visibleThreadsList(), threadGraph().byId.get(rootId)!));
        }
        return null;
      }
      if (!owner || !orderedOpenTabIds(owner.id).includes(rootId) ||
          displayedThread(owner, rootId) !== threadId) return "目标标签已变化，请重新选择";
      if (action.kind === "pin") {
        if (isTabPinned(rootId) !== action.pinned) togglePinTab(rootId);
        return null;
      }
      if (action.kind === "move") {
        if (columnOfTab(action.anchor)?.id !== owner.id || isTabPinned(rootId) !== isTabPinned(action.anchor))
          return "只能在同一分屏的同一固定区域内移动标签";
        reorderTabs(rootId, action.anchor, action.after, owner.id);
        return null;
      }
      if (action.kind !== "close") return "不支持的标签操作";
      if (isTabPinned(rootId)) return "请先取消固定";
      // A restored terminal may not have been started yet. Desktop close
      // would implicitly select (and launch) it, which a phone must not do.
      if (owner.activeTabId === rootId) {
        const order = orderedOpenTabIds(owner.id);
        const index = order.indexOf(rootId);
        const next = order[index + 1] ?? order[index - 1];
        if (next && threadGraph().byId.get(next)?.terminalThread && !getTerminalGroup(`thread:${next}`).tabs().length) {
          return "关闭后会启动相邻终端，请先在目标电脑切换标签";
        }
      }
      // Composers persist per-thread drafts on unmount. Inline edits do not.
      if (owner.activeTabId === rootId && document.querySelector("[data-editing], .workspace-dirty:not(:empty)")) {
        return "目标电脑有未保存的编辑，请先在电脑上处理";
      }
      return await closeTab(rootId, { columnId: owner.id }) ? null : "目标标签已关闭或切换";
    }).catch(error => console.warn("无法监听目标标签操作", error));
    // Publish only the main window’s visible session/terminal IDs, ordered
    // exactly as the tab strips (including pinned tabs and project groups).
    createEffect(() => {
      const { active, host } = starlinkStatus();
      if (active || !host.enabled || !host.connected || !restoreSettled() || !threadsLoaded()) return;
      const tabs: WindowTab[] = [];
      for (const column of paneColumns()) {
        for (const rootId of orderedOpenTabIds(column.id)) {
          const threadId = displayedThread(column, rootId);
          tabs.push({ rootId, threadId, pinned: isTabPinned(rootId) });
        }
      }
      const current = state.view === "home" && tabs.some(t => t.threadId === state.currentId) ? state.currentId : null;
      return { tabs, current };
    }, data => { void publishWindowTabs(data); });
  } else {
    let applied: ReturnType<typeof hostWindowTabs> = null;
    let requested: ReturnType<typeof hostWindowTabs> = null;
    createEffect(() => {
      if (!restoreSettled() || !threadsLoaded()) return;
      const source = hostWindowTabs();
      if (!source?.revision || applied === source) return;
      return { source, tabs: remoteTabs()! };
    }, next => {
      if (!next) return;
      const { source, tabs } = next;
      if (tabs.size < source.tabs.length && requested !== source) {
        requested = source;
        void refreshThreads().catch(error => console.warn("无法刷新目标机标签", error));
      }
      if (source.current && !tabs.has(resolveRootId(source.current) ?? "")) return;
      const currentRoot = resolveRootId(state.currentId);
      const first = !applied || applied.source !== source.source;
      const removed = currentRoot && applied?.tabs.some(t => t.rootId === currentRoot) && !tabs.has(currentRoot);
      applied = source;
      // Enter at the Host's selection. After that a reorder or another person's
      // click must not interrupt reading, typing or a temporary history view.
      if ((first && !state.currentId) || removed) {
        if (source.current) void openThread(source.current, { viewOnly: true }).catch(error => showToast(String(error)));
        else if (removed) closeThread();
      }
    });
  }

  // 1. 同步外部直接调用 openThread/createThread/closeThread 导致的 state.currentId 变化，
  //    并严格等待线程列表加载完成后再清理无效/已删除标签，绝不在启动空列表阶段误清空。
  createEffect(
    () => {
      const g = threadGraph();
      const ready = threadsLoaded() || g.visible.length > 0;
      const settled = restoreSettled();
      const currentId = state.currentId;
      const currentRoot = currentId ? (g.rootIdById.get(currentId) ?? null) : null;
      return { ready, settled, currentId, currentRoot };
    },
    ({ ready, settled, currentId, currentRoot }) => {
      if (untrack(hostWindowTabs)) return;
      // 乐观创建（pending-...）或刚建好尚未进入 state.threads 的新会话：
      // 立即同步焦点列的 activeThreadId，避免分屏列短暂指向旧会话或空值导致新会话闪退消失。
      if (currentId && (isPendingThreadId(currentId) || !currentRoot)) {
        const ps = untrack(paneState);
        const boundColId = isPendingThreadId(currentId) ? pendingThreadColumns.get(currentId) : undefined;
        const focusCol =
          (boundColId ? ps.columns.find((c) => c.id === boundColId) : undefined) ??
          ps.columns.find((c) => c.id === ps.focusedColumnId) ??
          ps.columns[0];
        if (focusCol && focusCol.activeThreadId !== currentId) {
          setPaneState({
            ...ps,
            columns: ps.columns.map((c) =>
              c.id === focusCol.id ? { ...c, activeTabId: null, activeThreadId: currentId } : c,
            ),
          });
        }
      }

      if (currentId === null) {
        syncedCurrentId = null;
      }

      if (!ready) return;
      if (currentId || settled) {
        scheduleStorageWrite(ACTIVE_TAB_KEY, currentId && !isPendingThreadId(currentId) ? currentId : "");
      }

      queueMicrotask(() => {
        const ps = untrack(paneState);
        const gNow = untrack(threadGraph);
        const byId = gNow.byId;
        const rootIdById = gNow.rootIdById;
        const liveCurrentId = state.currentId;
        const liveCurrentRoot = liveCurrentId ? (rootIdById.get(liveCurrentId) ?? null) : null;
        const seenAll = new Set<string>();
        let changed = false;

        let nextFocused = ps.focusedColumnId;
        let nextCols: PaneColumn[] = ps.columns.map((col) => {
          const normalizedIds: string[] = [];
          for (const id of col.tabIds) {
            const rootId = rootIdById.get(id);
            if (rootId && !seenAll.has(rootId)) {
              seenAll.add(rootId);
              normalizedIds.push(rootId);
            }
          }
          let activeTabId = col.activeTabId ? (rootIdById.get(col.activeTabId) ?? null) : null;
          let activeThreadId = col.activeThreadId;
          // 正在创建/展示中的新会话（含后台列正在乐观创建的 pending-... 及尚未经 refreshThreads 落入列表的真实 ID）必须保留，严禁误清空。
          const isTrackedPending =
            !!activeThreadId && isPendingThreadId(activeThreadId) && pendingThreadColumns.has(activeThreadId);
          const isInFlightNew =
            isTrackedPending ||
            (!!activeThreadId &&
              activeThreadId === liveCurrentId &&
              (isPendingThreadId(activeThreadId) || !byId.has(activeThreadId)));

          if (activeThreadId && !isInFlightNew && !byId.has(activeThreadId)) {
            activeThreadId = null;
          }
          if (activeTabId && !normalizedIds.includes(activeTabId)) {
            activeTabId = normalizedIds[0] ?? null;
            if (!isInFlightNew) activeThreadId = activeTabId;
          }
          if (!activeTabId && normalizedIds.length > 0 && !isInFlightNew) {
            activeTabId = normalizedIds[0];
            activeThreadId = activeTabId;
          }
          if (!activeTabId && activeThreadId && !isInFlightNew) {
            const r = rootIdById.get(activeThreadId) ?? null;
            if (r && normalizedIds.includes(r)) activeTabId = r;
            else activeThreadId = null;
          }
          if (liveCurrentId === null && isPendingThreadId(activeThreadId) && !isTrackedPending) {
            activeTabId = normalizedIds[0] ?? null;
            activeThreadId = activeTabId;
          }
          if (
            !arraysEqual(col.tabIds, normalizedIds) ||
            col.activeTabId !== activeTabId ||
            col.activeThreadId !== activeThreadId
          ) {
            changed = true;
            return { ...col, tabIds: normalizedIds, activeTabId, activeThreadId };
          }
          return col;
        });

        // 当外部绕过 activateTab 直接修改了 state.currentId（如新建会话、Fork、/stage、系统通知跳转），
        // 或新建会话刚刚通过 refreshThreads() 进入 threadGraph 时，补入对应分屏列并激活。
        let expandedProjectKey: string | null = null;
        if (liveCurrentId && liveCurrentRoot && !isPendingThreadId(liveCurrentId) && syncedCurrentId !== liveCurrentId) {
          const existingOwnerIdx = nextCols.findIndex((c) => c.tabIds.includes(liveCurrentRoot));
          if (existingOwnerIdx >= 0) {
            const owner = nextCols[existingOwnerIdx];
            if (nextFocused !== owner.id || owner.activeTabId !== liveCurrentRoot || owner.activeThreadId !== liveCurrentId) {
              nextFocused = owner.id;
              nextCols = nextCols.map((c, idx) =>
                idx === existingOwnerIdx
                  ? { ...c, activeTabId: liveCurrentRoot, activeThreadId: liveCurrentId }
                  : c,
              );
              changed = true;
            }
          } else {
            const focusIdx = Math.max(0, nextCols.findIndex((c) => c.id === nextFocused));
            seenAll.add(liveCurrentRoot);
            nextCols = nextCols.map((c, idx) =>
              idx === focusIdx
                ? {
                    ...c,
                    tabIds: [...c.tabIds, liveCurrentRoot],
                    activeTabId: liveCurrentRoot,
                    activeThreadId: liveCurrentId,
                  }
                : c,
            );
            changed = true;
            if (!untrack(pinnedTabSet).has(liveCurrentRoot)) {
              expandedProjectKey = gNow.projectKeyByRootId.get(liveCurrentRoot) ?? null;
            }
          }
          syncedCurrentId = liveCurrentId;
        }

        // 若删会话导致某非唯一列完全变空，自动塌缩（新会话永远全屏，严禁留空白分屏列）
        if (nextCols.length > 1) {
          const nonEmpty = nextCols.filter(
            (c) =>
              c.tabIds.length > 0 ||
              (!!c.activeThreadId &&
                (c.activeThreadId === liveCurrentId || pendingThreadColumns.has(c.activeThreadId))),
          );
          if (nonEmpty.length !== nextCols.length && nonEmpty.length > 0) {
            nextCols = normalizeColumnSizes(nonEmpty);
            changed = true;
          }
        }

        if (!nextCols.some((c) => c.id === nextFocused)) {
          nextFocused = nextCols[0].id;
          changed = true;
        }

        if (changed) {
          setPaneState({ columns: nextCols, focusedColumnId: nextFocused });
        }
        if (expandedProjectKey) {
          expandTabGroup(expandedProjectKey);
        }

        const existingPinned = untrack(pinnedTabIds);
        const nextPinned = existingPinned.filter((id) => seenAll.has(id));
        if (!arraysEqual(existingPinned, nextPinned)) {
          setPinnedTabIds(nextPinned);
        }

        const existingClosed = untrack(closedTabIds);
        const nextClosed = existingClosed.filter((id) => byId.has(id) && !seenAll.has(id));
        if (!arraysEqual(existingClosed, nextClosed)) {
          setClosedTabIds(nextClosed);
        }
      });
    },
  );

  // 2. 将所有分屏列当前可见的 threadId 实时同步给 store 与 Rust 后端（支持多屏并发流式推送）
  createEffect(
    () => {
      const ready = threadsLoaded() || state.threads.length > 0;
      const inSplitWorkbench = state.view === "home" && Boolean(state.currentId);
      const focusedId = focusedColumnId();
      const cols = paneColumns();
      const ids = inSplitWorkbench
        ? cols
            .map((c) => c.activeThreadId)
            .filter((id): id is string => !!id && !isPendingThreadId(id))
        : [];
      const focusedThreadId = inSplitWorkbench
        ? (cols.find((c) => c.id === focusedId)?.activeThreadId ?? null)
        : null;
      return { ready, ids, focusedThreadId };
    },
    ({ ready, ids, focusedThreadId }) => {
      if (!ready) return;
      syncVisiblePaneThreads(ids, focusedThreadId);
    },
  );

  // 3. 持久化分屏列配置及本地标签、分组与收藏项目偏好。
  createEffect(paneState, (ps) => {
    if (untrack(hostWindowTabs)) return;
    const cleanCols = ps.columns.map((c) => ({
      ...c,
      activeThreadId: c.activeThreadId && !isPendingThreadId(c.activeThreadId) ? c.activeThreadId : null,
    }));
    scheduleStorageWrite(
      PANE_COLUMNS_STORAGE_KEY,
      JSON.stringify({ columns: cleanCols, focusedColumnId: ps.focusedColumnId }),
    );
  });
  createEffect(openTabIds, (ids) => writeStringList(OPEN_TABS_KEY, ids));
  createEffect(pinnedTabIds, (ids) => writeStringList(PINNED_TABS_KEY, ids));
  createEffect(closedTabIds, (ids) => writeStringList(CLOSED_TABS_KEY, ids));
  createEffect(collapsedTabGroups, (keys) => writeStringList(COLLAPSED_GROUPS_KEY, keys));
  createEffect(tabGroupOrder, (keys) => writeStringList(GROUP_ORDER_KEY, keys));
  createEffect(favoriteProjects, (items) => writeStringList(FAVORITE_PROJECTS_KEY, items));
});
