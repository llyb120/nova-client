import { createEffect, createMemo, createRoot, createSignal, untrack } from "solid-js";
import { api } from "./ipc";
import { holdPromptQueue, queuedPrompts } from "./promptQueue";
import {
  closeThread,
  lastUsed,
  openThread,
  restoreSettled,
  setState,
  setView,
  showToast,
  state,
  threadsLoaded,
} from "./store";
import { holdTerminalPromptQueue, terminalQueuedPrompts } from "./terminalPromptQueue";
import {
  dispatchRemoteTerminalCancel,
  getTerminalGroup,
  sendTerminalCancel,
} from "./terminalSessions";
import { chainGroupAnchor, latestFireStage } from "./threadDisplay";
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
export type AllSessionsTab = "all" | "open" | "running" | "unread" | "closed";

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
const [openTabIds, setOpenTabIds] = createSignal<string[]>(readStringList(OPEN_TABS_KEY));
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

const pinnedTabSet = createRoot(() => createMemo(() => new Set(pinnedTabIds())));
const collapsedGroupSet = createRoot(() => createMemo(() => new Set(collapsedTabGroups())));

/** 规范化已打开根标签 ID 列表：当在已打开的标签间切换时保持原数组引用，彻底避免重算标签组和重建 DOM。 */
const effectiveOpenTabIds = createRoot(() =>
  createMemo<string[]>((prev) => {
    const { rootIdById } = threadGraph();
    const normalized: string[] = [];
    const seen = new Set<string>();
    for (const id of openTabIds()) {
      const rootId = rootIdById.get(id);
      if (rootId && !seen.has(rootId)) {
        seen.add(rootId);
        normalized.push(rootId);
      }
    }
    const currentId = state.currentId;
    if (currentId) {
      const currentRoot = rootIdById.get(currentId);
      if (currentRoot && !seen.has(currentRoot)) {
        seen.add(currentRoot);
        normalized.push(currentRoot);
      }
    }
    return prev && arraysEqual(prev, normalized) ? prev : normalized;
  }),
);

/**
 * Chrome 标签分组布局（同帧 O(N) 派生）：
 * 1) 固定标签排在最左（不归入项目分组，与 Chrome 行为一致）
 * 2) 普通标签自动按所属项目归组，分组顺序按 tabGroupOrder 稳定排列，组内保留拖拽/打开顺序
 * 3) orderedOpenTabIds 与视觉从左到右顺序严格一致；切换已打开标签时不重算此 memo，实现零 DOM 重建
 */
const derivedTabLayout = createRoot(() =>
  createMemo(() => {
    const { byId, projectKeyByRootId } = threadGraph();
    const normalized = effectiveOpenTabIds();
    const pSet = pinnedTabSet();
    const pinnedIds: string[] = [];
    const pinnedTabs: ThreadMeta[] = [];
    const groupedIdsMap = new Map<string, string[]>();
    const groupedTabsMap = new Map<string, ThreadMeta[]>();

    for (const id of normalized) {
      const thread = byId.get(id);
      if (!thread) continue;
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

    // 按持久化分组顺序排列；新出现的项目依次追加在末尾。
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
  }),
);

/** 稳定引用的原始字符串键数组，供 <For> 复用每个分组与标签的 DOM 节点（零销毁重建）。 */
const stableOpenTabGroupKeys = createRoot(() =>
  createMemo<string[]>((prev) => {
    const next = derivedTabLayout().groupKeys;
    return prev && arraysEqual(prev, next) ? prev : next;
  }),
);

const stablePinnedOpenTabIds = createRoot(() =>
  createMemo<string[]>((prev) => {
    const next = derivedTabLayout().pinnedIds;
    return prev && arraysEqual(prev, next) ? prev : next;
  }),
);

export function openTabGroupKeys(): string[] {
  return stableOpenTabGroupKeys();
}

export function pinnedOpenTabIds(): string[] {
  return stablePinnedOpenTabIds();
}

export function tabIdsInGroup(groupKey: string): string[] {
  return derivedTabLayout().groupedIdsMap.get(groupKey) ?? EMPTY_STRINGS;
}

export function orderedOpenTabIds(): string[] {
  return derivedTabLayout().orderedIds;
}

export function pinnedOpenTabs(): ThreadMeta[] {
  return derivedTabLayout().pinnedTabs;
}

export function openTabGroups(): OpenTabGroup[] {
  const layout = derivedTabLayout();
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
export function reorderTabGroups(dragKey: string, targetKey: string, placeAfter = false): void {
  if (dragKey === targetKey) return;
  const currentKeys = openTabGroups().map((g) => g.key);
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

/** 关闭整个项目分组下的全部非固定标签（后台任务继续运行，可按 Ctrl+Shift+T 恢复）。 */
export async function closeTabGroup(projectKey: string): Promise<void> {
  const group = openTabGroups().find((g) => g.key === projectKey);
  if (!group || group.tabs.length === 0) return;
  const ordered = orderedOpenTabIds();
  const toClose = group.tabs.map((t) => t.id);
  const toCloseSet = new Set(toClose);
  const active = activeTabRootId();
  const wasActiveInGroup = !!active && toCloseSet.has(active);

  // 找该分组右侧或左侧最近的未关闭标签作为落脚点。
  const firstIdx = ordered.findIndex((id) => toCloseSet.has(id));
  const lastIdx = ordered.reduce((acc, id, idx) => (toCloseSet.has(id) ? idx : acc), -1);
  const nextId =
    ordered.slice(lastIdx + 1).find((id) => !toCloseSet.has(id)) ??
    [...ordered.slice(0, Math.max(0, firstIdx))].reverse().find((id) => !toCloseSet.has(id)) ??
    null;

  setOpenTabIds((prev) => prev.filter((id) => !toCloseSet.has(id)));
  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  setCollapsedTabGroups((prev) => prev.filter((k) => k !== projectKey));

  if (!wasActiveInGroup) return;
  if (nextId && visibleThreadsList().some((t) => t.id === nextId)) {
    await activateTab(nextId);
  } else {
    closeThread();
    setView("home");
  }
}

/** 仅保留指定项目分组，关闭其它所有分组的非固定标签。 */
export async function closeOtherTabGroups(keepProjectKey: string): Promise<void> {
  const otherGroups = openTabGroups().filter((g) => g.key !== keepProjectKey);
  const toClose = otherGroups.flatMap((g) => g.tabs.map((t) => t.id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  const active = activeTabRootId();
  setOpenTabIds((prev) => prev.filter((id) => !toCloseSet.has(id)));
  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  if (active && toCloseSet.has(active)) {
    const keepGroup = openTabGroups().find((g) => g.key === keepProjectKey);
    const fallbackId = keepGroup?.tabs[0]?.id;
    if (fallbackId) await activateTab(fallbackId);
  }
}

export function isTabPinned(rootId: string): boolean {
  return pinnedTabSet().has(rootId);
}

export function isTabOpen(rootId: string): boolean {
  return derivedTabLayout().openSet.has(rootId);
}

export function resolveRootId(threadId: string | null | undefined): string | null {
  if (!threadId) return null;
  return threadGraph().rootIdById.get(threadId) ?? null;
}

const activeTabRootIdMemo = createRoot(() =>
  createMemo(() => resolveRootId(state.currentId)),
);

export function activeTabRootId(): string | null {
  return activeTabRootIdMemo();
}

export function ensureTabOpen(threadId: string): string | null {
  const rootId = resolveRootId(threadId) ?? threadId;
  setOpenTabIds((prev) => (prev.includes(rootId) ? prev : [...prev, rootId]));
  setClosedTabIds((prev) => (prev.includes(rootId) ? prev.filter((id) => id !== rootId) : prev));
  return rootId;
}

export async function activateTab(
  threadId: string,
  options?: { exactThread?: boolean; closeOverlay?: boolean },
): Promise<void> {
  const visible = visibleThreadsList();
  const targetMeta = visible.find((t) => t.id === threadId);
  if (!targetMeta) return;
  const root = chainGroupAnchor(visible, targetMeta);
  ensureTabOpen(root.id);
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
  const resolved = options?.exactThread
    ? targetMeta
    : latestFireStage(
        state.threads,
        root,
        (id) => !!state.running[id],
        (id) => state.unreadTurns[id] ?? 0,
        "running",
      ) ?? targetMeta;
  await openThread(resolved.id);
}

export async function closeTab(
  rootId: string,
  options?: { force?: boolean },
): Promise<boolean> {
  if (!options?.force && isTabPinned(rootId)) {
    showToast("该标签已固定，右键或点击图钉取消固定后再关闭");
    return false;
  }
  const ordered = orderedOpenTabIds();
  const index = ordered.indexOf(rootId);
  if (index === -1) return false;
  const nextId = ordered[index + 1] ?? ordered[index - 1] ?? null;
  const wasActive = activeTabRootId() === rootId;

  setOpenTabIds((prev) => prev.filter((id) => id !== rootId));
  if (options?.force) {
    setPinnedTabIds((prev) => prev.filter((id) => id !== rootId));
  }
  setClosedTabIds((prev) => [rootId, ...prev.filter((id) => id !== rootId)].slice(0, MAX_CLOSED_HISTORY));

  if (!wasActive) return true;
  if (nextId && visibleThreadsList().some((t) => t.id === nextId)) {
    await activateTab(nextId);
  } else {
    closeThread();
    setView("home");
  }
  return true;
}

export async function closeOtherTabs(keepRootId: string): Promise<void> {
  const ordered = orderedOpenTabIds();
  const pinnedSet = new Set(pinnedTabIds());
  const toClose = ordered.filter((id) => id !== keepRootId && !pinnedSet.has(id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  setOpenTabIds((prev) => prev.filter((id) => !toCloseSet.has(id)));
  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  if (activeTabRootId() && toCloseSet.has(activeTabRootId()!)) {
    await activateTab(keepRootId);
  }
}

export async function closeTabsToRight(anchorRootId: string): Promise<void> {
  const ordered = orderedOpenTabIds();
  const anchorIndex = ordered.indexOf(anchorRootId);
  if (anchorIndex === -1) return;
  const pinnedSet = new Set(pinnedTabIds());
  const toClose = ordered.slice(anchorIndex + 1).filter((id) => !pinnedSet.has(id));
  if (toClose.length === 0) return;
  const toCloseSet = new Set(toClose);
  setOpenTabIds((prev) => prev.filter((id) => !toCloseSet.has(id)));
  setClosedTabIds((prev) =>
    [...toClose.reverse(), ...prev.filter((id) => !toCloseSet.has(id))].slice(0, MAX_CLOSED_HISTORY),
  );
  if (activeTabRootId() && toCloseSet.has(activeTabRootId()!)) {
    await activateTab(anchorRootId);
  }
}

export function togglePinTab(rootId: string): void {
  ensureTabOpen(rootId);
  setPinnedTabIds((prev) =>
    prev.includes(rootId) ? prev.filter((id) => id !== rootId) : [...prev, rootId],
  );
}

/** Chrome 风格拖拽重排：固定区内部重排；普通标签在所属项目分组内重排（跨组拖到其它组时顺带调整整个分组顺序）。 */
export function reorderTabs(dragId: string, targetId: string, placeAfter = false): void {
  if (dragId === targetId) return;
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
        reorderTabGroups(dragKey, targetKey, placeAfter);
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

  setOpenTabIds(moveIn);
  if (dragPinned) {
    setPinnedTabIds(moveIn);
  }
}

export async function reopenLastClosedTab(): Promise<boolean> {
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
  await activateTab(targetId);
  return true;
}

export async function switchTabRelative(delta: 1 | -1): Promise<void> {
  const ordered = orderedOpenTabIds();
  if (ordered.length === 0) return;
  const active = activeTabRootId();
  const idx = active ? ordered.indexOf(active) : -1;
  let nextIdx: number;
  if (idx === -1) {
    nextIdx = delta > 0 ? 0 : ordered.length - 1;
  } else {
    nextIdx = (idx + delta + ordered.length) % ordered.length;
  }
  await activateTab(ordered[nextIdx]);
}

export async function switchTabByIndex(oneBasedIndex: number): Promise<void> {
  const ordered = orderedOpenTabIds();
  if (ordered.length === 0 || oneBasedIndex < 1) return;
  // Chrome 习惯：9 在标签多于 9 个时跳到最后一个标签，否则跳第 9 个（如果存在）。
  const targetIdx =
    oneBasedIndex === 9 && ordered.length > 9
      ? ordered.length - 1
      : oneBasedIndex - 1;
  if (targetIdx < 0 || targetIdx >= ordered.length) return;
  await activateTab(ordered[targetIdx]);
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

/** 切到首页新建会话并预选指定项目（保留上次使用的模型与模式）。 */
export function openNewSessionForProject(cwd: string): void {
  const normalized = normalizeProjectPath(cwd);
  const agentKind = lastUsed.agentKind();
  setState((s) => {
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

// ===== Global reactive synchronizers =====
createRoot(() => {
  // 1. 异步落盘同步：严格等待线程列表加载完成后再做清理，绝不在启动空列表阶段误清空已记住的标签页！
  createEffect(
    () => {
      const g = threadGraph();
      const ready = threadsLoaded() || g.visible.length > 0;
      const settled = restoreSettled();
      const currentId = state.currentId;
      const currentRoot = currentId ? (g.rootIdById.get(currentId) ?? null) : null;
      return { ready, settled, byId: g.byId, rootIdById: g.rootIdById, currentId, currentRoot };
    },
    ({ ready, settled, byId, rootIdById, currentId, currentRoot }) => {
      if (!ready) return;
      // 启动恢复完成前不把空 currentId 写回存储，避免冲掉待恢复的上次激活标签。
      if (currentId || settled) {
        scheduleStorageWrite(ACTIVE_TAB_KEY, currentId ?? "");
      }
      queueMicrotask(() => {
        const existingOpen = untrack(openTabIds);
        const normalizedOpen: string[] = [];
        const seen = new Set<string>();
        for (const id of existingOpen) {
          const rootId = rootIdById.get(id);
          if (rootId && !seen.has(rootId)) {
            seen.add(rootId);
            normalizedOpen.push(rootId);
          }
        }
        if (currentRoot && !seen.has(currentRoot)) {
          seen.add(currentRoot);
          normalizedOpen.push(currentRoot);
        }
        if (!arraysEqual(existingOpen, normalizedOpen)) {
          setOpenTabIds(normalizedOpen);
        }

        const existingPinned = untrack(pinnedTabIds);
        const nextPinned = existingPinned.filter((id) => seen.has(id));
        if (!arraysEqual(existingPinned, nextPinned)) {
          setPinnedTabIds(nextPinned);
        }

        const existingClosed = untrack(closedTabIds);
        const nextClosed = existingClosed.filter((id) => byId.has(id) && !seen.has(id));
        if (!arraysEqual(existingClosed, nextClosed)) {
          setClosedTabIds(nextClosed);
        }
      });
    },
  );

  // 2. 持久化本地标签、分组与收藏项目偏好。
  createEffect(openTabIds, (ids) => writeStringList(OPEN_TABS_KEY, ids));
  createEffect(pinnedTabIds, (ids) => writeStringList(PINNED_TABS_KEY, ids));
  createEffect(closedTabIds, (ids) => writeStringList(CLOSED_TABS_KEY, ids));
  createEffect(collapsedTabGroups, (keys) => writeStringList(COLLAPSED_GROUPS_KEY, keys));
  createEffect(tabGroupOrder, (keys) => writeStringList(GROUP_ORDER_KEY, keys));
  createEffect(favoriteProjects, (items) => writeStringList(FAVORITE_PROJECTS_KEY, items));
});
