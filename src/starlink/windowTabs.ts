import { createSignal } from "solid-js";
import { invoke } from "@tauri-apps/api/core";

export interface WindowTab {
  rootId: string;
  threadId: string;
  pinned: boolean;
}

interface WindowTabs {
  version: 1;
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

interface WindowReader {
  target: () => string;
  read: () => Promise<WindowTabs | null>;
}
let reader: WindowReader | undefined;
let readGeneration = 0;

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
  setHostWindowTabs(previous =>
    previous && previous.source === snapshot.source && previous.revision >= snapshot.revision ? previous : snapshot);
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
