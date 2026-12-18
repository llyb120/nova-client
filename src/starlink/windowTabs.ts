import { createSignal } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { webStarlinkClient } from "./webClient";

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
// null means a headless/older Host, which has no desktop to follow.
const [hostWindowTabs, setHostWindowTabs] = createSignal<WindowTabs | null>(null);
export { hostWindowTabs };

// Do not let a slow first read hydrate a stale phone layout. revision 0
// also covers a desktop that is still restoring its main window.
const waiting: WindowTabs = { version: 1, window: "main", source: "", revision: 0, current: null, tabs: [] };
let readGeneration = 0;

export function clearHostWindowTabs() {
  readGeneration++;
  // Logout reloads the document. Keep local writes suppressed until then.
  if (hostWindowTabs()) setHostWindowTabs(waiting);
}

export async function initHostWindowTabs() {
  setHostWindowTabs(waiting);
  let timer: number | undefined;
  try {
    await Promise.race([
      refreshHostWindowTabs(),
      new Promise<void>(resolve => { timer = window.setTimeout(resolve, 1500); }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

export async function refreshHostWindowTabs() {
  const target = webStarlinkClient.getStatus().targetId;
  if (!target || !webStarlinkClient.isConnected()) return;
  const generation = ++readGeneration;
  const snapshot = await webStarlinkClient.invoke<WindowTabs | null>("get_host_window_tabs").catch(() => null);
  if (generation !== readGeneration || target !== webStarlinkClient.getStatus().targetId ||
      !webStarlinkClient.isConnected()) return;
  if (snapshot === null) {
    // Legacy and headless Hosts do not have a window. A transient error on
    // an already identified desktop must never enable local persistence.
    if (hostWindowTabs() === waiting) setHostWindowTabs(null);
    return;
  }
  if (!validSnapshot(snapshot)) return;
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
