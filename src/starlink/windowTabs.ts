import type { TerminalMenuMode, ThreadMeta } from "../types";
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
  canResumeTerminal?: boolean;
  editSession?: string;
  personalBots?: number;
  personalBotIndex?: boolean;
  personalBotCreateGrants?: boolean;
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
  return snapshot === unsupported ||
    (!!snapshot?.revision && !snapshot.editSession && !isHostWindowThread(threadId));
}

interface WindowReader {
  target: () => string;
  read: () => Promise<WindowTabs | null>;
  close: (tab: CloseRequest) => Promise<void>;
  edit: (tab: EditRequest) => Promise<void>;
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
    previous && previous.source === snapshot.source && previous.editSession === snapshot.editSession && previous.revision >= snapshot.revision ? previous : snapshot);
}

/** Only a managed CLI with an existing host-owned identity can resume on selection.
 * A command shell (even an empty one) would be a new process, not a resumable conversation. */
export function savedCli(meta?: ThreadMeta) {
  if (!meta?.terminalThread || meta.subagent || meta.roamingRole === "guest") return;
  const cfg = meta.terminalConfig;
  if (!cfg) return;
  const mode = cfg.mode;
  if (mode !== "antigravity" && mode !== "codex" && mode !== "devin") return;
  const account = mode === "antigravity" ? cfg.agyAccountId : mode === "codex" ? cfg.codexAccountId : null;
  const binding = mode === "antigravity" ? meta.agyConversationId : mode === "codex" ? meta.codexSessionId : meta.devinSessionId;
  if (!binding?.trim() || (mode !== "devin" && !account?.trim())) return;
  return {mode, binding, account};
}

type CloseRequest = Pick<WindowTabs, "window" | "source" | "revision"> & Pick<WindowTab, "rootId" | "threadId">;

type TabAction = { kind: "resumeTerminal"; mode: TerminalMenuMode; binding: string | null } |
  { kind: "open" } | { kind: "close" } | { kind: "pin"; pinned: boolean } |
  { kind: "move"; anchor: string; after: boolean };
type EditRequest = CloseRequest & { session: string; sequence: number; action: TabAction };

export function hostTabSession() {
  const snapshot = hostWindowTabs();
  return snapshot?.revision && snapshotTarget === hostWindowTarget() ? snapshot.editSession : undefined;
}

let sequence = 0;
let edits = Promise.resolve();
const opening = new Map<string, Promise<void>>();

// Serialize edits from one viewer. Never replay after a timeout or carry a
// queued action into another connection. A snapshot alone drives the strip.
export function editHostTab(snapshot: WindowTabs, rootId: string, threadId: string, action: TabAction, stillSelected?: () => boolean) {
  const connection = reader;
  const session = snapshot.editSession;
  const run = async () => {
    const current = hostWindowTabs();
    if (stillSelected && !stillSelected()) return;
    if (!connection || reader !== connection || !snapshotTarget || connection.target() !== snapshotTarget ||
        !current || current.source !== snapshot.source || current.editSession !== session ||
        (current !== snapshot && action.kind !== "open")) {
      throw new Error("目标标签已变化，请重新选择");
    }
    if (action.kind === "open" && current.tabs.some(t => t.rootId === rootId)) return;
    const { window, source, revision } = current;
    const tab = { window, source, revision, rootId, threadId };
    try {
      if (session) await connection.edit({ ...tab, session, sequence: ++sequence, action });
      else if (action.kind === "close" && current.canClose === true) await connection.close(tab);
      else throw new Error("目标机不支持修改窗口标签");
    } finally {
      if (reader === connection && hostWindowTabs()?.editSession === session) await refreshHostWindowTabs();
    }
  };
  const task = edits.then(run);
  edits = task.catch(() => {});
  return task;
}

export function requestHostTabOpen(rootId: string, threadId: string, session: string | undefined) {
  const snapshot = hostWindowTabs();
  if (!snapshot || snapshot.tabs.some(t => t.rootId === rootId)) return Promise.resolve();
  if (!session || snapshot.editSession !== session || session !== hostTabSession()) {
    return Promise.reject(new Error("当前仅查看会话，未添加到目标机标签"));
  }
  const key = JSON.stringify([session, rootId]);
  const pending = opening.get(key);
  if (pending) return pending;
  const request = editHostTab(snapshot, rootId, threadId, { kind: "open" }).finally(() => opening.delete(key));
  opening.set(key, request);
  return request;
}

export async function requestHostTabClose(snapshot: WindowTabs, rootId: string) {
  const tab = snapshot.tabs.find(t => t.rootId === rootId);
  if (snapshot !== hostWindowTabs() || snapshot.canClose !== true || !tab || tab.pinned) {
    throw new Error("目标标签已变化，请重新选择");
  }
  return editHostTab(snapshot, rootId, tab.threadId, { kind: "close" });
}

// A forwarded event is only a wake-up. Refresh missing metadata before
// claiming the one-shot command from the local main window.
export function listenForTabEdits(prepare: (tab: EditRequest) => Promise<void>,
  apply: (tab: EditRequest) => Promise<string | null>) {
  return listen<string>("window-tabs:edit-request", async ({ payload: id }) => {
    const claim = (inspect: boolean) => invoke<EditRequest>("starlink_claim_tab_edit", { id, inspect }).catch(() => null);
    const preview = await claim(true);
    if (!preview) return;
    const ready = await prepare(preview).then(() => true, () => false);
    const tab = await claim(false);
    if (!tab) return;
    const error = ready ? await apply(tab).catch(() => "无法修改目标标签，请检查目标电脑") : "无法读取目标会话";
    await invoke("starlink_finish_tab_edit", { id, error }).catch(() => {});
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
