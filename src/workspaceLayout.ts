import { createEffect, createSignal, createStore } from "solid-js";

export type WorkspaceMode = 'layout' | 'files' | 'artifacts' | 'git' | 'browser' | 'context' | 'memory';
export const defaultWorkspaceLayout = { open: false, widthRatio: null as number | null, minimap: true, softWrap: true, mode: 'files' as WorkspaceMode };
/** 全局偏好（后端口径）：不含按会话记的 open。 */
export type WorkspaceLayoutPrefs = Pick<typeof defaultWorkspaceLayout, 'widthRatio' | 'minimap' | 'softWrap' | 'mode'>;
const key = 'fd:workspaceLayout';
const isMode = (value: unknown): value is WorkspaceMode => value === 'layout' || value === 'files' || value === 'artifacts' || value === 'git' || value === 'browser' || value === 'context' || value === 'memory';
function validated(value: Partial<typeof defaultWorkspaceLayout>): typeof defaultWorkspaceLayout {
  return {
    open: value.open === true,
    widthRatio: typeof value.widthRatio === 'number' && Number.isFinite(value.widthRatio) && value.widthRatio > 0 && value.widthRatio <= .7 ? value.widthRatio : null,
    minimap: value.minimap !== false,
    softWrap: value.softWrap !== false,
    mode: isMode(value.mode) ? value.mode : 'files',
  };
}
let initial = defaultWorkspaceLayout;
try {
  // 开合按会话记（syncWorkspaceOpen），不跨会话或重启保存；其余是全局偏好。
  initial = { ...validated(JSON.parse(localStorage.getItem(key) ?? 'null') ?? {}), open: false };
} catch { /* 存储不可用或损坏时使用默认布局。 */ }
export const [workspaceLayout, updateWorkspaceLayout] = createStore(initial);

/** 全局偏好写回后端的通道（由 store 注册，保持本文件零 Tauri 依赖）。 */
let persistPrefs: ((prefs: WorkspaceLayoutPrefs) => void) | null = null;
export function registerWorkspaceLayoutPersist(fn: ((prefs: WorkspaceLayoutPrefs) => void) | null) {
  persistPrefs = fn;
}

function prefsOf(layout: typeof defaultWorkspaceLayout): WorkspaceLayoutPrefs {
  return { widthRatio: layout.widthRatio, minimap: layout.minimap, softWrap: layout.softWrap, mode: layout.mode };
}

/** 当前全局偏好（初始化迁移到 settings.json 用）。 */
export function getWorkspaceLayoutPrefs(): WorkspaceLayoutPrefs {
  return prefsOf(workspaceLayout);
}

/**
 * 应用来自后端的偏好（含对端 Starlink）。
 * 保留本窗口的 open：开合按会话记，不能因为同步而被顶开或关闭；
 * 刻意不调 persist 回调——否则会形成 A→B→A 的回环。
 */
export function applyWorkspaceLayoutFromBackend(prefs: Partial<WorkspaceLayoutPrefs> | null | undefined) {
  if (!prefs) return;
  const next = validated({ ...workspaceLayout, ...prefs });
  updateWorkspaceLayout(draft => {
    draft.widthRatio = next.widthRatio;
    draft.minimap = next.minimap;
    draft.softWrap = next.softWrap;
    draft.mode = next.mode;
    try { localStorage.setItem(key, JSON.stringify({ ...next, open: false })); } catch { /* 本次窗口内仍然生效。 */ }
  });
}

export function setWorkspaceLayout(patch: Partial<typeof defaultWorkspaceLayout>) {
  let changedPrefs: WorkspaceLayoutPrefs | null = null;
  updateWorkspaceLayout(draft => {
    const next = validated({ ...draft, ...patch });
    const before = prefsOf(draft);
    Object.assign(draft, next);
    try { localStorage.setItem(key, JSON.stringify({ ...next, open: false })); } catch { /* 本次窗口内仍然生效。 */ }
    // 只同步全局偏好：改 open（开关侧栏、切会话）不打扰后端。
    const after = prefsOf(next);
    if (before.widthRatio !== after.widthRatio || before.minimap !== after.minimap
      || before.softWrap !== after.softWrap || before.mode !== after.mode) changedPrefs = after;
  });
  if (changedPrefs) persistPrefs?.(changedPrefs);
}

/** 侧栏开合按会话记：单列模式按会话记住开合；多分屏模式下切换焦点列保持右侧栏开合稳定，仅切换内部归属内容（零抖动）。 */
const opens = new Map<string, boolean>();
const pendingBrowsers = new Set<string>();
let shownThread: string | null = null;
export function syncWorkspaceOpen(threadId: string | null, preserveOpenAcrossFocus = false) {
  if (threadId === shownThread) return;
  if (shownThread) {
    // ponytail: 只记最近 64 个会话的开合，更早的会话下次重新点开。
    if (opens.size > 64) opens.clear();
    opens.set(shownThread, workspaceLayout.open);
  }
  shownThread = threadId;
  if (threadId) {
    const browser = pendingBrowsers.delete(threadId);
    if (preserveOpenAcrossFocus) {
      if (browser) setWorkspaceLayout({ open: true, mode: "browser" });
      return;
    }
    setWorkspaceLayout({ open: browser || opens.get(threadId) === true, ...(browser ? { mode: "browser" } : {}) });
  }
}

export function openWorkspaceBrowser(threadId: string, currentId: string | null) {
  syncWorkspaceOpen(currentId);
  if (threadId === currentId) setWorkspaceLayout({ open: true, mode: "browser" });
  else {
    // shortcut: 后台通知超过 64 个时清空；需要严格保序时改为 LRU。
    if (pendingBrowsers.size >= 64) pendingBrowsers.clear();
    pendingBrowsers.add(threadId);
  }
}

export function clearPendingWorkspaceBrowsers() {
  pendingBrowsers.clear();
}
