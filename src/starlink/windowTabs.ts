import { createSignal } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";

export interface WindowTab {
  rootId: string;
  threadId: string;
  pinned: boolean;
}

interface WindowTabs {
  version: 1;
  canClose?: boolean;
  window: "main";
  source: string;
  revision: number;
  current: string | null;
  tabs: WindowTab[];
}

function validSnapshot(value: WindowTabs): boolean {
  if (value?.version !== 1 || value.window !== "main" || typeof value.source !== "string" || !value.source ||
      !Number.isSafeInteger(value.revision) || value.revision < 0 || !Array.isArray(value.tabs)) return false;
  const seen = new Set<string>();
  for (const tab of value.tabs) {
    if (typeof tab?.rootId !== "string" || !tab.rootId || seen.has(tab.rootId) ||
        typeof tab.threadId !== "string" || !tab.threadId || typeof tab.pinned !== "boolean") return false;
    seen.add(tab.rootId);
  }
  return value.current === null || value.tabs.some(t => t.threadId === value.current);
}

// A paired page owns its selection, never the window's set of open tabs.
// Only standalone Nova uses local panes. A connected client never restores
// its own open-tab list, including while the Host is unavailable.
const [hostWindowTabs, setHostWindowTabs] = createSignal<WindowTabs | null>(null);
export { hostWindowTabs };

// Do not let a slow first read hydrate a stale phone layout. revision 0
// also covers a desktop that is still restoring its main window.
const waiting: WindowTabs = { version: 1, window: "main", source: "", revision: 0, current: null, tabs: [] };
const unsupported = { ...waiting };
const unavailable = { ...waiting };
export function hostWindowTabsNotice(): string {
  const snapshot = hostWindowTabs();
  if (!snapshot || snapshot.revision) return "";
  if (snapshot === unsupported) return "目标机未提供窗口标签";
  if (snapshot === unavailable) return "无法读取目标机标签";
  return "正在读取目标机标签";
}

export function isHostWindowThread(threadId: string): boolean {
  return !!hostWindowTabs()?.tabs.some(t => t.threadId === threadId || t.rootId === threadId);
}

// Standalone/headless history retains its explicit launch action. A
// pending/failed window read cannot make a mirrored tab launchable.
export function canStartHistoryTerminal(threadId: string): boolean {
  const snapshot = hostWindowTabs();
  return snapshot === unsupported || (!!snapshot?.revision && !isHostWindowThread(threadId));
}

interface WindowReader {
  target: () => string;
  read: () => Promise<WindowTabs | null>;
  close: (tab: CloseRequest) => Promise<void>;
}
let reader: WindowReader | undefined;
let readGeneration = 0;
let snapshotTarget = "";

export function hostWindowTarget(): string {
  return reader?.target() ?? "";
}

export function clearHostWindowTabs() {
  reader = undefined;
  readGeneration++;
  // Logout reloads the document. Keep local writes suppressed until then.
  if (hostWindowTabs()) setHostWindowTabs(waiting);
}

export async function initHostWindowTabs(connection: WindowReader) {
  reader = connection;
  setHostWindowTabs(waiting);
  let timer: number | undefined;
  try {
    await Promise.race([
      refreshHostWindowTabs(),
      new Promise<void>(resolve => { timer = window.setTimeout(resolve, 1500); }),
    ]);
  } finally {
    clearTimeout(timer);
    if (reader === connection && hostWindowTabs() === waiting) setHostWindowTabs(unavailable);
  }
}

export async function refreshHostWindowTabs() {
  const connection = reader;
  const target = connection?.target();
  if (!connection || !target) return;
  const generation = ++readGeneration;
  const snapshot = await connection.read().catch(() => undefined);
  if (generation !== readGeneration || target !== connection.target()) return;
  if (!snapshot || !validSnapshot(snapshot)) {
    setHostWindowTabs(snapshot === null ? unsupported : unavailable);
    return;
  }
  snapshotTarget = target;
  setHostWindowTabs(previous =>
    previous && previous.source === snapshot.source && previous.revision >= snapshot.revision ? previous : snapshot);
}

type CloseRequest = Pick<WindowTabs, "window" | "source" | "revision"> & Pick<WindowTab, "rootId" | "threadId">;

export async function requestHostTabClose(snapshot: WindowTabs, rootId: string) {
  const tab = snapshot.tabs.find(t => t.rootId === rootId);
  const connection = reader;
  if (!connection || !snapshotTarget || connection.target() !== snapshotTarget ||
      snapshot !== hostWindowTabs() || snapshot.canClose !== true || !tab || tab.pinned) {
    throw new Error("目标标签已变化，请重新选择");
  }
  const { window, source, revision } = snapshot;
  try {
    await connection.close({ window, source, revision, rootId, threadId: tab.threadId });
  } finally {
    // Never optimistically remove a row. Re-read even if an acknowledgement was lost.
    if (reader === connection) await refreshHostWindowTabs();
  }
}

// A forwarded event alone cannot authorize a close. Fetch the one-shot
// request from the local main WebView's command, never from the event.
export function listenForTabClose(close: (tab: CloseRequest) => Promise<string | null>) {
  return listen<string>("window-tabs:close-request", async ({ payload: id }) => {
    const tab = await invoke<CloseRequest>("starlink_claim_tab_close", { id }).catch(() => null);
    if (!tab) return;
    const error = await close(tab).catch(() => "无法关闭目标标签，请在目标电脑检查");
    await invoke("starlink_finish_tab_close", { id, error }).catch(() => {});
  });
}

// Serialise local IPC writes. A slow publish must never win over a newer
// layout. Only the main desktop calls this after it finishes restoration.
type Layout = Pick<WindowTabs, "tabs" | "current">;
let pending: Layout | undefined;
let publishing = false;
let lastPublished: Layout | undefined;
export async function publishWindowTabs(layout: Layout | undefined) {
  if (!layout) lastPublished = undefined;
  pending = layout;
  if (publishing) return;
  publishing = true;
  try {
    while (pending) {
      const latest = pending;
      pending = undefined;
      const previous = lastPublished;
      if (previous && previous.current === latest.current && previous.tabs.length === latest.tabs.length &&
          previous.tabs.every((t, i) => t.rootId === latest.tabs[i].rootId &&
            t.threadId === latest.tabs[i].threadId && t.pinned === latest.tabs[i].pinned)) continue;
      lastPublished = latest;
      try {
        await invoke("starlink_publish_window_tabs", latest);
      } catch (error) {
        lastPublished = undefined;
        console.warn("无法更新 Starlink 主窗口标签", error);
      }
    }
  } finally {
    publishing = false;
  }
}
