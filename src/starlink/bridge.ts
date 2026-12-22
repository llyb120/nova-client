/**
 * Starlink 桥接层：A 机前端（桌面 Tauri 或纯浏览器/手机 PWA）透明操作 B 机后端。
 *
 * 这个模块**必须最先加载**（在 ./App 与 ./store 之前），因为要在任何应用代码读
 * localStorage / 注册事件监听之前把本地存储隔离好。
 *
 * 两种底层传输：
 *   - 桌面 Tauri：Rust `StarlinkClient` 拦截 invoke，通过本机事件转发 `starlink:remote-event` / `starlink:channel`。
 *   - 纯浏览器 / 手机 Web：直接由 `webStarlinkClient` 走浏览器 WebSocket 收发同协议帧，无需本机 Tauri 后端。
 */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { createSignal } from "solid-js";
import {
  clearWebStarlinkSession,
  deriveWebStarlinkBaseUrl,
  isCookieAuthWebHost,
  isTauriRuntime,
  isWebStarlinkMode,
  scrubLaunchTokenFromUrl,
  WEB_STORAGE_PREFIX,
} from "./env";
import { clearWebAssetCache, installWebAssetBridge } from "./webAssets";
import { clearHostWindowTabs, initHostWindowTabs, refreshHostWindowTabs } from "./windowTabs";
import { webStarlinkClient } from "./webClient";

export interface HostStatus {
  enabled: boolean;
  connected: boolean;
  clients: number;
  name: string;
  hasToken: boolean;
  lastError: string | null;
}

export interface StarlinkStatus {
  active: boolean;
  /** disconnected / connecting / connected / reconnecting */
  state: string;
  server: string;
  targetId: string;
  hostName: string;
  hostVersion: string;
  lastError: string | null;
  localRelayServer: string;
  localStarlinkServer: string;
  host: HostStatus;
}

const EMPTY_HOST: HostStatus = {
  enabled: false,
  connected: false,
  clients: 0,
  name: "",
  hasToken: false,
  lastError: null,
};

export const EMPTY_STATUS: StarlinkStatus = {
  active: false,
  state: "disconnected",
  server: "",
  targetId: "",
  hostName: "",
  hostVersion: "",
  lastError: null,
  localRelayServer: "",
  localStarlinkServer: "",
  host: EMPTY_HOST,
};

const [starlinkStatus, setStarlinkStatus] = createSignal<StarlinkStatus>(EMPTY_STATUS);
const [webAutoConnectError, setWebAutoConnectError] = createSignal<string | null>(null);
const [starlinkLivenessProbing, setStarlinkLivenessProbing] = createSignal(false);
const [starlinkPageFrozen, setStarlinkPageFrozen] = createSignal(false);
const [starlinkInitialSyncPending, setStarlinkInitialSyncPending] = createSignal(false);
const [starlinkResumeSyncCount, setStarlinkResumeSyncCount] = createSignal(0);
export { starlinkStatus, webAutoConnectError };

export function isStarlinkActive(): boolean {
  return starlinkStatus().active;
}

const reconnectHandlers = new Set<(sameTarget: boolean) => unknown>();
const foregroundResumedHandlers = new Set<() => unknown>();

let starlinkReloading = false;

const STARLINK_SYNC_GUARD_MAX_MS = 8_000;

/**
 * 登记一次 Starlink 断线重连 / 后台切回后的状态对账任务：
 * 对账完成前暂停自动队列投递，避免基于过期 running 状态误发后续消息。
 */
export function holdStarlinkResumeSync(work: Promise<unknown>, timeoutMs = STARLINK_SYNC_GUARD_MAX_MS): void {
  setStarlinkResumeSyncCount((n) => n + 1);
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    if (timer !== undefined) clearTimeout(timer);
    setStarlinkResumeSyncCount((n) => Math.max(0, n - 1));
  };
  const timer = setTimeout(release, Math.max(200, timeoutMs));
  void Promise.resolve(work).then(release, release);
}

function runWithResumeSyncBatch(run: () => void): void {
  setStarlinkResumeSyncCount((n) => n + 1);
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    setStarlinkResumeSyncCount((n) => Math.max(0, n - 1));
  };
  try {
    run();
  } finally {
    // 放行一个微任务，保证回调内同步或 microtask 登记的 holdStarlinkResumeSync 已递增计数。
    queueMicrotask(release);
  }
}

/** Web Starlink 首屏初始化完成（refreshThreads 返回）后解除启动期队列阻塞。 */
export function markStarlinkInitialSyncReady(): void {
  setStarlinkInitialSyncPending(false);
}

/**
 * 响应式闸门：当前是否允许队列自动向目标机投递消息。
 * 本地原生桌面模式恒为 true；Starlink 激活时，在断线重连、后台冻结、切回前台探活或状态对账期间返回 false。
 */
export function isStarlinkQueueDispatchReady(): boolean {
  const status = starlinkStatus();
  if (!status.active) return true;
  if (status.state !== "connected") return false;
  if (starlinkInitialSyncPending()) return false;
  if (starlinkPageFrozen()) return false;
  if (starlinkLivenessProbing()) return false;
  if (starlinkResumeSyncCount() > 0) return false;
  return true;
}

/** Web Starlink 后台标签页发送队列前主动探活，避免向手机半开死连接投递导致状态不明。 */
export function verifyStarlinkDispatchConnection(): Promise<boolean> {
  if (!isWebStarlinkMode() || !starlinkStatus().active) return Promise.resolve(true);
  return webStarlinkClient.verifyConnectionAlive();
}

/** 判断错误是否由 Starlink 传输层在发送前拦截（100% 未在目标机执行，可等重连后自动重试）。 */
export function isStarlinkTransientNotSentError(error: unknown): boolean {
  const text = String((error as { message?: string } | undefined)?.message ?? error ?? "");
  return /Starlink 正在重连中，未在目标机执行|Starlink 未连接|连接已取消/.test(text);
}

/**
 * 断线重连恢复后回调：重连期间漏掉的事件（事件订阅、文件列表、会话增量）需要主动补。
 * 只在「之前不是 connected、现在变成 connected」时触发，首次连接不算。
 */
export function onStarlinkReconnected(cb: (sameTarget: boolean) => unknown): () => void {
  reconnectHandlers.add(cb);
  return () => reconnectHandlers.delete(cb);
}

/**
 * Web Starlink 从后台切回前台且确认现有 WebSocket 仍然存活（未触发断线重连）时回调，
 * 用于主动拉齐后台期间可能延迟或丢失的会话运行态与终端状态。
 */
export function onStarlinkForegroundResumed(cb: () => unknown): () => void {
  foregroundResumedHandlers.add(cb);
  return () => foregroundResumedHandlers.delete(cb);
}

// Web 模式下的本机事件总线（给 starlink:* 等不走远端的事件监听使用）。
const localWebEventListeners = new Map<string, Set<(payload: unknown) => void>>();

export function registerLocalWebEvent(event: string, handler: (payload: unknown) => void): () => void {
  const set = localWebEventListeners.get(event) ?? new Set<(payload: unknown) => void>();
  set.add(handler);
  localWebEventListeners.set(event, set);
  return () => {
    const current = localWebEventListeners.get(event);
    if (!current) return;
    current.delete(handler);
    if (current.size === 0) localWebEventListeners.delete(event);
  };
}

export function emitLocalWebEvent(event: string, payload?: unknown): void {
  const set = localWebEventListeners.get(event);
  if (!set) return;
  for (const handler of [...set]) {
    try {
      handler(payload);
    } catch (error) {
      console.error(`[starlink-web] 处理本机事件 ${event} 失败`, error);
    }
  }
}

function triggerForegroundResumed(): void {
  runWithResumeSyncBatch(() => {
    for (const handler of [...foregroundResumedHandlers]) {
      try {
        const res = handler();
        if (res && typeof (res as Promise<unknown>).then === "function") {
          holdStarlinkResumeSync(res as Promise<unknown>);
        }
      } catch (error) {
        console.error("[starlink] 前台恢复回调失败", error);
      }
    }
  });
}

function mergeStatus(payload: Partial<StarlinkStatus> | null | undefined): StarlinkStatus {
  const prev = starlinkStatus();
  const next = { ...prev, ...(payload ?? {}) };
  next.host = { ...EMPTY_HOST, ...(payload?.host ?? prev.host) };
  const reconnected = prev.active && prev.state !== "connected" && next.active && next.state === "connected";
  if (reconnected) {
    const sameTarget = !!prev.targetId && prev.targetId === next.targetId && prev.server === next.server;
    // 先挂上对账闸门再把状态置为 connected，防止队列在重连瞬间抢跑于 refreshThreads 之前。
    runWithResumeSyncBatch(() => {
      setStarlinkStatus(next);
      if (isWebStarlinkMode()) {
        emitLocalWebEvent("starlink:state", next);
      }
      for (const handler of [...reconnectHandlers]) {
        try {
          const res = handler(sameTarget);
          if (res && typeof (res as Promise<unknown>).then === "function") {
            holdStarlinkResumeSync(res as Promise<unknown>);
          }
        } catch (error) {
          console.error("[starlink] 重连回调失败", error);
        }
      }
    });
    return next;
  }
  setStarlinkStatus(next);
  if (isWebStarlinkMode()) {
    emitLocalWebEvent("starlink:state", next);
  }
  return next;
}

export async function refreshStarlinkStatus(): Promise<StarlinkStatus> {
  if (isWebStarlinkMode()) {
    return mergeStatus(webStarlinkClient.getStatus());
  }
  try {
    return mergeStatus(await invoke<StarlinkStatus>("starlink_status"));
  } catch {
    return starlinkStatus();
  }
}

/** Native connections keep this machine's front end. Web pairing loads the selected Host's bundle. */
export async function connectStarlink(server: string, token: string): Promise<StarlinkStatus> {
  if (isWebStarlinkMode()) throw new Error("请返回中转站配对页切换目标机");
  const status = await invoke<StarlinkStatus>("starlink_connect", { server, token });
  setStarlinkStatus({ ...EMPTY_STATUS, ...status, host: { ...EMPTY_HOST, ...status.host } });
  // 即将切到目标机：pagehide 不得再向目标机（或本机旧视图）发 close/detach。
  starlinkReloading = true;
  window.location.reload();
  return status;
}

export async function disconnectStarlink(): Promise<StarlinkStatus> {
  if (isWebStarlinkMode()) {
    if (isCookieAuthWebHost()) {
      const response = await fetch("./logout", { method: "POST", credentials: "same-origin" }).catch(() => null);
      if (!response?.ok) throw new Error("退出失败，请恢复网络后重试，或清除此站点的 Cookie。");
    }
    starlinkReloading = true;
    clearWebStarlinkSession();
    clearWebAssetCache();
    clearHostWindowTabs();
    const status = webStarlinkClient.disconnect();
    setStarlinkStatus({ ...EMPTY_STATUS, ...status, host: { ...EMPTY_HOST, ...status.host } });
    window.location.reload();
    return status;
  }
  const status = await invoke<StarlinkStatus>("starlink_disconnect");
  clearHostWindowTabs();
  setStarlinkStatus({ ...EMPTY_STATUS, ...status, host: { ...EMPTY_HOST, ...status.host } });
  // 重连回本机：目标机侧的频道已由 drop_client 解绑，本机旧视图交给新页面接管。
  starlinkReloading = true;
  window.location.reload();
  return status;
}

/** `location.reload()` 前的瞬间标记：此时 pagehide 不得再发任何跨机终端 RPC。 */
export function isStarlinkReloading(): boolean {
  return starlinkReloading;
}

export async function getStarlinkPairingCode(regenerate = false): Promise<string> {
  if (isWebStarlinkMode() || starlinkStatus().active) throw new Error("配对码仅可在本机查看");
  return invoke<string>("starlink_pairing_code", { regenerate });
}

/** 本机是否允许被其他 Nova 接入；命令已落盘，回值里带最新状态。 */
export async function setStarlinkHostEnabled(enabled: boolean): Promise<StarlinkStatus> {
  if (isWebStarlinkMode()) {
    return starlinkStatus();
  }
  return mergeStatus(await invoke<StarlinkStatus>("starlink_set_host_enabled", { enabled }));
}

// ---------------------------------------------------------------- 远端事件

export type RemoteEventPayload = { event: string; id: number; payload: unknown };
type RemoteListener = (payload: unknown, event: RemoteEventPayload) => void;

const remoteListeners = new Map<string, Set<RemoteListener>>();

/**
 * 订阅目标机事件。返回 Promise 而非同步注销函数：首次订阅的 `subscribe` 帧必须
 * 先于业务代码后续的 invoke 发出，否则会丢掉刚开始的那几个事件。
 */
export async function registerRemoteListener(event: string, handler: RemoteListener): Promise<() => void> {
  const set = remoteListeners.get(event) ?? new Set<RemoteListener>();
  const first = set.size === 0;
  set.add(handler);
  remoteListeners.set(event, set);
  const dispose = () => unregisterRemoteListener(event, handler);
  // 首次订阅才通知目标机，避免无谓的全量事件流。
  if (first) {
    if (isWebStarlinkMode()) {
      webStarlinkClient.subscribe(event);
    } else {
      await invoke("starlink_subscribe", { event }).catch(() => {});
    }
  }
  // 订阅往返期间调用方可能已经注销：补一次退订。
  // 但若同一个 event 上已经有后来注册的 listener（set 非空），退订会把它们一并干掉。
  if (!remoteListeners.has(event) || remoteListeners.get(event)!.size === 0) {
    remoteListeners.delete(event);
    if (first) {
      if (isWebStarlinkMode()) webStarlinkClient.unsubscribe(event);
      else void invoke("starlink_unsubscribe", { event }).catch(() => {});
    }
  }
  return dispose;
}

export function unregisterRemoteListener(event: string, handler: RemoteListener): void {
  const set = remoteListeners.get(event);
  if (!set) return;
  set.delete(handler);
  if (set.size === 0) {
    remoteListeners.delete(event);
    if (isWebStarlinkMode()) webStarlinkClient.unsubscribe(event);
    else void invoke("starlink_unsubscribe", { event }).catch(() => {});
  }
}

export function emitRemoteEvent(event: string, payload?: unknown): Promise<void> {
  if (isWebStarlinkMode()) {
    webStarlinkClient.emit(event, payload ?? null);
    return Promise.resolve();
  }
  return invoke<void>("starlink_emit", { event, payload: payload ?? null });
}

function dispatchRemoteEvent(entry: RemoteEventPayload): void {
  const set = remoteListeners.get(entry.event);
  if (!set) return;
  // 复制一份再遍历：回调可能在 dispatch 过程中注销自己。
  for (const handler of [...set]) {
    try {
      handler(entry.payload, entry);
    } catch (error) {
      console.error(`[starlink] 处理远端事件 ${entry.event} 失败`, error);
    }
  }
}

// ---------------------------------------------------------------- 远端目录选择

export interface RemoteDirPickRequest {
  title: string;
  multiple: boolean;
  /** 目标机上建议的起始目录（来自 openDialog 的 defaultPath）。 */
  defaultPath?: string;
}

export const [pendingDirPick, setPendingDirPick] = createSignal<RemoteDirPickRequest | null>(null);
let pendingDirResolve: ((value: string | string[] | null) => void) | null = null;

/** dialogShim 选目录时调用：等用户在 RemoteDirPickerModal 里选完。 */
export function openRemoteDirectoryPicker(options: { title?: string; multiple?: boolean; defaultPath?: string } = {}): Promise<string | string[] | null> {
  // 前一个选择器还开着就直接取消，避免 Promise 永远悬着。
  resolveRemoteDirectoryPicker(null);
  setPendingDirPick({
    title: options.title?.trim() || "选择目标机目录",
    multiple: options.multiple === true,
    defaultPath: options.defaultPath?.trim() || undefined,
  });
  return new Promise<string | string[] | null>((resolve) => {
    pendingDirResolve = resolve;
  });
}

export function resolveRemoteDirectoryPicker(value: string | string[] | null): void {
  setPendingDirPick(null);
  const resolve = pendingDirResolve;
  pendingDirResolve = null;
  resolve?.(value);
}

// ---------------------------------------------------------------- localStorage 隔离

let storagePrefix = "";
let storageWrapped = false;

/**
 * A/B 两机的 fd:lastUsed、fd:theme 等键会互相污染。Starlink 激活时按目标机加前缀，
 * 等于给每台目标机一份独立的本地存储；只包 localStorage，且放行 `__sl_web:` / `__sl:` 控制面键。
 */
export function isolateLocalStorage(targetId: string): void {
  storagePrefix = targetId ? `__sl:${targetId}:` : "";
  if (storageWrapped) return;
  storageWrapped = true;
  const proto = Storage.prototype as unknown as Record<string, (key: string, ...rest: unknown[]) => unknown>;
  const wrap = (name: "getItem" | "setItem" | "removeItem") => {
    const original = proto[name];
    if (typeof original !== "function") return;
    proto[name] = function (this: Storage, key: string, ...rest: unknown[]) {
      if (
        this === window.localStorage
        && storagePrefix
        && !key.startsWith(WEB_STORAGE_PREFIX)
        && !key.startsWith("__sl:")
      ) {
        return original.call(this, storagePrefix + key, ...rest);
      }
      return original.call(this, key, ...rest);
    };
  };
  try {
    wrap("getItem");
    wrap("setItem");
    wrap("removeItem");
  } catch (error) {
    // 存储被禁用时不要让应用起不来：退化成不隔离。
    console.error("[starlink] localStorage 隔离失败", error);
  }
}

// ---------------------------------------------------------------- Channel 派发

type TauriInternals = {
  runCallback?: (id: number, data: unknown) => void;
};

interface RemoteChannelMessage {
  chId: number;
  index: number;
  kind: "json" | "raw";
  data: unknown;
  dataBase64: string | null;
}

function decodeBase64(text: string): ArrayBuffer {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes.buffer;
}

function dispatchChannel(entry: RemoteChannelMessage): void {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: TauriInternals }).__TAURI_INTERNALS__;
  if (!internals?.runCallback) return;
  let message: unknown = entry.data ?? null;
  if (entry.kind === "raw" && typeof entry.dataBase64 === "string") {
    try {
      message = decodeBase64(entry.dataBase64);
    } catch {
      message = null;
    }
  }
  internals.runCallback(entry.chId, { message, index: entry.index });
}

// ---------------------------------------------------------------- 初始化

let initialized = false;

async function followHostWindow() {
  // Subscribe first. An event from another paired client may invalidate
  // the list, but only a reply from the paired Host supplies trusted IDs.
  await registerRemoteListener("window-tabs:changed", () => void refreshHostWindowTabs());
  onStarlinkReconnected(() => void refreshHostWindowTabs());
  await initHostWindowTabs({
    target: () => {
      // Reconnect callbacks run before Solid commits the new status signal.
      // The transports reject offline calls, so guard by identity only.
      const status = isWebStarlinkMode() ? webStarlinkClient.getStatus() : starlinkStatus();
      return status.active ? status.targetId : "";
    },
    read: () => isWebStarlinkMode()
      ? webStarlinkClient.invoke("get_host_window_tabs")
      : invoke("get_host_window_tabs"),
    edit: tab => isWebStarlinkMode()
      ? webStarlinkClient.invoke("edit_host_window_tab", tab)
      : invoke("edit_host_window_tab", tab),
    close: tab => isWebStarlinkMode()
      ? webStarlinkClient.invoke("close_host_window_tab", tab)
      : invoke("close_host_window_tab", tab),
  });
}

/**
 * 在 `src/index.tsx` 主窗口分支最顶部 await 一次。
 * 返回 true 表示当前处于 Starlink 激活态（此后 App 调用的一切都会转发到目标机）。
 */
export async function initStarlinkBridge(): Promise<boolean> {
  if (initialized) return isStarlinkActive();
  initialized = true;

  if (!isTauriRuntime()) {
    clearWebStarlinkSession();
    scrubLaunchTokenFromUrl();
    if (!isCookieAuthWebHost()) return false;
    installWebAssetBridge();
    setStarlinkInitialSyncPending(true);
    webStarlinkClient.onStatusChange((status) => mergeStatus(status));
    webStarlinkClient.onRemoteEvent((entry) => dispatchRemoteEvent(entry));
    webStarlinkClient.onLivenessChange((probing) => setStarlinkLivenessProbing(probing));
    webStarlinkClient.onPageFrozenChange((frozen) => setStarlinkPageFrozen(frozen));
    webStarlinkClient.onForegroundAlive(() => triggerForegroundResumed());
    try {
      const status = await webStarlinkClient.connect(deriveWebStarlinkBaseUrl(location.origin, location.pathname));
      if (status.targetId) isolateLocalStorage(status.targetId);
      mergeStatus(status);
      await followHostWindow();
      return true;
    } catch (error) {
      setStarlinkInitialSyncPending(false);
      setWebAutoConnectError(error instanceof Error ? error.message : String(error));
      return false;
    }
  }

  const status = await refreshStarlinkStatus();
  // 状态变化（重连/断开）由本机事件推送；这些事件始终留在 A 机。
  // 必须全部就绪后才返回：App/store 一旦跑起来就会发自己的 listen/invoke，
  // 晚到的桥接监听会漏掉启动期的那几帧。
  const ready: Promise<unknown>[] = [
    listen<StarlinkStatus>("starlink:state", (event) => mergeStatus(event.payload)).catch(() => {}),
    listen<HostStatus>("starlink:host-status", (event) => {
      setStarlinkStatus((prev) => ({ ...prev, host: { ...EMPTY_HOST, ...event.payload } }));
    }).catch(() => {}),
  ];
  if (status.active && status.targetId) isolateLocalStorage(status.targetId);
  if (status.active) {
    ready.push(
      listen<RemoteEventPayload>("starlink:remote-event", (event) => {
        const payload = event.payload;
        if (!payload || typeof payload.event !== "string") return;
        dispatchRemoteEvent({ event: payload.event, id: Number(payload.id) || 0, payload: payload.payload });
      }).catch(() => {}),
      listen<RemoteChannelMessage>("starlink:channel", (event) => {
        if (event.payload) dispatchChannel(event.payload);
      }).catch(() => {}),
    );
  }
  await Promise.all(ready);
  if (status.active) await followHostWindow();
  return status.active;
}
